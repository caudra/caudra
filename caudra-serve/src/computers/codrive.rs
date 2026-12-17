//! Co-driving a computer's desktop: the run that drives it, which the desktop's viewers watch,
//! pause, let one step through, and steer as they would a browser tab's. A paused run's input
//! is refused before it reaches the desktop, and a step the user let through pauses it again.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_agent::tools::native::computer::wire::RUN_PAUSED;
use caudra_browser::codrive::{
    self, ANOTHER_RUN, CoDrive, Driving, NOT_DRIVEN, RunControl, RunEvent, RunStep, Waiting,
};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::Serialize;
use tokio::sync::watch;

use super::ComputerRefusal;

pub(super) const DESKTOP_NOT_DRIVEN: &str = "no run drives this desktop";
pub(super) const DESKTOP_ANOTHER_RUN: &str =
    "another run drives this desktop; wait for it to end or resume it";
/// A desktop belongs to no project, so its waits name the computer alone.
const DESKTOP_PROJECT: &str = "";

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

struct Desk {
    codrive: CoDrive,
    step: Option<ShownStep>,
    view: watch::Sender<RunView>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            codrive: CoDrive::default(),
            step: None,
            view: watch::channel(RunView::default()).0,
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

    /// What run `event` of agent `session` tells `computer`'s desktop.
    pub(super) fn on_run(
        &self,
        computer: ComputerId,
        session: Option<String>,
        event: RunEvent,
    ) -> Result<(), ComputerRefusal> {
        self.change(computer, |desk| match event {
            RunEvent::Start { run, goal } => {
                desk.codrive.start(run, &goal, session)?;
                desk.step = None;
                Ok(())
            }
            RunEvent::End { run, waiting } => desk.codrive.end(&run, waiting.as_deref()),
            RunEvent::Step { run, step } => {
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
    /// it. Only that run, as `reader`, takes the user's steer texts.
    pub(super) fn control(&self, computer: ComputerId, reader: &str) -> Option<RunControl> {
        self.change(computer, |desk| desk.codrive.control(Some(reader)))
    }

    /// Refuses input to `computer`'s desktop while the user holds its run paused.
    pub(super) fn admit(&self, computer: ComputerId) -> Result<(), ComputerRefusal> {
        self.desks()
            .get(&computer)
            .map_or(Ok(()), |desk| desk.codrive.admit())
            .map_err(refused)
    }

    /// Input went out on `computer`'s desktop, which uses up the step the user let through.
    pub(super) fn stepped(&self, computer: ComputerId) {
        self.change(computer, |desk| desk.codrive.stepped());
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

    /// What `computer`'s viewers show of its run, as it changes.
    pub(super) fn watch(&self, computer: ComputerId) -> watch::Receiver<RunView> {
        self.desks().entry(computer).or_default().view.subscribe()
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

#[cfg(test)]
mod tests {
    use caudra_agent::tools::native::computer::wire::RUN_PAUSED;
    use caudra_browser::codrive::{CoDrive, RunEvent, RunStep, StepStatus};
    use caudra_storage::id::ComputerId;

    use super::{CoDrives, DESKTOP_ANOTHER_RUN, DESKTOP_NOT_DRIVEN};

    const RUN: &str = "crn_save-hello";
    const OTHER_RUN: &str = "crn_other";
    const GOAL: &str = "save hello";
    const SESSION: &str = "s1";
    const STEER: &str = "use the File menu";
    const REASON: &str = "the save dialog asks for a password";

    fn start(codrives: &CoDrives, computer: ComputerId, run: &str) -> Result<(), String> {
        let event = RunEvent::Start {
            run: run.to_owned(),
            goal: GOAL.to_owned(),
        };
        codrives
            .on_run(computer, Some(SESSION.to_owned()), event)
            .map_err(|refusal| refusal.to_string())
    }

    fn step() -> RunStep {
        RunStep {
            op: Some("click".to_owned()),
            target: Some([10.0, 20.0, 32.0, 32.0]),
            top: Vec::new(),
            status: StepStatus::Acting,
        }
    }

    #[test]
    fn a_paused_run_admits_one_step_the_user_let_through() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives.user(computer, CoDrive::pause).unwrap();
        let paused = codrives.admit(computer).unwrap_err().to_string();
        codrives.user(computer, CoDrive::step).unwrap();
        let stepping = codrives.admit(computer);
        codrives.stepped(computer);
        let after = codrives.admit(computer).unwrap_err().to_string();
        assert_eq!(paused, RUN_PAUSED);
        assert!(stepping.is_ok());
        assert_eq!(after, RUN_PAUSED);
    }

    #[test]
    fn only_the_driving_run_reads_the_steer_texts() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        start(&codrives, computer, RUN).unwrap();
        codrives
            .user(computer, |codrive| codrive.steer(STEER))
            .unwrap();
        let other = codrives.control(computer, OTHER_RUN).unwrap().steer;
        let read = codrives.control(computer, RUN).unwrap().steer;
        let again = codrives.control(computer, RUN).unwrap().steer;
        assert!(other.is_empty());
        assert_eq!(read, [STEER]);
        assert!(again.is_empty());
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
        codrives.on_run(computer, None, event).unwrap();
        assert!(view.has_changed().unwrap());
        let shown = view.borrow_and_update().clone();
        let end = RunEvent::End {
            run: RUN.to_owned(),
            waiting: None,
        };
        codrives.on_run(computer, None, end).unwrap();
        assert_eq!(shown.driving.unwrap().run, RUN);
        assert_eq!(shown.step.unwrap().step, step());
        assert_eq!(*view.borrow_and_update(), Default::default());
    }

    #[test]
    fn another_run_is_refused_in_a_desktops_words() {
        let codrives = CoDrives::default();
        let computer = ComputerId::generate();
        let undriven = codrives.user(computer, CoDrive::pause).unwrap_err();
        start(&codrives, computer, RUN).unwrap();
        let another = start(&codrives, computer, OTHER_RUN).unwrap_err();
        assert_eq!(undriven, DESKTOP_NOT_DRIVEN);
        assert_eq!(another, DESKTOP_ANOTHER_RUN);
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
        codrives.on_run(computer, None, end).unwrap();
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
        let end = RunEvent::End {
            run: RUN.to_owned(),
            waiting: None,
        };
        codrives.on_run(computer, None, end).unwrap();
        assert!(codrives.desks().is_empty());
    }
}
