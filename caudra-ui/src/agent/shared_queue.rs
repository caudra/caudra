//! The UI's side of the session queue: the composer's drafts and the
//! queue panel's rows.

use std::borrow::Cow;
use std::ops::Range;
#[cfg(test)]
use std::sync::Arc;

use caudra_agent::session::control::QueueDraft;
pub(crate) use caudra_agent::session::control::{PendingPrompt, QueueItem, QueuedMessage};
use caudra_agent::session::queue::COMPACT_LABEL;
#[cfg(test)]
pub(crate) use caudra_agent::session::queue::QueueReceiver;
pub(crate) use caudra_agent::session::queue::QueueSender;
#[cfg(test)]
use caudra_agent::session::queue::queue_held_by;
#[cfg(test)]
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::{PromptAdmission, QueueItemId};

use crate::components::input::{InputState, Submission};
use crate::components::queue_panel::QueueEntry;
use crate::input_document::InputDraft;
use crate::theme;

impl From<QueueDraft> for InputState {
    fn from(draft: QueueDraft) -> Self {
        Self::new(
            InputDraft {
                text: draft.text,
                paste_ranges: draft.paste_ranges,
            },
            draft.images,
        )
    }
}

impl Submission {
    pub(crate) fn trimmed_paste_ranges(&self) -> Vec<Range<usize>> {
        let trim_start = self.draft.text.len() - self.draft.text.trim_start().len();
        let trim_end = trim_start + self.text.len();
        self.draft
            .paste_ranges
            .iter()
            .filter_map(|range| {
                let start = range.start.max(trim_start);
                let end = range.end.min(trim_end);
                (start < end).then(|| start - trim_start..end - trim_start)
            })
            .collect()
    }
}

impl From<Submission> for QueuedMessage {
    fn from(sub: Submission) -> Self {
        let paste_ranges = sub.trimmed_paste_ranges();
        Self {
            text: sub.text,
            images: sub.images,
            mentions: sub.mentions,
            commits: sub.commits,
            paste_ranges,
        }
    }
}

#[cfg(test)]
pub(crate) fn queue() -> (SessionQueue, QueueReceiver) {
    let (sender, receiver) = queue_held_by(crate::sandbox::transfer::active);
    let queue = SessionQueue::new(sender, Arc::default(), Arc::new(|| None));
    (queue, receiver)
}

/// A queue no runtime claims from that still takes items: it holds its own receiver.
#[cfg(test)]
pub(crate) fn unclaimed_queue() -> SessionQueue {
    let (sender, receiver) = queue_held_by(crate::sandbox::transfer::active);
    let open = Arc::new(receiver);
    SessionQueue::new(
        sender,
        Arc::default(),
        Arc::new(move || {
            let _ = &open;
            None
        }),
    )
}

pub(crate) trait QueuePanel {
    fn panel_entries(&self) -> Vec<QueueEntry<'static>>;
}

impl QueuePanel for QueueSender {
    fn panel_entries(&self) -> Vec<QueueEntry<'static>> {
        let mut entries = self
            .entries(|id, item, _| visible_in_panel(item).then(|| queue_entry(item, id)))
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        crate::components::queue_panel::set_movement_flags(&mut entries);
        entries.sort_by_key(|entry| match entry.admission {
            Some(PromptAdmission::Interrupt) => 0,
            Some(PromptAdmission::Steer) => 1,
            Some(PromptAdmission::Queue) | None => 2,
        });
        entries
    }
}

fn queue_entry(item: &QueueItem, id: QueueItemId) -> QueueEntry<'static> {
    match item {
        QueueItem::Message {
            text, admission, ..
        } => QueueEntry {
            id,
            text: Cow::Owned(text.clone()),
            color: theme::current().foreground,
            editable: true,
            movable: false,
            can_move_up: false,
            can_move_down: false,
            admission: Some(*admission),
            held: false,
        },
        QueueItem::Compact { .. } => QueueEntry {
            id,
            text: Cow::Borrowed(COMPACT_LABEL),
            color: theme::current()
                .queue
                .fg
                .unwrap_or(theme::current().foreground),
            editable: false,
            movable: false,
            can_move_up: false,
            can_move_down: false,
            admission: None,
            held: false,
        },
    }
}

/// Immediate-dispatch messages already sit in the chat, so hiding them
/// here stops the panel from reserving a row the agent is about to free,
/// which used to make the bubble hop up by one frame.
fn visible_in_panel(item: &QueueItem) -> bool {
    match item {
        QueueItem::Message { displayed, .. } => !displayed,
        QueueItem::Compact { .. } => true,
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use super::*;
    use caudra_agent::session::control::QueueControl;
    use caudra_agent::{AgentInput, AgentMode};
    use caudra_workspace::PlanRef;
    use test_case::test_case;

    const PADDED_DRAFT: &str = "  ab cd  ";
    const PLAN_PATH: &str = ".caudra/plans/test.md";
    const OTHER_PLAN_PATH: &str = ".caudra/plans/other.md";
    const REMOTE_PLAN: &str = "plan-1";

    fn remote_plan(reference: &str) -> AgentMode {
        AgentMode::RemotePlan(PlanRef::new(reference).unwrap())
    }

    fn msg(displayed: bool) -> QueueItem {
        msg_with_mode(displayed, AgentMode::Build)
    }

    fn input(mode: AgentMode) -> AgentInput {
        AgentInput {
            paste_ranges: Vec::new(),
            message: String::new(),
            mode,
            plan: None,
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: Default::default(),
            fast: false,
            prompt: None,
            resume: false,
            message_id: None,
        }
    }

    fn msg_with_mode(displayed: bool, mode: AgentMode) -> QueueItem {
        QueueItem::Message {
            text: "t".into(),
            image_count: 0,
            input: Box::new(input(mode)),
            run_id: 0,
            admission: PromptAdmission::Queue,
            displayed,
            prepared: false,
            controller: None,
        }
    }

    fn steer(mode: AgentMode) -> QueueItem {
        let mut item = msg_with_mode(false, mode);
        if let QueueItem::Message { admission, .. } = &mut item {
            *admission = PromptAdmission::Steer;
        }
        item
    }

    #[test_case(AgentMode::Plan(PLAN_PATH.into()); "local_plan")]
    #[test_case(remote_plan(REMOTE_PLAN); "remote_target")]
    fn restored_execution_mode_keeps_same_mode_guidance_ready(mode: AgentMode) {
        let (shared, receiver) = queue();
        let sender = shared.sender().clone();
        sender.set_execution_mode(mode.clone());
        receiver.hold_next_turn();
        let incompatible = sender.push(steer(AgentMode::Build));
        let compatible = sender.push(steer(mode.clone()));

        assert!(sender.has_priority_input());
        let claimed = receiver.claim_idle(0);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].0, compatible);
        assert_eq!(claimed[0].1.mode(), Some(&mode));
        receiver.clear_active_run();
        assert!(!sender.has_priority_input());
        assert!(receiver.claim_idle(0).is_empty());
        assert_eq!(sender.panel_entries()[0].id, incompatible);
    }

    #[test_case(3..5, Some(1..3) ; "shifts_by_leading_whitespace")]
    #[test_case(0..4, Some(0..2) ; "clips_leading_whitespace")]
    #[test_case(5..9, Some(3..5) ; "clips_trailing_whitespace")]
    #[test_case(0..2, None       ; "drops_range_in_leading_whitespace")]
    #[test_case(7..9, None       ; "drops_range_in_trailing_whitespace")]
    fn submission_paste_ranges_follow_the_trimmed_text(
        range: Range<usize>,
        expected: Option<Range<usize>>,
    ) {
        let message = QueuedMessage::from(Submission {
            text: PADDED_DRAFT.trim().into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            draft: InputDraft {
                text: PADDED_DRAFT.into(),
                paste_ranges: vec![range],
            },
        });
        assert_eq!(
            message.paste_ranges,
            expected.into_iter().collect::<Vec<_>>()
        );
    }

    #[test_case(msg(false),                       true  ; "deferred_message_visible")]
    #[test_case(msg(true),                        false ; "displayed_message_hidden")]
    #[test_case(QueueItem::compact(0), true  ; "compact_visible")]
    fn panel_visibility(item: QueueItem, visible: bool) {
        let (shared, _rx) = queue();
        let tx = shared.sender().clone();
        tx.push(item);
        assert_eq!(tx.panel_entries().len(), usize::from(visible));
    }

    #[test_case(AgentMode::Build; "build")]
    #[test_case(AgentMode::ReadOnly; "read_only")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()); "local_plan")]
    #[test_case(remote_plan(REMOTE_PLAN); "remote_target")]
    fn active_run_only_claims_same_mode_steers(mode: AgentMode) {
        let (shared, rx) = queue();
        let tx = shared.sender().clone();
        tx.push(msg_with_mode(false, mode.clone()));
        assert_eq!(rx.claim_idle(0).len(), 1);
        let incompatible = tx.push(steer(AgentMode::Plan(OTHER_PLAN_PATH.into())));
        let matching = tx.push(steer(mode.clone()));

        let claimed = rx.claim_steers();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].0, matching);
        assert_eq!(claimed[0].1.mode(), Some(&mode));
        assert_eq!(tx.len(), 1);
        assert_eq!(tx.panel_entries()[0].id, incompatible);
    }
}
