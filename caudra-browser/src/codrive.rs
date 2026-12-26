//! Co-driving: a run the agent drives on a tab while the user watches it. The user can pause the
//! run, let one step through, and steer it with text the run reads as guidance, without taking
//! the tab over. A run that stops for the user leaves the tab waiting, with why, until it goes on.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub const RUN_PAUSED: &str =
    "the user paused the run on this tab; observe again once they resume it";
pub const NOT_DRIVEN: &str = "no run drives this tab";
pub const ANOTHER_RUN: &str = "another run drives this tab; open another tab or wait for it to end";
pub const EMPTY_STEER: &str = "write what the run should do";
/// Why a run whose call ended while the user held it paused waits.
pub const PAUSED_BY_USER: &str = "the user paused the run";
/// Steer texts every side refuses, which the web UI's schema test reads too.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub const BLANK_STEERS: [&str; 3] = ["", "   ", "\n\t "];
/// Steer texts a tab keeps until the run reads them, the oldest dropped first.
pub const MAX_STEERS: usize = 8;
pub const MAX_STEER_CHARS: usize = 500;
pub const MAX_GOAL_CHARS: usize = 200;
pub const MAX_REASON_CHARS: usize = 300;
/// The likeliest actions one step shows.
pub const MAX_LIKELY: usize = 5;
pub const MAX_LIKELY_CHARS: usize = 80;

/// What the driver tells a tab about the run that drives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunEvent {
    /// The run drives the tab from now on, which the calling session's agent controls then.
    Start { run: String, goal: String },
    /// One decision of run `run`, which the tab's viewers draw.
    Step { run: String, step: RunStep },
    /// Run `run`'s call ended: the tab waits for the user while `waiting` says why, else it is
    /// driven no more.
    End {
        run: String,
        #[serde(default)]
        waiting: Option<String>,
    },
}

/// One decision of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStep {
    /// The op it takes, `None` when it takes none.
    pub op: Option<String>,
    /// The element it acts on: `x`, `y`, width and height in CSS pixels of the viewport.
    pub target: Option<[f64; 4]>,
    /// The likeliest actions it weighed, likeliest first.
    pub top: Vec<Likely>,
    pub status: StepStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Likely {
    pub label: String,
    pub probability: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
    /// It is about to act on `target`.
    Acting,
    /// It stopped for the user, as for a human check.
    Waiting,
    /// It stopped for guidance or text from the agent.
    Stopped,
    Done,
}

/// What a driven tab tells the run before a step, with an observation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunControl {
    pub paused: bool,
    /// The user let one step through the pause.
    pub step: bool,
    /// What the user wrote to the run since it last looked, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steer: Vec<String>,
}

/// The run that drives a tab, as the tab list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Driving {
    pub run: String,
    pub goal: String,
    pub paused: bool,
    /// Why the run waits for the user.
    pub waiting: Option<String>,
}

/// A tab that waits for the user, for a notification to name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub project: String,
    pub tab: String,
    pub run: String,
    pub session: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    id: String,
    goal: String,
    session: Option<String>,
}

/// The co-drive state of a tab, or of a computer's desktop.
#[derive(Debug, Default)]
pub struct CoDrive {
    run: Option<Run>,
    paused: bool,
    step: bool,
    steer: VecDeque<String>,
    waiting: Option<String>,
}

impl CoDrive {
    /// Run `id` drives the tab, unless another run's call drives it now. Another run's start on a
    /// tab left waiting leaves nothing of the one before.
    pub fn start(
        &mut self,
        id: String,
        goal: &str,
        session: Option<String>,
    ) -> Result<(), &'static str> {
        if self.run.as_ref().is_some_and(|run| run.id != id) {
            if self.waiting.is_none() {
                return Err(ANOTHER_RUN);
            }
            *self = Self::default();
        }
        self.run = Some(Run {
            id,
            goal: clip(goal, MAX_GOAL_CHARS),
            session,
        });
        self.waiting = None;
        Ok(())
    }

    /// Run `id`'s call ended, which leaves a tab no run drives as it is. A run the user holds
    /// paused waits for them, so its next call starts paused too.
    pub fn end(&mut self, id: &str, waiting: Option<&str>) -> Result<(), &'static str> {
        let Some(run) = &self.run else {
            return Ok(());
        };
        if run.id != id {
            return Err(ANOTHER_RUN);
        }
        match waiting.or(self.paused.then_some(PAUSED_BY_USER)) {
            Some(reason) => self.waiting = Some(clip(reason, MAX_REASON_CHARS)),
            None => *self = Self::default(),
        }
        Ok(())
    }

    /// The user ends the run that drives the tab: it drives it no more, and its next look finds
    /// so.
    pub fn release(&mut self) -> Result<(), &'static str> {
        self.driven_or_refuse()?;
        *self = Self::default();
        Ok(())
    }

    /// Refuses a step of any run but the one that drives the tab.
    pub fn driven_by(&self, id: &str) -> Result<(), &'static str> {
        match &self.run {
            Some(run) if run.id == id => Ok(()),
            Some(_) => Err(ANOTHER_RUN),
            None => Err(NOT_DRIVEN),
        }
    }

    pub fn pause(&mut self) -> Result<(), &'static str> {
        self.driven_or_refuse()?;
        self.paused = true;
        Ok(())
    }

    /// Lets the run go on: out of a pause, and past what it waited for.
    pub fn resume(&mut self) -> Result<(), &'static str> {
        self.driven_or_refuse()?;
        self.paused = false;
        self.step = false;
        self.waiting = None;
        Ok(())
    }

    /// Lets one step through and pauses after it.
    pub fn step(&mut self) -> Result<(), &'static str> {
        self.driven_or_refuse()?;
        self.paused = true;
        self.step = true;
        self.waiting = None;
        Ok(())
    }

    pub fn steer(&mut self, text: &str) -> Result<(), &'static str> {
        self.driven_or_refuse()?;
        let text = clip(text, MAX_STEER_CHARS);
        if text.is_empty() {
            return Err(EMPTY_STEER);
        }
        if self.steer.len() == MAX_STEERS {
            self.steer.pop_front();
        }
        self.steer.push_back(text);
        Ok(())
    }

    /// What the run reads before a step. Only run `reader` takes the steer texts, when it drives
    /// the tab.
    pub fn control(&mut self, reader: Option<&str>) -> Option<RunControl> {
        let run = self.run.as_ref()?;
        let steer = match reader == Some(run.id.as_str()) {
            true => self.steer.drain(..).collect(),
            false => Vec::new(),
        };
        Some(RunControl {
            paused: self.paused,
            step: self.step,
            steer,
        })
    }

    /// Whether the run may act: not while paused unless the user let a step through.
    pub fn admit(&self) -> Result<(), &'static str> {
        match self.paused && !self.step {
            true => Err(RUN_PAUSED),
            false => Ok(()),
        }
    }

    /// The run took the step the user let through.
    pub fn stepped(&mut self) {
        self.step = false;
    }

    /// Admits one input as [`Self::admit`] does, and answers whether it takes the step the user
    /// let through, which no other input takes then.
    pub fn reserve(&mut self) -> Result<bool, &'static str> {
        self.admit()?;
        let stepping = self.paused;
        if stepping {
            self.step = false;
        }
        Ok(stepping)
    }

    /// Gives the user's step back to them: the input that took it sent nothing.
    pub fn unreserve(&mut self) {
        if self.paused {
            self.step = true;
        }
    }

    /// Whether an input admitted earlier may still go out: not once the user paused the run,
    /// unless it took the step they let through.
    pub fn still_admits(&self, stepping: bool) -> Result<(), &'static str> {
        match self.paused && !stepping {
            true => Err(RUN_PAUSED),
            false => Ok(()),
        }
    }

    /// The agent session whose run drives the tab, when a session's run does.
    pub(crate) fn session(&self) -> Option<&str> {
        self.run.as_ref()?.session.as_deref()
    }

    /// The run that drives the tab.
    pub fn run_id(&self) -> Option<&str> {
        self.run.as_ref().map(|run| run.id.as_str())
    }

    pub fn view(&self) -> Option<Driving> {
        self.run.as_ref().map(|run| Driving {
            run: run.id.clone(),
            goal: run.goal.clone(),
            paused: self.paused,
            waiting: self.waiting.clone(),
        })
    }

    /// The tab as a notification names it while its run waits for the user, never for a pause
    /// the user made themselves.
    pub fn waiting(&self, project: &str, tab: &str) -> Option<Waiting> {
        let run = self.run.as_ref()?;
        let reason = self
            .waiting
            .clone()
            .filter(|reason| reason != PAUSED_BY_USER)?;
        Some(Waiting {
            project: project.to_owned(),
            tab: tab.to_owned(),
            run: run.id.clone(),
            session: run.session.clone(),
            reason,
        })
    }

    fn driven_or_refuse(&self) -> Result<(), &'static str> {
        match self.run {
            Some(_) => Ok(()),
            None => Err(NOT_DRIVEN),
        }
    }
}

/// `step` within its bounds: so many likely actions, each label so long.
pub fn bounded(mut step: RunStep) -> RunStep {
    step.top.truncate(MAX_LIKELY);
    for likely in &mut step.top {
        likely.label = clip(&likely.label, MAX_LIKELY_CHARS);
    }
    step
}

pub fn clip(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        ANOTHER_RUN, BLANK_STEERS, CoDrive, EMPTY_STEER, Likely, MAX_LIKELY, MAX_LIKELY_CHARS,
        MAX_STEERS, NOT_DRIVEN, PAUSED_BY_USER, RUN_PAUSED, RunStep, StepStatus, bounded,
    };

    const RUN: &str = "brn_sign-up";
    const OTHER_RUN: &str = "brn_check-prices";
    const GOAL: &str = "Sign up";
    const STEER: &str = "use the work address";
    const HANDOFF: &str = "a person has to solve the check";
    const PROFILE: &str = "p";
    const TAB: &str = "t";
    const LIKELY_PROBABILITY: f64 = 0.1;

    fn driven() -> CoDrive {
        let mut codrive = CoDrive::default();
        codrive.start(RUN.to_owned(), GOAL, None).unwrap();
        codrive
    }

    #[test]
    fn a_tab_no_run_drives_takes_no_co_drive_input() {
        let mut codrive = CoDrive::default();

        assert_eq!(codrive.control(Some(RUN)), None);
        assert_eq!(codrive.pause(), Err(NOT_DRIVEN));
        assert_eq!(codrive.steer(STEER), Err(NOT_DRIVEN));
    }

    #[test]
    fn a_paused_run_acts_only_on_the_step_let_through() {
        let mut codrive = driven();

        codrive.pause().unwrap();
        let paused = codrive.admit();
        codrive.step().unwrap();
        let stepping = codrive.admit();
        codrive.stepped();
        let after = codrive.admit();
        codrive.resume().unwrap();

        assert_eq!(paused, Err(RUN_PAUSED));
        assert_eq!(stepping, Ok(()));
        assert_eq!(after, Err(RUN_PAUSED));
        assert_eq!(codrive.admit(), Ok(()));
        assert!(!codrive.view().unwrap().paused);
    }

    #[test]
    fn steer_texts_queue_until_the_run_reads_them_once() {
        let mut codrive = driven();
        for index in 0..=MAX_STEERS {
            codrive.steer(&format!("{STEER} {index}")).unwrap();
        }

        let unread = codrive.control(None).unwrap().steer;
        let other = codrive.control(Some(OTHER_RUN)).unwrap().steer;
        let read = codrive.control(Some(RUN)).unwrap().steer;

        assert!(unread.is_empty() && other.is_empty());
        assert_eq!(read.len(), MAX_STEERS);
        assert_eq!(read[0], format!("{STEER} 1"));
        assert!(codrive.control(Some(RUN)).unwrap().steer.is_empty());
    }

    #[test]
    fn a_blank_steer_text_is_refused() {
        let mut codrive = driven();

        for blank in BLANK_STEERS {
            assert_eq!(codrive.steer(blank), Err(EMPTY_STEER));
        }
        assert!(codrive.control(Some(RUN)).unwrap().steer.is_empty());
    }

    #[test_case(Some(HANDOFF), true, Some(HANDOFF) ; "waiting_keeps_the_run")]
    #[test_case(None, true, Some(PAUSED_BY_USER) ; "a_pause_keeps_the_run")]
    #[test_case(None, false, None ; "ending_clears_it")]
    fn an_ended_call_leaves_the_tab_waiting_or_undriven(
        waiting: Option<&str>,
        paused: bool,
        expected: Option<&str>,
    ) {
        let mut codrive = driven();
        if paused {
            codrive.pause().unwrap();
        }

        codrive.end(RUN, waiting).unwrap();

        assert_eq!(codrive.driven_by(RUN).is_ok(), expected.is_some());
        assert_eq!(
            codrive.view().and_then(|view| view.waiting),
            expected.map(str::to_owned)
        );
        assert_eq!(codrive.view().is_some_and(|view| view.paused), paused);
        assert_eq!(
            codrive.waiting(PROFILE, TAB).map(|waiting| waiting.reason),
            waiting.map(str::to_owned)
        );
    }

    #[test]
    fn one_input_takes_the_step_let_through_and_gives_it_back_unsent() {
        let mut codrive = driven();
        codrive.pause().unwrap();
        codrive.step().unwrap();

        let first = codrive.reserve();
        let second = codrive.reserve();
        codrive.unreserve();
        let again = codrive.reserve();

        assert_eq!(
            (first, second, again),
            (Ok(true), Err(RUN_PAUSED), Ok(true))
        );
    }

    #[test]
    fn a_pause_holds_back_an_input_admitted_before_it() {
        let mut codrive = driven();
        let stepping = codrive.reserve().unwrap();

        codrive.pause().unwrap();

        assert!(!stepping);
        assert_eq!(codrive.still_admits(stepping), Err(RUN_PAUSED));
    }

    #[test]
    fn a_released_run_drives_the_tab_no_more() {
        let mut codrive = driven();
        codrive.pause().unwrap();

        codrive.release().unwrap();

        assert_eq!(codrive.view(), None);
        assert_eq!(codrive.release(), Err(NOT_DRIVEN));
    }

    #[test]
    fn resuming_clears_waiting() {
        let mut codrive = driven();
        codrive.end(RUN, Some(HANDOFF)).unwrap();

        codrive.resume().unwrap();

        assert_eq!(codrive.view().unwrap().waiting, None);
        assert!(codrive.waiting(PROFILE, TAB).is_none());
    }

    #[test]
    fn another_run_starts_afresh_and_the_same_one_keeps_its_pause() {
        let mut codrive = driven();
        codrive.pause().unwrap();
        codrive.end(RUN, Some(HANDOFF)).unwrap();

        codrive.start(RUN.to_owned(), GOAL, None).unwrap();
        let resumed = codrive.view().unwrap();
        codrive.end(RUN, Some(HANDOFF)).unwrap();
        codrive.start(OTHER_RUN.to_owned(), GOAL, None).unwrap();

        assert!(resumed.paused);
        assert_eq!(resumed.waiting, None);
        assert!(!codrive.view().unwrap().paused);
    }

    #[test]
    fn only_the_run_that_drives_a_tab_moves_it() {
        let mut codrive = driven();

        assert_eq!(
            codrive.start(OTHER_RUN.to_owned(), GOAL, None),
            Err(ANOTHER_RUN)
        );
        assert_eq!(codrive.driven_by(OTHER_RUN), Err(ANOTHER_RUN));
        assert_eq!(codrive.end(OTHER_RUN, None), Err(ANOTHER_RUN));
        assert_eq!(codrive.view().unwrap().run, RUN);
        assert_eq!(CoDrive::default().driven_by(RUN), Err(NOT_DRIVEN));
    }

    #[test]
    fn a_step_shows_a_bounded_list() {
        let step = RunStep {
            op: None,
            target: None,
            top: (0..=MAX_LIKELY)
                .map(|index| Likely {
                    label: "x".repeat(MAX_LIKELY_CHARS + index),
                    probability: LIKELY_PROBABILITY,
                })
                .collect(),
            status: StepStatus::Acting,
        };

        let step = bounded(step);

        assert_eq!(step.top.len(), MAX_LIKELY);
        assert!(
            step.top
                .iter()
                .all(|likely| likely.label.chars().count() == MAX_LIKELY_CHARS)
        );
    }
}
