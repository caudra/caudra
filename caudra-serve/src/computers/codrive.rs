//! Co-driving a computer's desktop: the run that drives it, which the desktop's viewers watch,
//! pause, let one step through, steer, and end as they would a browser tab's. A paused run's
//! input is refused before it reaches the desktop, and a step the user let through pauses it
//! again. Each call of a run drives the desktop under a lease of its own, so events and input of
//! a call that ended, or of a run the user ended, change nothing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_agent::tools::native::computer::wire::RUN_PAUSED;
use caudra_browser::codrive::{
    self, ANOTHER_RUN, CoDrive, Driving, NOT_DRIVEN, RunControl, RunEvent, RunStep, Waiting,
};
use caudra_computer::desktop::SendFailure;
use caudra_computer::desktop::control::Hold;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::Serialize;
use tokio::spawn;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::ComputerRefusal;

pub(super) const DESKTOP_NOT_DRIVEN: &str = "no run drives this desktop";
pub(crate) const DESKTOP_ANOTHER_RUN: &str =
    "another run drives this desktop; wait for it to end or resume it";
/// Why the input of a call whose lease no longer holds the desktop is refused.
pub(super) const DESKTOP_RUN_GONE: &str = "this call no longer drives the desktop: the user ended the run or a later call took it over, so no input was sent";
/// A desktop belongs to no project, so its waits name the computer alone.
const DESKTOP_PROJECT: &str = "";
/// What a desktop a session handed to the user waits under in place of a run, by the hold's
/// number.
const HOLD_PREFIX: &str = "hold-";

/// What a desktop's viewers show of the run that drives it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(super) struct RunView {
    pub driving: Option<Driving>,
    pub step: Option<ShownStep>,
}

/// The newest decision of the run that drives the desktop, its target in desktop pixels.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct ShownStep {
    pub run: String,
    #[serde(flatten)]
    pub step: RunStep,
}

/// The call that drives a desk: its agent's session, and the lease its drive events and input
/// carry.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    session: Option<String>,
    lease: Option<u64>,
}

struct Desk {
    codrive: CoDrive,
    step: Option<ShownStep>,
    view: watch::Sender<RunView>,
    holder: Option<Holder>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            codrive: CoDrive::default(),
            step: None,
            view: watch::channel(RunView::default()).0,
            holder: None,
        }
    }
}

impl Desk {
    /// Whether the call holding `lease` drives the desk now.
    fn held_by(&self, lease: Option<u64>) -> bool {
        self.holder
            .as_ref()
            .is_some_and(|holder| holder.lease == lease)
    }

    /// Refuses input under `lease` unless that call drives the desk. Input of no lease, as a
    /// session's own desktop calls send, goes by the pause alone.
    fn admits(&self, lease: Option<u64>) -> Result<(), &'static str> {
        match lease.is_none() || self.held_by(lease) {
            true => Ok(()),
            false => Err(DESKTOP_RUN_GONE),
        }
    }
}

/// The co-drive state of each computer's desktop.
#[derive(Default)]
pub(super) struct CoDrives {
    desks: Mutex<HashMap<ComputerId, Desk>>,
    waits: watch::Sender<Vec<Waiting>>,
}

impl CoDrives {
    fn desks(&self) -> MutexGuard<'_, HashMap<ComputerId, Desk>> {
        self.desks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The desktops whose runs stopped for the user, as they change, for the push notifier.
    pub(super) fn waits(&self) -> watch::Receiver<Vec<Waiting>> {
        self.waits.subscribe()
    }

    /// The desktops that wait for the user, as they change: those whose runs stopped for them,
    /// and those `holds` says a session handed to them. Follows both on a task of its own until
    /// `stop` or until no one watches.
    pub(super) fn desktop_waits(
        &self,
        mut holds: watch::Receiver<HashMap<ComputerId, Hold>>,
        stop: CancellationToken,
    ) -> watch::Receiver<Vec<Waiting>> {
        let mut runs = self.waits();
        let (told, waits) = watch::channel(Vec::new());
        spawn(async move {
            loop {
                let mut waiting = runs.borrow_and_update().clone();
                waiting.extend(
                    holds
                        .borrow_and_update()
                        .iter()
                        .map(|(computer, hold)| hold_wait(*computer, hold)),
                );
                told.send_if_modified(|told| {
                    let changed = *told != waiting;
                    *told = waiting;
                    changed
                });
                tokio::select! {
                    Ok(()) = runs.changed() => {}
                    Ok(()) = holds.changed() => {}
                    () = told.closed() => break,
                    () = stop.cancelled() => break,
                }
            }
        });
        waits
    }

    /// Changes `computer`'s desk, tells its viewers when what they show changed, and forgets a
    /// desk no run drives and no viewer watches.
    fn change<R>(&self, computer: ComputerId, change: impl FnOnce(&mut Desk) -> R) -> R {
        let mut desks = self.desks();
        let result = Self::change_desk(&mut desks, computer, change);
        let waiting: Vec<Waiting> = desks
            .iter()
            .filter_map(|(computer, desk)| {
                desk.codrive.waiting(DESKTOP_PROJECT, &computer.to_string())
            })
            .collect();
        self.waits.send_if_modified(|told| {
            let changed = *told != waiting;
            *told = waiting;
            changed
        });
        result
    }

    fn change_desk<R>(
        desks: &mut HashMap<ComputerId, Desk>,
        computer: ComputerId,
        change: impl FnOnce(&mut Desk) -> R,
    ) -> R {
        let desk = desks.entry(computer).or_default();
        let result = change(desk);
        let driving = desk.codrive.view();
        if driving.is_none() {
            desk.step = None;
            desk.holder = None;
        }
        let now = RunView {
            driving,
            step: desk.step.clone(),
        };
        desk.view.send_if_modified(|shown| {
            let changed = *shown != now;
            *shown = now;
            changed
        });
        if desk.codrive.run_id().is_none() && desk.view.receiver_count() == 0 {
            desks.remove(&computer);
        }
        result
    }

    /// What run `event` of agent `session`'s call under `lease` tells `computer`'s desktop. A
    /// start takes over a desk an earlier call of the same session left driven, as a call that
    /// died before its end went out does. A step of a call that no longer drives the desk is
    /// refused, and its end changes nothing.
    pub(super) fn on_run(
        &self,
        computer: ComputerId,
        session: Option<String>,
        lease: Option<u64>,
        event: RunEvent,
    ) -> Result<(), ComputerRefusal> {
        self.change(computer, |desk| match event {
            RunEvent::Start { run, goal } => {
                let stale = desk.holder.as_ref().is_some_and(|holder| {
                    holder.session.is_some()
                        && holder.session == session
                        && desk.codrive.run_id() != Some(run.as_str())
                });
                if stale {
                    desk.codrive = CoDrive::default();
                }
                desk.codrive.start(run, &goal, session.clone())?;
                desk.step = None;
                desk.holder = Some(Holder { session, lease });
                Ok(())
            }
            RunEvent::End { run, waiting } => match desk.held_by(lease) {
                true => desk.codrive.end(&run, waiting.as_deref()),
                false => Ok(()),
            },
            RunEvent::Step { run, step } => {
                if !desk.held_by(lease) {
                    return Err(DESKTOP_RUN_GONE);
                }
                desk.codrive.driven_by(&run)?;
                desk.step = Some(ShownStep {
                    run,
                    step: codrive::bounded(step),
                });
                Ok(())
            }
        })
        .map_err(refused)
    }

    /// What the run driving `computer`'s desktop reads before a step, `None` when no run drives
    /// it under `lease`. Only that run, as `reader`, takes the user's steer texts.
    pub(super) fn control(
        &self,
        computer: ComputerId,
        reader: &str,
        lease: Option<u64>,
    ) -> Option<RunControl> {
        self.change(computer, |desk| match desk.held_by(lease) {
            true => desk.codrive.control(Some(reader)),
            false => None,
        })
    }

    /// Admits one input to `computer`'s desktop under `lease`: refused while the user holds its
    /// run paused, unless the input takes the one step they let through, and refused for a call
    /// that no longer drives the desktop.
    pub(super) fn admit(
        &self,
        computer: ComputerId,
        lease: Option<u64>,
    ) -> Result<Permit<'_>, ComputerRefusal> {
        let stepping = match self.desks().get_mut(&computer) {
            Some(desk) => desk.admits(lease).and_then(|()| desk.codrive.reserve()),
            None if lease.is_some() => Err(DESKTOP_RUN_GONE),
            None => Ok(false),
        }
        .map_err(refused)?;
        Ok(Permit {
            codrives: self,
            computer,
            lease,
            stepping,
            went_out: AtomicBool::new(false),
        })
    }

    /// Changes how the run driving `computer`'s desktop goes on, as a viewer asked.
    pub(super) fn user(
        &self,
        computer: ComputerId,
        change: impl FnOnce(&mut CoDrive) -> Result<(), &'static str>,
    ) -> Result<(), String> {
        self.change(computer, |desk| change(&mut desk.codrive))
            .map_err(|refusal| refused(refusal).to_string())
    }

    /// Whether a run drives `computer`'s desktop, waiting on its agent's decisions or not.
    pub(super) fn driven(&self, computer: ComputerId) -> bool {
        self.desks()
            .get(&computer)
            .is_some_and(|desk| desk.holder.is_some())
    }

    /// The agent session whose run drives `computer`'s desktop, when a session's run does.
    pub(super) fn driver(&self, computer: ComputerId) -> Option<String> {
        self.desks()
            .get(&computer)?
            .holder
            .as_ref()?
            .session
            .clone()
    }

    /// What `computer`'s viewers show of its run, as it changes.
    pub(super) fn watch(&self, computer: ComputerId) -> watch::Receiver<RunView> {
        self.desks().entry(computer).or_default().view.subscribe()
    }

    /// Forgets `computer`'s desk once no viewer watches it and no run drives it, as when the
    /// last viewer left.
    pub(super) fn unwatched(&self, computer: ComputerId) {
        let mut desks = self.desks();
        if desks.contains_key(&computer) {
            Self::change_desk(&mut desks, computer, |_| ());
        }
    }

    /// Forgets the run that drove `computer`'s desktop, as when the computer stopped or went
    /// away: its viewers show no run, and its calls drive it no more.
    pub(super) fn forget(&self, computer: ComputerId) {
        self.change(computer, |desk| desk.codrive = CoDrive::default());
    }
}

/// One input [`CoDrives::admit`] let through, which takes the step the user let through, if it
/// did, until it turns out none of the input went out.
pub(super) struct Permit<'a> {
    codrives: &'a CoDrives,
    computer: ComputerId,
    lease: Option<u64>,
    stepping: bool,
    went_out: AtomicBool,
}

impl Permit<'_> {
    /// Refuses the input once the user paused the run since it was admitted, unless it took the
    /// step they let through, or once its call no longer drives the desktop. Checked while the
    /// desktop's input is held, right before it goes out.
    pub(super) fn recheck(&self) -> Result<(), ComputerRefusal> {
        match self.codrives.desks().get(&self.computer) {
            Some(desk) => desk
                .admits(self.lease)
                .and_then(|()| desk.codrive.still_admits(self.stepping)),
            None if self.lease.is_some() => Err(DESKTOP_RUN_GONE),
            None => Ok(()),
        }
        .map_err(refused)
    }

    /// Sends the input `send` makes, which uses this permit up unless the desktop refused it
    /// before any of it went out.
    pub(super) async fn sending<T>(
        &self,
        send: impl Future<Output = Result<T, SendFailure>>,
    ) -> Result<T, SendFailure> {
        let earlier = self.went_out.swap(true, Ordering::SeqCst);
        let sent = send.await;
        if let Err(failure) = &sent
            && !failure.maybe_sent
            && !earlier
        {
            self.went_out.store(false, Ordering::SeqCst);
        }
        sent
    }

    /// Marks the input gone out where it went no other way than [`Self::sending`].
    pub(super) fn mark_sent(&self) {
        self.went_out.store(true, Ordering::SeqCst);
    }
}

impl Drop for Permit<'_> {
    /// Gives the user's step back when none of the input went out.
    fn drop(&mut self) {
        if !self.stepping || self.went_out.load(Ordering::SeqCst) {
            return;
        }
        let lease = self.lease;
        self.codrives.change(self.computer, |desk| {
            if desk.admits(lease).is_ok() {
                desk.codrive.unreserve();
            }
        });
    }
}

/// A co-drive refusal in a desktop's words.
fn refused(refusal: &'static str) -> ComputerRefusal {
    let message = match refusal {
        codrive::RUN_PAUSED => RUN_PAUSED,
        NOT_DRIVEN => DESKTOP_NOT_DRIVEN,
        ANOTHER_RUN => DESKTOP_ANOTHER_RUN,
        other => other,
    };
    ComputerRefusal::Request {
        status: StatusCode::CONFLICT,
        message: message.to_owned(),
    }
}

/// The wait of `computer`'s desktop that a session handed to the user with `hold`.
fn hold_wait(computer: ComputerId, hold: &Hold) -> Waiting {
    Waiting {
        project: DESKTOP_PROJECT.to_owned(),
        tab: computer.to_string(),
        run: format!("{HOLD_PREFIX}{}", hold.id),
        session: Some(hold.session.clone()),
        reason: hold.reason.clone().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_agent::tools::native::computer::wire::RUN_PAUSED;
    use caudra_browser::codrive::{CoDrive, RunEvent, RunStep, StepStatus, Waiting};
    use caudra_computer::desktop::control::Controls;
    use caudra_computer::desktop::{DesktopError, SendFailure};
    use caudra_storage::id::ComputerId;
    use futures_lite::future;
    use test_case::test_case;
    use tokio::sync::watch;
    use tokio::time::timeout;
    use tokio_util::sync::CancellationToken;

    use super::{CoDrives, DESKTOP_ANOTHER_RUN, DESKTOP_NOT_DRIVEN, DESKTOP_RUN_GONE, Permit};
    use crate::computers::ComputerRefusal;

    const RUN: &str = "crn_save-hello";
    const OTHER_RUN: &str = "crn_other";
    const GOAL: &str = "save hello";
    const SESSION: &str = "s1";
    const OTHER_SESSION: &str = "s2";
    const STEER: &str = "use the File menu";
    const REASON: &str = "the save dialog asks for a password";
    const LEASE: Option<u64> = Some(41);
    const LATER_LEASE: Option<u64> = Some(42);
    const WAIT: Duration = Duration::from_secs(10);

    fn started(
        codrives: &CoDrives,
        computer: ComputerId,
        run: &str,
        session: &str,
        lease: Option<u64>,
    ) -> Result<(), String> {
        let event = RunEvent::Start {
            run: run.to_owned(),
            goal: GOAL.to_owned(),
        };
        codrives
            .on_run(computer, Some(session.to_owned()), lease, event)
            .map_err(|refusal| refusal.to_string())
    }

    fn start(codrives: &CoDrives, computer: ComputerId, run: &str) -> Result<(), String> {
        started(codrives, computer, run, SESSION, LEASE)
    }

    fn ended(run: &str) -> RunEvent {
        RunEvent::End {
            run: run.to_owned(),
            waiting: None,
        }
    }

    fn step() -> RunStep {
        RunStep {
            op: Some("click".to_owned()),
            target: Some([10.0, 20.0, 32.0, 32.0]),
            top: Vec::new(),
            status: StepStatus::Acting,
        }
    }

    fn refusal(admitted: Result<Permit<'_>, ComputerRefusal>) -> Option<String> {
        admitted.err().map(|refusal| refusal.to_string())
    }

    /// Sends under `permit` an input the desktop fails, some of it gone out when `maybe_sent`.
    fn failed(permit: &Permit<'_>, maybe_sent: bool) {
        let failure = SendFailure {
            error: DesktopError::ScreenChanged,
            maybe_sent,
        };
        let sent = future::block_on(permit.sending(async { Err::<(), _>(failure) }));
        assert!(sent.is_err());
    }

    #[test]
    fn a_paused_run_admits_one_step_the_user_let_through() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives.user(computer, CoDrive::pause).unwrap();
        let paused = refusal(codrives.admit(computer, LEASE));
        codrives.user(computer, CoDrive::step).unwrap();
        let stepping = codrives.admit(computer, LEASE).unwrap();
        let second = refusal(codrives.admit(computer, LEASE));
        stepping.mark_sent();
        drop(stepping);
        let after = refusal(codrives.admit(computer, LEASE));
        assert_eq!(paused.as_deref(), Some(RUN_PAUSED));
        assert_eq!(second.as_deref(), Some(RUN_PAUSED));
        assert_eq!(after.as_deref(), Some(RUN_PAUSED));
    }

    #[test]
    fn a_pause_holds_back_an_input_admitted_before_it_and_grants_no_step() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        let permit = codrives.admit(computer, LEASE).unwrap();
        codrives.user(computer, CoDrive::pause).unwrap();

        let rechecked = permit.recheck().err().map(|refusal| refusal.to_string());
        drop(permit);

        assert_eq!(rechecked.as_deref(), Some(RUN_PAUSED));
        assert_eq!(
            refusal(codrives.admit(computer, LEASE)).as_deref(),
            Some(RUN_PAUSED)
        );
    }

    #[test_case(false, None ; "refused_unsent_gives_the_step_back")]
    #[test_case(true, Some(RUN_PAUSED) ; "maybe_sent_uses_it_up")]
    fn an_input_that_took_the_step(maybe_sent: bool, next: Option<&str>) {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives.user(computer, CoDrive::pause).unwrap();
        codrives.user(computer, CoDrive::step).unwrap();
        let permit = codrives.admit(computer, LEASE).unwrap();

        failed(&permit, maybe_sent);
        drop(permit);

        assert_eq!(refusal(codrives.admit(computer, LEASE)).as_deref(), next);
    }

    #[test]
    fn an_old_input_ending_after_the_user_let_another_step_through_keeps_that_step() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives.user(computer, CoDrive::pause).unwrap();
        codrives.user(computer, CoDrive::step).unwrap();
        let old = codrives.admit(computer, LEASE).unwrap();
        old.mark_sent();

        codrives.user(computer, CoDrive::step).unwrap();
        drop(old);

        assert!(codrives.admit(computer, LEASE).is_ok());
    }

    #[test]
    fn a_late_end_of_a_cancelled_call_leaves_the_resumed_call_driving() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        started(&codrives, computer, RUN, SESSION, LATER_LEASE).unwrap();

        codrives.on_run(computer, None, LEASE, ended(RUN)).unwrap();
        let late_step = RunEvent::Step {
            run: RUN.to_owned(),
            step: step(),
        };
        let stepped = codrives.on_run(computer, None, LEASE, late_step);

        assert_eq!(
            stepped.map_err(|refusal| refusal.to_string()),
            Err(DESKTOP_RUN_GONE.to_owned())
        );
        assert!(codrives.control(computer, RUN, LATER_LEASE).is_some());
        assert!(codrives.control(computer, RUN, LEASE).is_none());
        assert_eq!(
            refusal(codrives.admit(computer, LEASE)).as_deref(),
            Some(DESKTOP_RUN_GONE)
        );
    }

    #[test_case(SESSION, Ok(()) ; "the_same_session_takes_over_a_stale_desk")]
    #[test_case(OTHER_SESSION, Err(DESKTOP_ANOTHER_RUN.to_owned()) ; "another_session_is_refused")]
    fn another_runs_start_on_a_driven_desktop(session: &str, expected: Result<(), String>) {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();

        let taken = started(&codrives, computer, OTHER_RUN, session, LATER_LEASE);

        assert_eq!(taken, expected);
        assert_eq!(
            refusal(codrives.admit(computer, LEASE)).is_some(),
            expected.is_ok()
        );
    }

    #[test]
    fn a_run_the_user_ended_takes_no_more_input_of_its_call() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();

        codrives.user(computer, CoDrive::release).unwrap();

        assert_eq!(
            refusal(codrives.admit(computer, LEASE)).as_deref(),
            Some(DESKTOP_RUN_GONE)
        );
        assert!(codrives.control(computer, RUN, LEASE).is_none());
        assert!(codrives.admit(computer, None).is_ok());
    }

    #[test]
    fn only_the_driving_run_reads_the_steer_texts() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives
            .user(computer, |codrive| codrive.steer(STEER))
            .unwrap();
        let other = codrives.control(computer, OTHER_RUN, LEASE).unwrap().steer;
        let read = codrives.control(computer, RUN, LEASE).unwrap().steer;
        let again = codrives.control(computer, RUN, LEASE).unwrap().steer;
        assert!(other.is_empty());
        assert_eq!(read, [STEER]);
        assert!(again.is_empty());
    }

    async fn waits_until(
        waits: &mut watch::Receiver<Vec<Waiting>>,
        done: impl FnMut(&Vec<Waiting>) -> bool,
    ) -> Vec<Waiting> {
        timeout(WAIT, waits.wait_for(done))
            .await
            .unwrap()
            .unwrap()
            .clone()
    }

    #[tokio::test]
    async fn a_desktop_handed_to_the_user_waits_until_they_hand_it_back() {
        let codrives = CoDrives::default();
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let mut waits = codrives.desktop_waits(controls.holds(), CancellationToken::new());

        controls
            .handoff(computer, SESSION, Some(REASON.to_owned()), None)
            .unwrap();
        let waiting = waits_until(&mut waits, |waiting| !waiting.is_empty()).await;
        assert!(controls.hand_back(computer, controls.generation(computer), None));
        let handed_back = waits_until(&mut waits, Vec::is_empty).await;

        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].tab, computer.to_string());
        assert_eq!(waiting[0].session.as_deref(), Some(SESSION));
        assert_eq!(waiting[0].reason, REASON);
        assert!(handed_back.is_empty());
    }

    #[test]
    fn viewers_see_the_run_and_its_step_until_it_ends() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        let mut view = codrives.watch(computer);
        start(&codrives, computer, RUN).unwrap();
        let event = RunEvent::Step {
            run: RUN.to_owned(),
            step: step(),
        };
        codrives.on_run(computer, None, LEASE, event).unwrap();
        assert!(view.has_changed().unwrap());
        let shown = view.borrow_and_update().clone();
        codrives.on_run(computer, None, LEASE, ended(RUN)).unwrap();
        assert_eq!(shown.driving.unwrap().run, RUN);
        assert_eq!(shown.step.unwrap().step, step());
        assert_eq!(*view.borrow_and_update(), Default::default());
    }

    #[test]
    fn a_desk_undriven_is_refused_in_a_desktops_words() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        let undriven = codrives.user(computer, CoDrive::pause).unwrap_err();
        assert_eq!(undriven, DESKTOP_NOT_DRIVEN);
    }

    #[test]
    fn a_run_that_stopped_for_the_user_waits_until_they_let_it_go_on() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        let mut waits = codrives.waits();
        start(&codrives, computer, RUN).unwrap();
        let end = RunEvent::End {
            run: RUN.to_owned(),
            waiting: Some(REASON.to_owned()),
        };
        codrives.on_run(computer, None, LEASE, end).unwrap();
        let waiting = waits.borrow_and_update().clone();
        codrives.user(computer, CoDrive::resume).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].run, RUN);
        assert_eq!(waiting[0].tab, computer.to_string());
        assert_eq!(waiting[0].session.as_deref(), Some(SESSION));
        assert_eq!(waiting[0].reason, REASON);
        assert!(waits.has_changed().unwrap());
        assert!(waits.borrow_and_update().is_empty());
    }

    #[test]
    fn a_desk_no_run_drives_and_no_viewer_watches_is_forgotten() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives.on_run(computer, None, LEASE, ended(RUN)).unwrap();
        assert!(codrives.desks().is_empty());
    }

    #[test]
    fn a_desk_is_forgotten_once_its_last_viewer_leaves() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        let view = codrives.watch(computer);

        drop(view);
        codrives.unwatched(computer);

        assert!(codrives.desks().is_empty());
    }

    #[test]
    fn a_stopped_computers_run_drives_its_desktop_no_more() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        let view = codrives.watch(computer);
        start(&codrives, computer, RUN).unwrap();

        codrives.forget(computer);

        assert_eq!(*view.borrow(), Default::default());
        assert_eq!(
            refusal(codrives.admit(computer, LEASE)).as_deref(),
            Some(DESKTOP_RUN_GONE)
        );
    }
}
