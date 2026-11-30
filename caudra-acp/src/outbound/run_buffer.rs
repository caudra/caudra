use std::collections::VecDeque;
use std::sync::Arc;

use caudra_agent::headless::SavedRun;

use super::Line;
use super::child_states::{ChildFrame, ChildLines, ChildStates};
use super::live_child::LiveChildren;
use crate::child_work::ChildView;

/// What a session keeps of the runs its storage does not hold yet.
pub(super) const RUN_BUFFER_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct Buffered {
    pub(super) run: u64,
    pub(super) line: Line,
}

/// The updates of the runs storage does not hold yet, for a connection that
/// attaches meanwhile: its replay holds every run through the one `saved`
/// names, and the buffer every later one. A run that outgrows the buffer is
/// kept no more, so a connection attaching before storage holds it gets
/// storage plus the runs after it, and sees that run on its next load. It
/// also holds the session's subagents as they stand, and what each one
/// running sent since its latest message started, which storage never holds.
pub(super) struct RunBuffer {
    pub(super) saved: SavedRun,
    pub(super) readers: usize,
    pub(super) entries: VecDeque<Buffered>,
    bytes: usize,
    pub(super) overflowed: Option<u64>,
    /// The last run storage held when the buffer was last released, whose
    /// updates and earlier ones are kept no more.
    stored: Option<u64>,
    pub(super) children: ChildStates,
    pub(super) live: LiveChildren,
}

impl RunBuffer {
    pub(super) fn new(saved: SavedRun) -> Self {
        Self {
            saved,
            readers: 0,
            entries: VecDeque::new(),
            bytes: 0,
            overflowed: None,
            stored: None,
            children: ChildStates::default(),
            live: LiveChildren::default(),
        }
    }

    pub(super) fn release(&mut self, saved: Option<u64>) {
        if self.readers != 0 {
            return;
        }
        self.stored = saved;
        self.children.release(saved);
        while self
            .entries
            .front()
            .is_some_and(|kept| saved >= Some(kept.run))
        {
            if let Some(stored) = self.entries.pop_front() {
                self.bytes -= stored.line.len();
            }
        }
    }

    /// Drops what storage holds by now.
    pub(super) fn release_stored(&mut self) {
        if let Some(saved) = self.saved.try_saved() {
            self.release(saved);
        }
    }

    /// What a connection whose replay held every run through `loaded_through`
    /// was not sent: the subagents as they stand, then the later runs'
    /// updates, which include what the subagents did, then how those that
    /// ended did, the subagents as `view` shows them.
    pub(super) fn missed(&self, loaded_through: Option<u64>, view: ChildView) -> Vec<Line> {
        let updates = self
            .entries
            .iter()
            .filter(|kept| loaded_through.is_none_or(|through| kept.run > through))
            .map(|kept| Arc::clone(&kept.line));
        self.children
            .standing(view)
            .chain(updates)
            .chain(self.children.ended(view))
            .collect()
    }

    /// Keeps `lines`, the `frame` of `subagent` sent while `run` was the
    /// latest session run. A subagent ending once storage holds the run that
    /// announced it is kept no more.
    pub(super) fn keep_child(
        &mut self,
        subagent: &str,
        frame: ChildFrame,
        run: Option<u64>,
        lines: &ChildLines,
    ) {
        self.children.keep(subagent, frame, run, lines);
        if matches!(frame, ChildFrame::Ended) {
            self.release_stored();
        }
    }

    pub(super) fn keep(&mut self, run: u64, line: &Line) {
        if self.overflowed.max(self.stored) >= Some(run) {
            return;
        }
        if self.bytes + line.len() > RUN_BUFFER_BYTES {
            self.entries.clear();
            self.bytes = 0;
            self.overflowed = Some(run);
            return;
        }
        self.bytes += line.len();
        self.entries.push_back(Buffered {
            run,
            line: Arc::clone(line),
        });
    }
}
