use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_lite::future::Boxed;

use super::control::{CancelOutcome, CancelTarget, ControlError};
use crate::{CancelMap, CancelToken, ConversationControl};

/// How every front end cancels its runs. A run is armed under its id before
/// anyone hears of it, so a cancel naming an older run never reaches a newer
/// one, and a cancel naming an issued run not started yet waits for it. A
/// cancel naming an id not issued yet is dropped.
#[derive(Default)]
pub struct RunCancels {
    runs: CancelMap<u64>,
    state: Mutex<RunState>,
    /// Advances on every stop, so work admitted before it (a goal check-in,
    /// a workflow start) can tell it was called off.
    epoch: AtomicU64,
    /// Advances on every run start, boundary and stop, so a task request asked before one of
    /// them can tell the session moved on since.
    task_epoch: AtomicU64,
    control: ConversationControl,
    /// Only the ids the client shows are issued, never the one after the running run.
    client_issues: bool,
}

#[derive(Default)]
struct RunState {
    current: Option<u64>,
    /// The running run started with no prompt behind it.
    automatic: bool,
    /// Runs below it never start: they ended, or were dropped with a
    /// cancelled run.
    min_run_id: u64,
    /// The highest id handed out: a queued run's, or the one after the
    /// latest run started, which whatever starts next takes. With
    /// `min_run_id`, the last id a cancel may name.
    issued: u64,
    /// The highest id a run was armed or issued under, or a boundary opened
    /// at: the next boundary comes after it, and after `reserved`.
    handed_out: u64,
    /// The id held for a run being picked, until it is armed or nothing is
    /// picked.
    reserved: Option<u64>,
    /// The floor a client taking the session up asked for while `reserved` held an id below
    /// it, which applies once that id goes unpicked.
    unpicked_floor: Option<u64>,
    /// The last boundary opened.
    boundary: u64,
}

/// The cancel registration of one run, retired on drop.
pub struct ArmedRun {
    cancels: Arc<RunCancels>,
    run_id: u64,
    token: CancelToken,
}

impl RunCancels {
    /// The cancels of a session whose client numbers the runs it shows, as a tab does: a cancel
    /// naming a run it has not shown yet is refused instead of waiting for that run.
    pub fn issued_by_client() -> Self {
        Self {
            client_issues: true,
            ..Self::default()
        }
    }

    /// The running conversation's live switch and retry-now wake.
    pub fn control(&self) -> &ConversationControl {
        &self.control
    }

    /// Registers `run_id` as the running run and issues the id after it. A
    /// cancel that named it before it started leaves the returned token
    /// already cancelled.
    pub fn arm(self: &Arc<Self>, run_id: u64) -> ArmedRun {
        self.arm_as(run_id, false)
    }

    /// [`Self::arm`] for a run that is `automatic` when nobody prompted it.
    pub fn arm_as(self: &Arc<Self>, run_id: u64, automatic: bool) -> ArmedRun {
        let (trigger, token) = CancelToken::new();
        let mut state = self.lock();
        self.runs.insert(run_id, trigger);
        state.current = Some(run_id);
        state.automatic = automatic;
        state.issued = state.issued.max(self.issued_after(run_id));
        state.handed_out = state.handed_out.max(run_id);
        state.reserved = None;
        state.unpicked_floor = None;
        drop(state);
        self.task_epoch.fetch_add(1, Ordering::AcqRel);
        ArmedRun {
            cancels: Arc::clone(self),
            run_id,
            token,
        }
    }

    /// Registers `run_id` for work that readies the session before its first
    /// run: a cancel naming it, or every run, stops it, but a boundary never
    /// does, so a transition waits for it instead.
    pub fn arm_startup(self: &Arc<Self>, run_id: u64) -> ArmedRun {
        let (trigger, token) = CancelToken::new();
        let mut state = self.lock();
        self.runs.insert(run_id, trigger);
        state.issued = state.issued.max(self.issued_after(run_id));
        state.handed_out = state.handed_out.max(run_id);
        drop(state);
        ArmedRun {
            cancels: Arc::clone(self),
            run_id,
            token,
        }
    }

    /// Hands `run_id` to a run not armed yet, so a cancel naming it waits for
    /// it.
    pub fn issue(&self, run_id: u64) {
        let mut state = self.lock();
        state.issued = state.issued.max(run_id);
        state.handed_out = state.handed_out.max(run_id);
    }

    /// The id the next run picked takes, `run_id` or the first one that can still start, once
    /// the last boundary opened is taken up, which `first_run_id` shows; `None` before. The id
    /// is held in the same step, so a boundary opened before that run is armed comes after it,
    /// until [`Self::release_claim`]. Nothing is issued, so cancels answer as before.
    pub fn reserve_claim(&self, run_id: u64, first_run_id: u64) -> Option<u64> {
        let mut state = self.lock();
        if state.boundary > first_run_id {
            return None;
        }
        let run_id = run_id.max(state.min_run_id);
        state.reserved = Some(run_id);
        Some(run_id)
    }

    /// Lets go of the id [`Self::reserve_claim`] held when nothing was picked, so the next
    /// boundary need not come after it, and retires the ids below the floor a client asked for
    /// meanwhile.
    pub fn release_claim(&self) {
        let mut state = self.lock();
        state.reserved = None;
        if let Some(floor) = state.unpicked_floor.take() {
            self.retire(state, floor);
        }
    }

    /// Cancels the run `target` names, or marks an issued one not started
    /// yet so it starts cancelled. A run that already ended is left alone and
    /// answered `Stale`, and an id not issued yet `NotIssued`, both without
    /// stopping anything.
    pub fn cancel(&self, target: CancelTarget) -> CancelOutcome {
        let state = self.lock();
        let outcome = match target {
            CancelTarget::Current => {
                state
                    .current
                    .map_or(CancelOutcome::Idle, |run_id| CancelOutcome::Cancelled {
                        run_id,
                    })
            }
            CancelTarget::Run(run_id)
                if run_id < state.min_run_id
                    || state.current.is_some_and(|current| run_id < current) =>
            {
                return CancelOutcome::Stale {
                    current: state.current,
                };
            }
            CancelTarget::Run(run_id) if run_id > self.last_issued(&state) => {
                return CancelOutcome::NotIssued;
            }
            CancelTarget::Run(run_id) => CancelOutcome::Cancelled { run_id },
        };
        if let CancelOutcome::Cancelled { run_id } = outcome {
            self.runs.cancel_or_precancel(run_id);
        }
        drop(state);
        self.bump_epoch();
        outcome
    }

    /// Cancels the running run and forgets every pending cancel.
    pub fn cancel_all(&self) {
        self.runs.cancel_all();
        self.bump_epoch();
    }

    /// Cancels the running run alone, for a caller that stops the session's
    /// work itself.
    pub fn cancel_running(&self) {
        if let Some(run_id) = self.lock().current {
            self.runs.cancel_or_precancel(run_id);
        }
    }

    pub fn current(&self) -> Option<u64> {
        self.lock().current
    }

    /// Whether a cancel reached the running run and it has yet to end. The run's registration
    /// is there from its arming until it ends, under the same lock, unless a cancel of every
    /// run forgot it.
    pub fn draining(&self) -> bool {
        let state = self.lock();
        state
            .current
            .is_some_and(|run_id| self.runs.cancelled(&run_id))
    }

    /// Whether a cancel names `run_id` before it started, so it starts cancelled.
    pub fn cancel_waits(&self, run_id: u64) -> bool {
        self.runs.precancelled(&run_id)
    }

    /// Whether `run_id` runs now, started with no prompt behind it.
    pub fn automatic(&self, run_id: u64) -> bool {
        let state = self.lock();
        state.current == Some(run_id) && state.automatic
    }

    /// The first run id that can still start.
    pub fn min_run_id(&self) -> u64 {
        self.lock().min_run_id
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// What [`Self::fence_task`] compares against: it moves on every run start, boundary and
    /// stop.
    pub fn task_epoch(&self) -> u64 {
        self.task_epoch.load(Ordering::Acquire)
    }

    pub fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.task_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// `task` as a request asked now, which answers `StaleTask` instead of acting once a run
    /// started, a boundary opened or the session stopped before it runs.
    pub fn fence_task<T: Send + 'static>(
        self: &Arc<Self>,
        task: impl Future<Output = Result<T, ControlError>> + Send + 'static,
    ) -> Boxed<Result<T, ControlError>> {
        let cancels = Arc::clone(self);
        let asked = cancels.task_epoch.load(Ordering::Acquire);
        Box::pin(async move {
            if cancels.task_epoch.load(Ordering::Acquire) != asked {
                return Err(ControlError::StaleTask);
            }
            task.await
        })
    }

    /// No run below `run_id` starts any more, so a cancel naming one is
    /// stale, and one left waiting for one is dropped.
    pub fn retire_below(&self, run_id: u64) {
        self.retire(self.lock(), run_id);
    }

    /// [`Self::retire_below`] for a client taking the session up, which never retires a run the
    /// session already picked or started on its own, so a cancel naming that run still stops it.
    /// An id held while the session picks is spared until that pick lets it go unused.
    pub fn retire_unstarted_below(&self, run_id: u64) {
        let mut state = self.lock();
        if state.reserved.is_some_and(|reserved| reserved < run_id) {
            state.unpicked_floor = state.unpicked_floor.max(Some(run_id));
        }
        let started = state.current.or(state.reserved);
        let run_id = started.map_or(run_id, |started| started.min(run_id));
        self.retire(state, run_id);
    }

    fn retire(&self, mut state: MutexGuard<'_, RunState>, run_id: u64) {
        state.min_run_id = state.min_run_id.max(run_id);
        let min_run_id = state.min_run_id;
        self.runs.forget_pending(|pending| *pending < min_run_id);
    }

    /// Hands out the first id after every id handed out so far, and ends
    /// every run below it: the running one is cancelled, and a cancel naming
    /// one of them is stale from now on.
    pub fn open_boundary(&self) -> u64 {
        let mut state = self.lock();
        let boundary =
            (state.handed_out.max(state.reserved.unwrap_or_default()) + 1).max(state.min_run_id);
        state.handed_out = boundary;
        state.boundary = boundary;
        state.issued = state.issued.max(boundary);
        state.min_run_id = boundary;
        if let Some(run_id) = state.current {
            self.runs.cancel_or_precancel(run_id);
        }
        self.runs.forget_pending(|pending| *pending < boundary);
        drop(state);
        self.task_epoch.fetch_add(1, Ordering::AcqRel);
        boundary
    }

    /// The last boundary opened, which whoever runs the session's turns
    /// takes up before it starts another.
    pub fn boundary(&self) -> u64 {
        self.lock().boundary
    }

    /// The last id issued once `run_id` arms: the one after it, which whatever starts next
    /// takes, unless the client issues its own.
    fn issued_after(&self, run_id: u64) -> u64 {
        run_id + u64::from(!self.client_issues)
    }

    fn last_issued(&self, state: &RunState) -> u64 {
        if self.client_issues {
            state.issued
        } else {
            state.issued.max(state.min_run_id)
        }
    }

    fn lock(&self) -> MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ArmedRun {
    pub fn token(&self) -> &CancelToken {
        &self.token
    }

    pub fn run_id(&self) -> u64 {
        self.run_id
    }

    /// Ends the run for good: a cancel naming it, or any run before it, is
    /// stale from now on.
    pub fn finish(self) {
        self.cancels.retire_below(self.run_id + 1);
    }
}

impl Drop for ArmedRun {
    fn drop(&mut self) {
        let mut state = self.cancels.lock();
        self.cancels.runs.remove(&self.run_id);
        if state.current == Some(self.run_id) {
            state.current = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use test_case::test_case;

    use super::*;

    const RUN: u64 = 7;
    const FAR_RUN: u64 = 1000;
    /// Each race may land either way; every way must hold.
    const RACES: usize = 64;
    const CONTROLLERS: usize = 2;

    /// A controller's cancel racing on another thread with the run's end and
    /// the next run's start.
    fn race_handoff(target: CancelTarget) -> (CancelOutcome, ArmedRun) {
        let cancels = cancels();
        let run = cancels.arm(RUN);
        let controller = {
            let cancels = Arc::clone(&cancels);
            thread::spawn(move || cancels.cancel(target))
        };
        run.finish();
        let next = cancels.arm(RUN + 1);
        (controller.join().unwrap(), next)
    }

    #[test]
    fn a_cancel_racing_its_runs_end_never_reaches_the_next_run() {
        for _ in 0..RACES {
            let (outcome, next) = race_handoff(CancelTarget::Run(RUN));
            assert!(!next.token().is_cancelled(), "{outcome:?}");
        }
    }

    #[test]
    fn a_pre_cancel_racing_the_runs_start_always_reaches_it() {
        for _ in 0..RACES {
            let (outcome, next) = race_handoff(CancelTarget::Run(RUN + 1));
            assert_eq!(outcome, CancelOutcome::Cancelled { run_id: RUN + 1 });
            assert!(next.token().is_cancelled());
        }
    }

    /// Controllers naming the same run at once are each answered for it.
    #[test]
    fn controllers_cancelling_one_run_together_all_reach_it() {
        let cancels = cancels();
        let run = cancels.arm(RUN);
        let controllers: Vec<_> = (0..CONTROLLERS)
            .map(|_| {
                let cancels = Arc::clone(&cancels);
                thread::spawn(move || cancels.cancel(CancelTarget::Run(RUN)))
            })
            .collect();

        for controller in controllers {
            assert_eq!(
                controller.join().unwrap(),
                CancelOutcome::Cancelled { run_id: RUN }
            );
        }
        assert!(run.token().is_cancelled());
    }

    fn cancels() -> Arc<RunCancels> {
        Arc::new(RunCancels::default())
    }

    #[test]
    fn cancelling_the_running_run_cancels_its_token() {
        let cancels = cancels();
        let run = cancels.arm(RUN);

        let outcome = cancels.cancel(CancelTarget::Run(RUN));

        assert_eq!(outcome, CancelOutcome::Cancelled { run_id: RUN });
        assert!(run.token().is_cancelled());
    }

    /// What reached the session's runs before it asks whether a cancel drains one.
    #[derive(Debug)]
    enum Reached {
        Nothing,
        Armed,
        CancelOfIt,
        CancelOfEvery,
        Boundary,
        EndAfterCancel,
    }

    #[test_case(Reached::Nothing => false ; "an_idle_session")]
    #[test_case(Reached::Armed => false ; "a_run_going")]
    #[test_case(Reached::CancelOfIt => true ; "a_cancelled_run")]
    #[test_case(Reached::CancelOfEvery => true ; "a_run_every_cancel_stopped")]
    #[test_case(Reached::Boundary => true ; "a_run_a_boundary_stopped")]
    #[test_case(Reached::EndAfterCancel => false ; "a_cancelled_run_that_ended")]
    fn a_cancel_drains_from_reaching_the_run_until_it_ends(reached: Reached) -> bool {
        let cancels = cancels();
        let mut run = match reached {
            Reached::Nothing => None,
            _ => Some(cancels.arm(RUN)),
        };
        match reached {
            Reached::Nothing | Reached::Armed => {}
            Reached::CancelOfIt => {
                cancels.cancel(CancelTarget::Current);
            }
            Reached::CancelOfEvery => cancels.cancel_all(),
            Reached::Boundary => {
                cancels.open_boundary();
            }
            Reached::EndAfterCancel => {
                cancels.cancel(CancelTarget::Current);
                drop(run.take());
            }
        }
        let draining = cancels.draining();
        drop(run);
        draining
    }

    #[test_case(None ; "while_idle")]
    #[test_case(Some(RUN - 1) ; "while_an_earlier_run_runs")]
    fn a_cancel_before_an_issued_run_starts_reaches_it(running: Option<u64>) {
        let cancels = cancels();
        let earlier = running.map(|run_id| cancels.arm(run_id));
        cancels.issue(RUN);

        let outcome = cancels.cancel(CancelTarget::Run(RUN));
        drop(earlier);

        assert_eq!(outcome, CancelOutcome::Cancelled { run_id: RUN });
        assert!(cancels.arm(RUN).token().is_cancelled());
    }

    #[test_case(None ; "while_idle")]
    #[test_case(Some(RUN) ; "while_a_run_runs")]
    fn an_id_not_issued_yet_is_refused_and_spares_the_run_that_takes_it(running: Option<u64>) {
        let cancels = cancels();
        let running = running.map(|run_id| cancels.arm(run_id));
        let epoch = cancels.epoch();

        let outcome = cancels.cancel(CancelTarget::Run(FAR_RUN));

        assert_eq!(outcome, CancelOutcome::NotIssued);
        assert_eq!(cancels.epoch(), epoch, "a refused cancel stops nothing");
        assert!(running.is_none_or(|run| !run.token().is_cancelled()));
        cancels.issue(FAR_RUN);
        assert!(!cancels.arm(FAR_RUN).token().is_cancelled());
    }

    /// A cancel waiting for a run that a cancelled run took down with it
    /// never reaches a later run reusing the id.
    #[test]
    fn retiring_an_id_drops_the_cancel_waiting_for_it() {
        let cancels = cancels();
        cancels.issue(RUN);
        cancels.cancel(CancelTarget::Run(RUN));

        cancels.retire_below(RUN + 1);

        assert!(!cancels.arm(RUN).token().is_cancelled());
    }

    #[test]
    fn a_pre_cancel_spares_the_run_running_now() {
        let cancels = cancels();
        let running = cancels.arm(RUN);

        cancels.cancel(CancelTarget::Run(RUN + 1));

        assert!(!running.token().is_cancelled());
    }

    #[test_case(Some(RUN) ; "while_a_newer_run_runs")]
    #[test_case(None ; "while_idle")]
    fn an_ended_run_is_stale_and_stops_nothing(current: Option<u64>) {
        let cancels = cancels();
        drop(cancels.arm(RUN - 1));
        cancels.retire_below(RUN);
        let running = current.map(|run_id| cancels.arm(run_id));
        let epoch = cancels.epoch();

        let outcome = cancels.cancel(CancelTarget::Run(RUN - 1));

        assert_eq!(outcome, CancelOutcome::Stale { current });
        assert_eq!(cancels.epoch(), epoch, "a stale cancel stops nothing");
        assert!(running.is_none_or(|run| !run.token().is_cancelled()));
    }

    #[test]
    fn an_idle_cancel_stops_without_a_run() {
        let cancels = cancels();
        let epoch = cancels.epoch();

        assert_eq!(cancels.cancel(CancelTarget::Current), CancelOutcome::Idle);
        assert!(cancels.epoch() > epoch);
    }

    /// The mark of a run that ended goes with it, so a later run reusing the
    /// id (a TUI batch keeps its first entry's id) starts clean.
    #[test]
    fn an_ended_run_takes_its_cancel_with_it() {
        let cancels = cancels();
        let first = cancels.arm(RUN);
        cancels.cancel(CancelTarget::Run(RUN));
        drop(first);
        assert_eq!(cancels.current(), None);

        let again = cancels.arm(RUN);

        assert!(!again.token().is_cancelled());
    }

    #[test]
    fn cancel_all_reaches_the_running_run_and_drops_pending_cancels() {
        let cancels = cancels();
        let running = cancels.arm(RUN);
        cancels.cancel(CancelTarget::Run(RUN + 1));

        cancels.cancel_all();

        assert!(running.token().is_cancelled());
        drop(running);
        assert!(!cancels.arm(RUN + 1).token().is_cancelled());
    }

    #[test_case(true ; "automatic")]
    #[test_case(false ; "prompted")]
    fn only_the_running_run_is_reported_automatic(automatic: bool) {
        let cancels = cancels();
        let running = cancels.arm_as(RUN, automatic);

        assert_eq!(cancels.automatic(RUN), automatic);
        assert!(!cancels.automatic(RUN + 1));
        drop(running);
        assert!(!cancels.automatic(RUN));
    }

    #[test_case(None ; "while_idle")]
    #[test_case(Some(RUN) ; "while_a_run_runs")]
    fn a_boundary_follows_every_issued_id_and_ends_the_runs_below_it(running: Option<u64>) {
        let cancels = cancels();
        let running = running.map(|run_id| cancels.arm(run_id));
        cancels.issue(FAR_RUN);
        cancels.cancel(CancelTarget::Run(FAR_RUN));

        let boundary = cancels.open_boundary();

        assert_eq!(boundary, FAR_RUN + 1);
        assert!(
            running
                .as_ref()
                .is_none_or(|run| run.token().is_cancelled())
        );
        assert_eq!(
            cancels.cancel(CancelTarget::Run(FAR_RUN)),
            CancelOutcome::Stale {
                current: running.as_ref().map(ArmedRun::run_id)
            }
        );
        drop(running);
        assert!(!cancels.arm(FAR_RUN).token().is_cancelled());
        assert!(cancels.open_boundary() > boundary);
    }

    #[test]
    fn a_reserved_claim_keeps_its_id_below_the_next_boundary_and_issues_nothing() {
        let cancels = cancels();

        assert_eq!(cancels.reserve_claim(RUN, cancels.boundary()), Some(RUN));
        assert_eq!(
            cancels.cancel(CancelTarget::Run(RUN)),
            CancelOutcome::NotIssued
        );
        let boundary = cancels.open_boundary();

        assert_eq!(boundary, RUN + 1);
        assert_eq!(cancels.reserve_claim(RUN, RUN), None);
        assert_eq!(cancels.reserve_claim(RUN, boundary), Some(boundary));
    }

    #[test]
    fn a_released_claim_holds_back_no_boundary() {
        let released = cancels();

        released.reserve_claim(RUN, released.boundary());
        released.release_claim();

        assert_eq!(released.open_boundary(), cancels().open_boundary());
    }

    /// A client takes the session up while the session holds an id for a pick: the id stays
    /// the run's if the pick starts one, and is retired with the ids below the client's
    /// floor if nothing is picked.
    #[test_case(true => RUN ; "a_picked_run_keeps_its_id")]
    #[test_case(false => FAR_RUN ; "an_unpicked_id_is_retired")]
    fn a_client_taking_the_session_up_mid_pick_numbers_on_from_its_floor(picked: bool) -> u64 {
        let cancels = cancels();
        cancels.reserve_claim(RUN, cancels.boundary());

        cancels.retire_unstarted_below(FAR_RUN);
        let running = picked.then(|| cancels.arm(RUN));
        if !picked {
            cancels.release_claim();
        }

        drop(running);
        cancels.min_run_id()
    }

    #[test]
    fn cancel_running_leaves_the_epoch_to_its_caller() {
        let cancels = cancels();
        let running = cancels.arm(RUN);
        let epoch = cancels.epoch();

        cancels.cancel_running();

        assert!(running.token().is_cancelled());
        assert_eq!(cancels.epoch(), epoch);
    }

    #[test]
    fn a_boundary_leaves_startup_running_for_the_transition_to_wait_on() {
        let cancels = cancels();
        let startup = cancels.arm_startup(RUN);

        let boundary = cancels.open_boundary();

        assert!(!startup.token().is_cancelled());
        assert_eq!(cancels.boundary(), boundary);
        assert!(boundary > RUN);
        cancels.cancel_all();
        assert!(startup.token().is_cancelled());
    }
}
