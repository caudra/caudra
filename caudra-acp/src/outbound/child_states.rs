use std::collections::HashMap;
use std::sync::Arc;

use super::Line;
use crate::child_work::ChildView;

/// How many subagents a session keeps the frames of, and how many bytes of
/// them, for connections that attach before storage holds their run.
pub(crate) const KEPT_CHILDREN: usize = 256;
pub(super) const KEPT_CHILD_BYTES: usize = 8 * 1024 * 1024;

/// Which of a subagent's frames a line is.
#[derive(Clone, Copy)]
pub(crate) enum ChildFrame {
    Announced,
    Progressed,
    Ended,
}

/// One frame of a subagent as each view of child work shows it, and
/// nothing for a view it shows nothing to.
#[derive(Clone, Default)]
pub(super) struct ChildLines {
    pub(super) sessions: Option<Line>,
    pub(super) standard: Option<Line>,
    pub(super) projected: Option<Line>,
}

impl ChildLines {
    pub(super) fn of(&self, view: ChildView) -> Option<&Line> {
        match view {
            ChildView::Sessions => self.sessions.as_ref(),
            ChildView::Standard => self.standard.as_ref(),
            ChildView::Projected => self.projected.as_ref(),
        }
    }

    fn bytes(&self) -> usize {
        [&self.sessions, &self.standard, &self.projected]
            .into_iter()
            .flatten()
            .map(|line| line.len())
            .sum()
    }
}

struct ChildState {
    subagent: String,
    /// The session run that announced it.
    run: Option<u64>,
    announced: ChildLines,
    progressed: Option<ChildLines>,
    ended: Option<ChildLines>,
}

impl ChildState {
    fn new(subagent: &str, run: Option<u64>, announced: ChildLines) -> Self {
        Self {
            subagent: subagent.to_owned(),
            run,
            announced,
            progressed: None,
            ended: None,
        }
    }

    fn bytes(&self) -> usize {
        [
            Some(&self.announced),
            self.progressed.as_ref(),
            self.ended.as_ref(),
        ]
        .into_iter()
        .flatten()
        .map(ChildLines::bytes)
        .sum()
    }

    fn standing(&self, view: ChildView) -> impl Iterator<Item = &Line> {
        [Some(&self.announced), self.progressed.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(move |lines| lines.of(view))
    }
}

/// The frames that show a session's subagents as they stand, for a
/// connection that attaches after they were sent: each one still running,
/// and each that ended while storage did not hold the run that announced
/// it. Storage holds none of them. Past [`KEPT_CHILDREN`] or
/// [`KEPT_CHILD_BYTES`], the oldest that ended make room. A subagent
/// announced while those still running fill it is not kept, and a
/// subagent's progress that would pass them is not kept in place of the
/// progress before it. The announcements of those not kept sit outside
/// [`KEPT_CHILD_BYTES`]: one for each subagent running, each within
/// [`MAX_FRAME_BYTES`](crate::child_work::MAX_FRAME_BYTES), and each the
/// very lines its connections were sent.
#[derive(Default)]
pub(super) struct ChildStates {
    states: Vec<ChildState>,
    /// The subagents still running that are not kept, each by its
    /// announcement, so a connection attaching is shown nothing of one
    /// until it asks that connection something.
    pub(super) unkept: HashMap<String, ChildLines>,
}

impl ChildStates {
    /// Keeps `lines`, the `frame` of `subagent` sent while `run` was the
    /// latest session run. Announcing a subagent again starts it afresh.
    /// What would still pass the caps once the subagents that ended made
    /// room is refused before any makes room: an announcement leaves its
    /// subagent not kept, a progress leaves the one before it kept.
    pub(super) fn keep(
        &mut self,
        subagent: &str,
        frame: ChildFrame,
        run: Option<u64>,
        lines: &ChildLines,
    ) {
        let lines = lines.clone();
        let kept = self
            .states
            .iter()
            .position(|state| state.subagent == subagent);
        let (changed, earlier_progress) = match (frame, kept) {
            (ChildFrame::Announced, Some(kept)) => {
                self.states[kept] = ChildState::new(subagent, run, lines);
                (kept, None)
            }
            (ChildFrame::Announced, None) => {
                self.unkept.remove(subagent);
                self.states.push(ChildState::new(subagent, run, lines));
                (self.states.len() - 1, None)
            }
            (ChildFrame::Progressed, Some(kept)) => {
                (kept, self.states[kept].progressed.replace(lines))
            }
            (ChildFrame::Ended, Some(kept)) => {
                self.states[kept].ended = Some(lines);
                (kept, None)
            }
            (ChildFrame::Progressed, None) => return,
            (ChildFrame::Ended, None) => {
                self.unkept.remove(subagent);
                return;
            }
        };
        let running_fit = within_caps(self.states.iter().filter(|state| state.ended.is_none()));
        match frame {
            ChildFrame::Announced if !running_fit => {
                let refused = self.states.remove(changed);
                self.unkept.insert(refused.subagent, refused.announced);
            }
            ChildFrame::Progressed if !running_fit => {
                self.states[changed].progressed = earlier_progress;
            }
            _ => {
                while !within_caps(self.states.iter())
                    && let Some(oldest) = self.states.iter().position(|state| state.ended.is_some())
                {
                    self.states.remove(oldest);
                }
            }
        }
    }

    /// Drops the subagents that ended once storage held, by `saved`, the
    /// run that announced them.
    pub(super) fn release(&mut self, saved: Option<u64>) {
        self.states
            .retain(|state| state.ended.is_none() || saved < state.run);
    }

    /// Each subagent's announcement and latest progress as `view` shows
    /// them, the oldest subagent first, which a client reads ahead of
    /// anything it did.
    pub(super) fn standing(&self, view: ChildView) -> impl Iterator<Item = Line> + '_ {
        self.states
            .iter()
            .flat_map(move |state| state.standing(view))
            .map(Arc::clone)
    }

    /// How each subagent that ended did as `view` shows it, the oldest
    /// first, which a client reads after everything it did.
    pub(super) fn ended(&self, view: ChildView) -> impl Iterator<Item = Line> + '_ {
        self.states
            .iter()
            .filter_map(move |state| state.ended.as_ref()?.of(view))
            .map(Arc::clone)
    }
}

fn within_caps<'a>(states: impl Iterator<Item = &'a ChildState>) -> bool {
    let (count, bytes) = states.fold((0, 0), |(count, bytes), state| {
        (count + 1, bytes + state.bytes())
    });
    count <= KEPT_CHILDREN && bytes <= KEPT_CHILD_BYTES
}
