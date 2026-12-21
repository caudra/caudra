use std::collections::VecDeque;
use std::sync::Arc;
use std::{iter, mem};

use agent_client_protocol_schema::v1::{
    AgentNotification, ContentBlock, SessionNotification, SessionUpdate,
};
use caudra_agent::headless::SavedRun;
use caudra_agent::tools::native::batch::child_parent;

use super::child_states::{ChildFrame, ChildLines, ChildStates};
use super::live_child::{LiveChildren, Superseded};
use super::{Line, frame, line_commission, session_notification};
use crate::child_work::ChildView;
use crate::transcript::TAIL_MAX_BYTES;

/// What a session keeps of the runs its storage does not hold yet.
pub(super) const RUN_BUFFER_BYTES: usize = 32 * 1024 * 1024;
/// The most running shells whose latest tail a session keeps for joiners.
pub(super) const MAX_KEPT_TAILS: usize = 64;
pub(super) const TAIL_MAX_FRAMES: usize = 2048;
const TEXT_BATCH_BYTES: usize = 8 * 1024;

struct TextBatch {
    run: u64,
    envelope: SessionNotification,
    text: String,
}

fn message_text(update: &mut SessionUpdate) -> Option<&mut String> {
    let (SessionUpdate::AgentMessageChunk(chunk) | SessionUpdate::AgentThoughtChunk(chunk)) =
        update
    else {
        return None;
    };
    chunk.message_id.as_ref()?;
    let ContentBlock::Text(content) = &mut chunk.content else {
        return None;
    };
    Some(&mut content.text)
}

pub(super) struct Buffered {
    pub(super) run: u64,
    pub(super) line: Line,
    superseded: Option<Superseded>,
}

/// The latest output a running shell told, which a joiner is sent in place
/// of every earlier one: a call's `shellOutput` of its run, or a background
/// shell's `taskOutput`, of no run, by its invocation.
pub(super) struct Tail {
    pub(super) key: String,
    pub(super) run: Option<u64>,
    /// The subagent whose background shell printed it, which only a
    /// connection reading child sessions is told of.
    pub(super) subagent: Option<String>,
    /// The commission the session worked on when it was told.
    pub(super) tag: Option<String>,
    pub(super) line: Line,
}

/// The updates of the runs storage does not hold yet, for a connection that
/// attaches meanwhile: its replay holds every run through the one `saved`
/// names, and the buffer the latest updates of every later one. It
/// also holds the session's subagents as they stand, and what each one
/// running sent since its latest message started, which storage never holds,
/// and the latest tail of each shell running, which neither does.
pub(super) struct RunBuffer {
    pub(super) saved: SavedRun,
    pub(super) readers: usize,
    pub(super) entries: VecDeque<Buffered>,
    text: Option<TextBatch>,
    bytes: usize,
    overflowed: Option<u64>,
    pub(super) acknowledged: Option<u64>,
    /// The last run storage held when the buffer was last released, whose
    /// updates and earlier ones are kept no more.
    stored: Option<u64>,
    pub(super) children: ChildStates,
    pub(super) live: LiveChildren,
    tails: VecDeque<Tail>,
}

impl RunBuffer {
    pub(super) fn new(saved: SavedRun) -> Self {
        Self {
            saved,
            readers: 0,
            entries: VecDeque::new(),
            text: None,
            bytes: 0,
            overflowed: None,
            acknowledged: None,
            stored: None,
            children: ChildStates::default(),
            live: LiveChildren::default(),
            tails: VecDeque::new(),
        }
    }

    pub(super) fn release(&mut self, saved: Option<u64>) {
        self.acknowledged = self.acknowledged.max(saved);
        if self.readers != 0 {
            return;
        }
        let saved = self.acknowledged;
        self.stored = saved;
        if self
            .text
            .as_ref()
            .is_some_and(|text| Some(text.run) <= saved)
        {
            self.text = None;
        }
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
        self.tails
            .retain(|tail| tail.run.is_none_or(|run| saved < Some(run)));
    }

    /// Drops what storage holds by now.
    pub(super) fn release_stored(&mut self) {
        self.release(self.saved.try_saved().flatten());
    }

    pub(super) fn window(
        &mut self,
        loaded_through: Option<u64>,
        tail: bool,
    ) -> (usize, Option<u64>) {
        self.flush_text();
        let mut missing = self.overflowed.filter(|run| Some(*run) > loaded_through);
        if !tail {
            return (0, missing);
        }
        let mut start = self.entries.len();
        let mut bytes = 0;
        let mut frames = 0;
        for (index, entry) in self.entries.iter().enumerate().rev() {
            if Some(entry.run) <= loaded_through {
                continue;
            }
            bytes += entry.line.len();
            frames += 1;
            if bytes > TAIL_MAX_BYTES || frames > TAIL_MAX_FRAMES {
                missing = missing.max(Some(entry.run));
            } else {
                start = index;
            }
        }
        (start, missing)
    }

    /// What a connection whose replay held every run through `loaded_through`
    /// was not sent: the subagents as they stand, then the later runs'
    /// updates, which include what the subagents did, then how those that
    /// ended did, the subagents as `view` shows them, then the latest tail of
    /// each shell running, a subagent's only where `view` reads child
    /// sessions. Scoped to a commission, only what is tagged with it.
    pub(super) fn missed(
        &self,
        loaded_through: Option<u64>,
        start: usize,
        view: ChildView,
        scope: Option<&str>,
    ) -> Vec<Line> {
        let later = |run: u64| loaded_through.is_none_or(|through| run > through);
        let updates = self
            .entries
            .range(start..)
            .filter(|kept| later(kept.run))
            .map(|kept| Arc::clone(&kept.line));
        let mut missed: Vec<Line> = self
            .children
            .standing(view)
            .chain(updates)
            .chain(self.children.ended(view))
            .collect();
        if let Some(commission) = scope {
            missed.retain(|line| line_commission(line).as_deref() == Some(commission));
        }
        let tails = self
            .tails
            .iter()
            .filter(|tail| {
                tail.run.is_none_or(later)
                    && scope.is_none_or(|commission| tail.tag.as_deref() == Some(commission))
                    && (tail.subagent.is_none() || view == ChildView::Sessions)
            })
            .map(|tail| Arc::clone(&tail.line));
        missed.extend(tails);
        missed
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

    /// Keeps `line` of `run`, in place of the earlier line of the run it
    /// `superseded`, which a call's content set again replaces whole.
    pub(super) fn keep(
        &mut self,
        run: u64,
        line: &Line,
        superseded: Option<Superseded>,
        notice: Option<&mut AgentNotification>,
    ) {
        if self.stored >= Some(run) {
            return;
        }
        if line.len() <= TEXT_BATCH_BYTES
            && let Some(AgentNotification::SessionNotification(envelope)) = notice
            && let Some(text) = message_text(&mut envelope.update)
        {
            let text = mem::take(text);
            if let Some(batch) = &mut self.text
                && batch.run == run
                && batch.envelope == *envelope
                && batch.text.len() + text.len() <= TEXT_BATCH_BYTES
            {
                batch.text.push_str(&text);
                return;
            }
            self.flush_text();
            self.text = Some(TextBatch {
                run,
                envelope: envelope.clone(),
                text,
            });
            return;
        }
        self.flush_text();
        self.push(run, Arc::clone(line), superseded);
    }

    fn flush_text(&mut self) {
        if let Some(TextBatch {
            run,
            mut envelope,
            text,
        }) = self.text.take()
            && let Some(content) = message_text(&mut envelope.update)
        {
            *content = text;
            if let Some(line) = frame(session_notification(
                &envelope.session_id,
                envelope.update,
                envelope.meta,
            )) {
                self.push(run, line, None);
            }
        }
    }

    fn push(&mut self, run: u64, line: Line, superseded: Option<Superseded>) {
        if let Some(superseded) = &superseded
            && let Some(earlier) = self.entries.iter().rposition(|kept| {
                kept.run == run
                    && kept
                        .superseded
                        .as_ref()
                        .is_some_and(|earlier| superseded.replaces(earlier))
            })
            && let Some(replaced) = self.entries.remove(earlier)
        {
            self.bytes -= replaced.line.len();
        }
        self.bytes += line.len();
        self.entries.push_back(Buffered {
            run,
            line,
            superseded,
        });
        while self.bytes > RUN_BUFFER_BYTES
            && let Some(old) = self.entries.pop_front()
        {
            self.bytes -= old.line.len();
            self.overflowed = self.overflowed.max(Some(old.run));
        }
    }

    /// Whether a tail told in `run` is kept: unless storage holds the run.
    pub(super) fn keeps_tail_of(&self, run: Option<u64>) -> bool {
        run.is_none_or(|run| self.stored < Some(run))
    }

    /// Keeps `tail` as the latest of its shell, of a run
    /// [`Self::keeps_tail_of`] names kept. Past [`MAX_KEPT_TAILS`] shells,
    /// the one told of longest ago goes.
    pub(super) fn keep_tail(&mut self, tail: Tail) {
        self.tails
            .retain(|kept| kept.key != tail.key || kept.run.is_some() != tail.run.is_some());
        if self.tails.len() == MAX_KEPT_TAILS {
            self.tails.pop_front();
        }
        self.tails.push_back(tail);
    }

    /// Drops the tails of the call `call` and of the calls nested in it.
    pub(super) fn call_done(&mut self, call: &str) {
        self.tails.retain(|tail| {
            tail.run.is_none()
                || !iter::successors(Some(tail.key.as_str()), |&key| child_parent(key))
                    .any(|key| key == call)
        });
    }

    /// Drops the tails of the runs before `next`, which ended.
    pub(super) fn runs_ended_before(&mut self, next: u64) {
        self.tails
            .retain(|tail| tail.run.is_none_or(|run| run >= next));
    }

    /// Keeps the background shells' tails only of the invocations `running`
    /// holds.
    pub(super) fn keep_task_tails(&mut self, running: impl Fn(&str) -> bool) {
        self.tails
            .retain(|tail| tail.run.is_some() || running(&tail.key));
    }
}
