//! What a session starts on its own, decided the same way by every front end. A front end reads
//! its state into [`SessionFacts`], asks the gates here, and then claims and starts the run.
//!
//! The precedence rule: a prompt the queue may start beats every automatic input that has not
//! started. While a prompt, steer or interrupt waits for a run, or the queue hands one to a run,
//! no automatic input starts, so a wake that arrives with a prompt runs after it. A controller's
//! pause holds every automatic input too.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_storage::sessions::SessionMeta;
use flume::{Receiver, Sender, TrySendError};

use crate::{AgentEvent, DoneReason, GoalHandle};

const DELIVERY_RETRY_INITIAL: Duration = Duration::from_secs(1);
pub const DELIVERY_RETRY_MAX: Duration = Duration::from_secs(30);
/// The failed attempt after which a retrying delivery tells the user.
pub const DELIVERY_NOTICE_AFTER: u32 = 3;

/// Why automatic wakes were suppressed, for the log line and the saved session.
pub const WAKES_SUPPRESSED_RUN_CANCELLED: &str = "run_cancelled";
pub const WAKES_SUPPRESSED_RUN_MAX_TURNS: &str = "run_max_turns";
pub const WAKES_SUPPRESSED_RUN_MAX_TOKENS: &str = "run_max_tokens";
pub const WAKES_SUPPRESSED_RUN_ERROR: &str = "run_error";
pub const WAKES_SUPPRESSED_STOP_REQUESTED: &str = "stop_requested";
pub const WAKES_SUPPRESSED_STOP_FAILED: &str = "stop_failed";
pub const WAKES_SUPPRESSED_RUNTIME_FAILED: &str = "runtime_failed";
/// The tool a run fails as while its session refuses runs.
pub const SESSION_STOP: &str = "session_stop";
/// Why a session refuses its runs after its work failed to stop, until a stop goes through.
pub const STOP_FAILED_REFUSAL: &str =
    "Session work did not stop cleanly; retry Stop before submitting more work";

/// Refuses a session's runs once its work failed to stop, until a later stop goes through. Its
/// front end reads it too, to refuse what a person submits meanwhile, and through it leaves the
/// rearm it asks for while a stop it asked for is pending to that stop.
#[derive(Debug, Default)]
pub struct StopLatch(Mutex<LatchState>);

#[derive(Debug, Default)]
struct LatchState {
    failed: bool,
    /// Who hears the latch move.
    watchers: Vec<Sender<()>>,
    /// The stops the front end asked for, counted.
    requested: u64,
    /// The last of those a finished stop covered.
    settled: u64,
    /// The stop the front end's last rearm waits on.
    rearm_after: Option<u64>,
}

impl StopLatch {
    /// Why no run may start, while the last stop failed.
    pub fn refusal(&self) -> Option<&'static str> {
        self.state().failed.then_some(STOP_FAILED_REFUSAL)
    }

    /// Notes a stop the front end asks for, which revokes a rearm waiting on an earlier one.
    pub fn request(&self) {
        let mut state = self.state();
        state.requested += 1;
        state.rearm_after = None;
    }

    /// Whether the front end may rearm the session's background work now: not while the last
    /// stop failed. While a stop it asked for is pending, that stop rearms the work again once
    /// it goes through.
    pub fn rearm(&self) -> bool {
        let mut state = self.state();
        if state.settled < state.requested {
            state.rearm_after = Some(state.requested);
        }
        !state.failed
    }

    /// Wakes each time the latch moves, for a reader that cannot read it in place.
    pub fn watch(&self) -> Receiver<()> {
        let (moved, moves) = flume::bounded(1);
        self.state().watchers.push(moved);
        moves
    }

    /// Latches as the host of a copied session said it stands.
    pub(crate) fn latch(&self, failed: bool) {
        self.state().latch(failed);
    }

    /// The front end's stops that a stop starting now covers.
    pub(crate) fn begin(&self) -> u64 {
        self.state().requested
    }

    /// Settles the stop that began covering `covered`, and says whether it rearms the session's
    /// background work for the front end.
    pub(crate) fn settle(&self, stopped: bool, covered: u64) -> bool {
        let mut state = self.state();
        state.latch(!stopped);
        state.settled = state.settled.max(covered);
        if state.rearm_after.is_some_and(|after| after <= covered) {
            state.rearm_after = None;
            return stopped;
        }
        false
    }

    /// Settles every stop asked for so far as one that `stopped`, saying whether it rearms.
    #[cfg(debug_assertions)]
    pub fn settle_for_test(&self, stopped: bool) -> bool {
        self.settle(stopped, self.begin())
    }

    fn state(&self) -> MutexGuard<'_, LatchState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LatchState {
    fn latch(&mut self, failed: bool) {
        self.failed = failed;
        self.watchers
            .retain(|watcher| !matches!(watcher.try_send(()), Err(TrySendError::Disconnected(_))));
    }
}

/// A run the session starts with no prompt behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutomaticInput {
    /// Mailbox wakes, settled workflow runs and background reports, delivered in one run.
    Wake,
    /// A peer message or consumer-group work.
    Peer,
    /// The turn a restart cut off, or the reminder the work it restarted owes.
    Resume,
    /// The goal's check-in, or the kickoff of a goal set while the session was busy.
    GoalCheckin,
    /// The plan autopilot chose to implement.
    Implement,
    /// The turn an automation's `next` delivery asks for.
    Automation,
}

impl AutomaticInput {
    /// The order a session offers what it owes, first to last.
    pub const ORDER: [Self; 6] = [
        Self::Wake,
        Self::Peer,
        Self::Resume,
        Self::GoalCheckin,
        Self::Implement,
        Self::Automation,
    ];

    /// Whether the session may start this input now, or what goes first.
    pub fn admits(self, facts: &SessionFacts) -> Verdict {
        let idle = !facts.running && !facts.awaiting_input;
        let delivers = !facts.suppressed && !facts.retry_pending;
        let admitted = !facts.holds_recovery && !facts.admission_blocked;
        let ready = match self {
            Self::Wake => idle && delivers && admitted,
            Self::Peer => facts.quiescent && idle && delivers && admitted,
            Self::Resume => facts.quiescent && !facts.admission_blocked,
            Self::GoalCheckin => {
                facts.quiescent && delivers && !facts.admission_blocked && !facts.tasks_running
            }
            Self::Implement => !facts.running,
            Self::Automation => !facts.running && admitted,
        };
        if !ready || facts.paused {
            Verdict::NotNow
        } else if facts.prompt_waiting {
            Verdict::PromptFirst
        } else {
            Verdict::Start
        }
    }

    /// The first input the session owes and may start now, in [`Self::ORDER`].
    pub fn next(facts: &SessionFacts, owed: impl Fn(Self) -> bool) -> Option<Self> {
        Self::ORDER
            .into_iter()
            .find(|input| owed(*input) && input.admits(facts) == Verdict::Start)
    }
}

/// What a gate decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Start,
    /// A prompt the queue may start goes first.
    PromptFirst,
    NotNow,
}

/// What a front end knows about its session when it decides whether to start a run on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionFacts {
    /// A prompt, steer or interrupt the queue may start waits, or the queue is handing one to
    /// a run.
    pub prompt_waiting: bool,
    /// Nothing is queued, running, or still settling: no run, task, workflow, shell or delivery.
    pub quiescent: bool,
    /// A run is in flight, or ended in a state a person has not cleared.
    pub running: bool,
    /// The session is parked on a person's answer.
    pub awaiting_input: bool,
    /// Text a failed run handed back for recovery, which a new run would wipe.
    pub holds_recovery: bool,
    /// Something outside the queue refuses every run.
    pub admission_blocked: bool,
    /// A controller paused the queue.
    pub paused: bool,
    /// A stop, a failed run or a failed stop holds automatic wakes until a person acts.
    pub suppressed: bool,
    /// A failed delivery save is still backing off.
    pub retry_pending: bool,
    /// Background tasks are running.
    pub tasks_running: bool,
}

/// Whether the session owes its goal a check-in: the last run deferred its evaluation, a
/// resumed engagement owes one, the goal's wait on an outside change is over, or a goal set
/// while the session was busy still owes its kickoff. Only an active goal is owed one.
pub fn checkin_owed(goal: &GoalHandle, deferred: bool, resumed: bool) -> bool {
    (deferred || resumed || goal.wait_over() || goal.kickoff_pending()) && goal.snapshot().is_some()
}

/// Why a main run's ending holds automatic wakes, `None` when it ended cleanly.
pub fn suppression_after(event: &AgentEvent) -> Option<&'static str> {
    match event {
        AgentEvent::Done { reason, .. } => suppression_after_done(*reason),
        AgentEvent::Error { .. } => Some(WAKES_SUPPRESSED_RUN_ERROR),
        _ => None,
    }
}

/// Why a main run that ended for `reason` holds automatic wakes.
pub fn suppression_after_done(reason: DoneReason) -> Option<&'static str> {
    match reason {
        DoneReason::MaxTurns => Some(WAKES_SUPPRESSED_RUN_MAX_TURNS),
        DoneReason::MaxTokens => Some(WAKES_SUPPRESSED_RUN_MAX_TOKENS),
        DoneReason::Cancelled => Some(WAKES_SUPPRESSED_RUN_CANCELLED),
        _ => None,
    }
}

/// Whether `meta`'s wake suppression outlives a load, and why. A runtime failure ended with
/// the runtime that had it, so a fresh one starts with wakes on; a user's stop and a reason
/// older builds never kept stay.
pub fn restored_wake_suppression(meta: &SessionMeta) -> (bool, Option<String>) {
    let kept = meta.automatic_wakes_suppressed
        && meta.wakes_suppressed_reason.as_deref() != Some(WAKES_SUPPRESSED_RUNTIME_FAILED);
    (
        kept,
        kept.then(|| meta.wakes_suppressed_reason.clone()).flatten(),
    )
}

/// Automatic wakes a stop or a run that ended badly holds until a person sends a prompt,
/// saved with the session.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WakeSuppression {
    suppressed: bool,
    reason: Option<String>,
}

impl WakeSuppression {
    pub fn restored(meta: &SessionMeta) -> Self {
        let (suppressed, reason) = restored_wake_suppression(meta);
        Self { suppressed, reason }
    }

    pub fn suppressed(&self) -> bool {
        self.suppressed
    }

    /// Holds wakes for `reason`. The first reason stays, unless it was a runtime failure,
    /// which a later reason replaces.
    pub fn suppress(&mut self, reason: &str) {
        if !self.suppressed || self.reason.as_deref() == Some(WAKES_SUPPRESSED_RUNTIME_FAILED) {
            self.reason = Some(reason.to_owned());
        }
        self.suppressed = true;
    }

    pub fn clear(&mut self) {
        self.suppressed = false;
        self.reason = None;
    }

    /// Lets wakes go again that an earlier build held without saying why, which it did after
    /// losing a task result. Says whether it did.
    pub fn resume_unexplained(&mut self) -> bool {
        let unexplained = self.suppressed && self.reason.is_none();
        if unexplained {
            self.clear();
        }
        unexplained
    }

    pub fn save(&self, meta: &mut SessionMeta) {
        meta.automatic_wakes_suppressed = self.suppressed;
        meta.wakes_suppressed_reason = self.reason.clone().filter(|_| self.suppressed);
    }
}

/// The backoff of a delivery whose save failed: nothing delivers until it passes, and each
/// failure in a row waits twice as long, up to a cap.
#[derive(Debug, Default)]
pub struct DeliveryRetry(Option<Backoff>);

#[derive(Debug)]
struct Backoff {
    attempts: u32,
    retry_at: Instant,
    noticed: bool,
}

/// The retry a failure scheduled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledRetry {
    pub attempt: u32,
    pub delay: Duration,
    /// Whether this failure is the one to tell the user about.
    pub notice: bool,
}

/// A delivery that saved after failing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    pub attempts: u32,
    /// Whether the user was told it was retrying.
    pub noticed: bool,
}

/// What a session's deliveries and stops came to, for the tab that tells its user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryReport {
    /// A save holding what runs delivered failed, so delivery backs off.
    Retrying {
        retry: ScheduledRetry,
        error: String,
    },
    /// A save went through after failing.
    Recovered(Recovered),
    /// The session's work failed to stop, and why.
    StopFailed(String),
}

fn retry_delay(attempt: u32) -> Duration {
    let factor = 1u32
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u32::MAX);
    DELIVERY_RETRY_INITIAL
        .saturating_mul(factor)
        .min(DELIVERY_RETRY_MAX)
}

impl DeliveryRetry {
    pub fn pending(&self, now: Instant) -> bool {
        self.retry_at().is_some_and(|at| now < at)
    }

    pub fn retry_at(&self) -> Option<Instant> {
        self.0.as_ref().map(|backoff| backoff.retry_at)
    }

    pub fn fail(&mut self, now: Instant) -> ScheduledRetry {
        let (attempts, noticed) = self
            .0
            .as_ref()
            .map_or((0, false), |backoff| (backoff.attempts, backoff.noticed));
        let attempt = attempts.saturating_add(1);
        let delay = retry_delay(attempt);
        let notice = !noticed && attempt >= DELIVERY_NOTICE_AFTER;
        self.0 = Some(Backoff {
            attempts: attempt,
            retry_at: now + delay,
            noticed: noticed || notice,
        });
        ScheduledRetry {
            attempt,
            delay,
            notice,
        }
    }

    /// Ends the backoff after a save went through, saying what it recovered from.
    pub fn recover(&mut self) -> Option<Recovered> {
        self.0.take().map(|backoff| Recovered {
            attempts: backoff.attempts,
            noticed: backoff.noticed,
        })
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::TokenUsage;
    use test_case::test_case;

    use super::*;

    const ERROR_TEXT: &str = "boom";

    fn quiet() -> SessionFacts {
        SessionFacts {
            quiescent: true,
            ..SessionFacts::default()
        }
    }

    fn done(reason: DoneReason) -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason,
        }
    }

    #[test]
    fn a_quiet_session_admits_every_input() {
        for input in AutomaticInput::ORDER {
            assert_eq!(input.admits(&quiet()), Verdict::Start, "{input:?}");
        }
    }

    #[test]
    fn a_waiting_prompt_goes_before_every_input() {
        let facts = SessionFacts {
            prompt_waiting: true,
            ..quiet()
        };
        for input in AutomaticInput::ORDER {
            assert_eq!(input.admits(&facts), Verdict::PromptFirst, "{input:?}");
        }
    }

    #[test]
    fn a_paused_queue_holds_every_input() {
        let facts = SessionFacts {
            paused: true,
            ..quiet()
        };
        for input in AutomaticInput::ORDER {
            assert_eq!(input.admits(&facts), Verdict::NotNow, "{input:?}");
        }
    }

    #[test_case(|facts| facts.running = true, [false, false, true, true, false, false] ; "running")]
    #[test_case(|facts| facts.awaiting_input = true, [false, false, true, true, true, true] ; "awaiting_input")]
    #[test_case(|facts| facts.quiescent = false, [true, false, false, false, true, true] ; "not_quiescent")]
    #[test_case(|facts| facts.holds_recovery = true, [false, false, true, true, true, false] ; "holds_recovery")]
    #[test_case(|facts| facts.admission_blocked = true, [false, false, false, false, true, false] ; "admission_blocked")]
    #[test_case(|facts| facts.suppressed = true, [false, false, true, false, true, true] ; "suppressed")]
    #[test_case(|facts| facts.retry_pending = true, [false, false, true, false, true, true] ; "retry_pending")]
    #[test_case(|facts| facts.tasks_running = true, [true, true, true, false, true, true] ; "tasks_running")]
    fn each_gate_holds_its_own_inputs(change: fn(&mut SessionFacts), admitted: [bool; 6]) {
        let mut facts = quiet();
        change(&mut facts);
        let verdicts: Vec<bool> = AutomaticInput::ORDER
            .into_iter()
            .map(|input| input.admits(&facts) == Verdict::Start)
            .collect();
        assert_eq!(verdicts, admitted);
    }

    #[test]
    fn suppression_holds_wakes_but_not_automations() {
        let facts = SessionFacts {
            suppressed: true,
            ..quiet()
        };
        assert_eq!(
            AutomaticInput::next(&facts, |_| true),
            Some(AutomaticInput::Resume)
        );
        assert_eq!(
            AutomaticInput::next(&facts, |input| input == AutomaticInput::Automation),
            Some(AutomaticInput::Automation)
        );
    }

    #[test]
    fn the_first_owed_input_goes_first() {
        assert_eq!(
            AutomaticInput::next(&quiet(), |input| matches!(
                input,
                AutomaticInput::GoalCheckin | AutomaticInput::Peer
            )),
            Some(AutomaticInput::Peer)
        );
        assert_eq!(AutomaticInput::next(&quiet(), |_| false), None);
    }

    #[test_case(false, false, false, false ; "nothing_owed")]
    #[test_case(true, false, true, true ; "deferred")]
    #[test_case(false, true, true, true ; "resumed")]
    #[test_case(true, true, false, false ; "no_goal")]
    fn a_checkin_is_owed_to_an_active_goal(
        deferred: bool,
        resumed: bool,
        active: bool,
        owed: bool,
    ) {
        let goal = GoalHandle::default();
        if active {
            goal.set("ship it").unwrap();
        }
        assert_eq!(checkin_owed(&goal, deferred, resumed), owed);
    }

    #[test]
    fn a_kickoff_is_owed_a_checkin() {
        let goal = GoalHandle::default();
        goal.set_pending_kickoff("ship it").unwrap();
        assert!(checkin_owed(&goal, false, false));
    }

    #[test_case(done(DoneReason::EndTurn), None ; "end_turn")]
    #[test_case(done(DoneReason::MaxTurns), Some(WAKES_SUPPRESSED_RUN_MAX_TURNS) ; "max_turns")]
    #[test_case(done(DoneReason::MaxTokens), Some(WAKES_SUPPRESSED_RUN_MAX_TOKENS) ; "max_tokens")]
    #[test_case(done(DoneReason::Cancelled), Some(WAKES_SUPPRESSED_RUN_CANCELLED) ; "cancelled")]
    #[test_case(AgentEvent::Error { message: ERROR_TEXT.into() }, Some(WAKES_SUPPRESSED_RUN_ERROR) ; "error")]
    fn a_run_that_ends_badly_suppresses_wakes(event: AgentEvent, reason: Option<&str>) {
        assert_eq!(suppression_after(&event), reason);
    }

    #[test_case(false, None, false ; "not_suppressed")]
    #[test_case(true, Some(WAKES_SUPPRESSED_STOP_REQUESTED), true ; "stopped")]
    #[test_case(true, None, true ; "older_build")]
    #[test_case(true, Some(WAKES_SUPPRESSED_RUNTIME_FAILED), false ; "runtime_failed")]
    fn a_load_keeps_a_suppression_a_person_set(suppressed: bool, reason: Option<&str>, kept: bool) {
        let meta = SessionMeta {
            automatic_wakes_suppressed: suppressed,
            wakes_suppressed_reason: reason.map(str::to_owned),
            ..SessionMeta::default()
        };
        assert_eq!(
            restored_wake_suppression(&meta),
            (kept, reason.filter(|_| kept).map(str::to_owned))
        );
    }

    #[test_case(None, WAKES_SUPPRESSED_STOP_REQUESTED ; "first_reason")]
    #[test_case(Some(WAKES_SUPPRESSED_RUN_ERROR), WAKES_SUPPRESSED_RUN_ERROR ; "earlier_reason_stays")]
    #[test_case(Some(WAKES_SUPPRESSED_RUNTIME_FAILED), WAKES_SUPPRESSED_STOP_REQUESTED ; "runtime_failure_is_replaced")]
    fn a_suppression_keeps_the_reason_a_person_can_act_on(earlier: Option<&str>, kept: &str) {
        let mut wakes = WakeSuppression::default();
        if let Some(earlier) = earlier {
            wakes.suppress(earlier);
        }
        wakes.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
        let mut meta = SessionMeta::default();
        wakes.save(&mut meta);
        assert!(meta.automatic_wakes_suppressed);
        assert_eq!(meta.wakes_suppressed_reason.as_deref(), Some(kept));
    }

    #[test]
    fn a_cleared_suppression_saves_and_restores_as_none() {
        let mut wakes = WakeSuppression::default();
        wakes.suppress(WAKES_SUPPRESSED_RUN_CANCELLED);
        let mut meta = SessionMeta::default();
        wakes.save(&mut meta);
        assert_eq!(WakeSuppression::restored(&meta), wakes);
        wakes.clear();
        wakes.save(&mut meta);
        assert_eq!(meta.wakes_suppressed_reason, None);
        assert!(!WakeSuppression::restored(&meta).suppressed());
    }

    #[test_case(true, None => (true, false) ; "a_hold_without_a_reason_resumes")]
    #[test_case(true, Some(WAKES_SUPPRESSED_STOP_REQUESTED) => (false, true) ; "a_stop_stays")]
    #[test_case(false, None => (false, false) ; "running_wakes_stay_running")]
    fn only_an_unexplained_hold_resumes(suppressed: bool, reason: Option<&str>) -> (bool, bool) {
        let meta = SessionMeta {
            automatic_wakes_suppressed: suppressed,
            wakes_suppressed_reason: reason.map(str::to_owned),
            ..SessionMeta::default()
        };
        let mut wakes = WakeSuppression::restored(&meta);
        (wakes.resume_unexplained(), wakes.suppressed())
    }

    #[test]
    fn retries_back_off_and_tell_the_user_once() {
        let now = Instant::now();
        let mut retry = DeliveryRetry::default();
        assert!(!retry.pending(now));
        let scheduled: Vec<ScheduledRetry> = (0..DELIVERY_NOTICE_AFTER + 1)
            .map(|_| retry.fail(now))
            .collect();
        assert_eq!(
            scheduled
                .iter()
                .map(|retry| (retry.delay, retry.notice))
                .collect::<Vec<_>>(),
            [
                (DELIVERY_RETRY_INITIAL, false),
                (DELIVERY_RETRY_INITIAL * 2, false),
                (DELIVERY_RETRY_INITIAL * 4, true),
                (DELIVERY_RETRY_INITIAL * 8, false),
            ]
        );
        assert!(retry.pending(now));
        assert!(!retry.pending(now + DELIVERY_RETRY_MAX));
        assert_eq!(
            retry.recover(),
            Some(Recovered {
                attempts: DELIVERY_NOTICE_AFTER + 1,
                noticed: true,
            })
        );
        assert!(retry.recover().is_none());
    }

    #[test]
    fn a_retry_waits_no_longer_than_the_cap() {
        assert_eq!(retry_delay(u32::MAX), DELIVERY_RETRY_MAX);
    }
}
