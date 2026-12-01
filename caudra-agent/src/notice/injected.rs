//! Which messages the harness wrote into the conversation draw a row, live and restored, and
//! which row a repeated stall prompt replaces.

use std::mem;

use caudra_providers::{
    AutomationEventOrigin, HistoryItem, HistoryItemKind, PeerMessageOrigin, SteeringKind,
    SteeringOrigin, TaskEventOrigin, UserOrigin,
};

use super::autopilot::{autopilot_row, live_autopilot_text};
use super::{NoticeKind, NoticeTone, SessionNotice};
use crate::restart::{is_resume_nudge, is_task_nudge};
use crate::{AgentEvent, COMPACTION_ANCHOR, EMPTY_RESPONSE_RULE};

const INJECTED_FALLBACK_TITLE: &str = "injected message";
const PEER_TITLE: &str = "From";
const AUTOMATION_TITLE: &str = "Automation";
const STALL_SLOT: &str = "stall";
const TAG_OPEN: char = '<';
const HEADING_MARK: char = '#';

/// Who wrote an injected message, with what the row needs to show it.
#[derive(Debug, Clone, PartialEq)]
pub enum InjectedOrigin {
    Peer(PeerMessageOrigin),
    Automation(AutomationEventOrigin),
    Autopilot,
    Task(TaskEventOrigin),
    /// A reminder, nudge or check-in the harness wrote itself.
    Reminder,
}

/// The row an injected message draws.
#[derive(Debug, Clone, PartialEq)]
pub struct InjectedRow {
    pub origin: InjectedOrigin,
    /// The message as its row shows it.
    pub text: String,
    /// A later row with the same slot replaces this one: one stall is one row, however many
    /// attempts it takes.
    pub slot: Option<String>,
}

impl InjectedRow {
    /// The row as a notice, titled by who sent it.
    pub fn notice(&self) -> SessionNotice {
        let (tone, text) = match &self.origin {
            InjectedOrigin::Autopilot => {
                return SessionNotice {
                    slot: self.slot.clone(),
                    ..autopilot_row(self.text.clone())
                };
            }
            InjectedOrigin::Peer(origin) => (
                NoticeTone::Info,
                format!("{PEER_TITLE} {}\n{}", origin.sender_name, self.text),
            ),
            InjectedOrigin::Automation(origin) => (
                NoticeTone::Info,
                format!("{AUTOMATION_TITLE} {}\n{}", origin.automation, self.text),
            ),
            InjectedOrigin::Task(_) | InjectedOrigin::Reminder => (
                NoticeTone::Info,
                format!("{}\n{}", injected_title(&self.text), self.text),
            ),
        };
        SessionNotice {
            observation: true,
            slot: self.slot.clone(),
            ..SessionNotice::new(NoticeKind::Injected, tone, text)
        }
    }
}

/// The heading an injected block folds to. Each one opens with a `# Heading` inside a tag, and
/// that heading is the same string the agent keys its announcements on, so the first line that
/// is neither blank nor a tag titles the row without needing a table of kinds.
pub fn injected_title(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(TAG_OPEN))
        .map(|line| line.trim_start_matches(HEADING_MARK).trim())
        .filter(|line| !line.is_empty())
        .unwrap_or(INJECTED_FALLBACK_TITLE)
}

/// Whose conversation a history holds, which decides whether a prompt can be the harness's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Conversation {
    /// A main session's, every prompt of which someone wrote.
    #[default]
    Main,
    /// A task's, whose prompt can be the reminder a restart wrote.
    Task,
}

/// Whether `item` is a message the harness wrote rather than the user, which
/// [`InjectedRows::restore`] decides the row of, if it draws one.
pub fn is_injected_item(item: &HistoryItem, conversation: Conversation) -> bool {
    match &item.kind {
        HistoryItemKind::User {
            peer_event: Some(_),
            ..
        }
        | HistoryItemKind::User {
            automation_event: Some(_),
            ..
        }
        | HistoryItemKind::User {
            autopilot_event: Some(_),
            ..
        } => true,
        HistoryItemKind::User { origin, text, .. } => harness_written(origin, text, conversation),
        _ => false,
    }
}

/// Whether a user item without a sender is the harness's own. A task a restart resumed before
/// its reminder was kept as an observation holds that reminder, whole, as its prompt, which
/// counts as the harness's in a task's conversation only.
fn harness_written(origin: &UserOrigin, text: &str, conversation: Conversation) -> bool {
    match origin {
        UserOrigin::Observation | UserOrigin::Synthetic => true,
        UserOrigin::Turn => conversation == Conversation::Task && is_task_nudge(text),
        UserOrigin::Mention => false,
    }
}

fn is_stall_prompt(steering: Option<&SteeringOrigin>) -> bool {
    steering.is_some_and(|origin| {
        origin.kind == SteeringKind::Recovery && origin.rule == EMPTY_RESPONSE_RULE
    })
}

/// Follows a conversation's injected messages, live or restored, to decide which draw a row and
/// which row a repeated stall prompt replaces. A reminder shows only with `show_reminders`, a
/// resume nudge always.
#[derive(Debug, Default)]
pub struct InjectedRows {
    /// Stall slots handed out so far.
    stalls: u32,
    /// A nudge announced that the next reminder is a stall's prompt.
    stall_pending: bool,
    /// The current stall slot may take the next stall prompt.
    stall_open: bool,
    conversation: Conversation,
}

impl InjectedRows {
    pub fn of(conversation: Conversation) -> Self {
        Self {
            conversation,
            ..Self::default()
        }
    }

    fn stall_slot(&mut self) -> String {
        if !self.stall_open {
            self.stalls += 1;
            self.stall_open = true;
        }
        format!("{STALL_SLOT}:{}", self.stalls)
    }

    /// The row a live event draws. A nudge draws none: the continuation itself arrives as
    /// `Injected` and carries the prompt the model was actually sent. Its first attempt starts a
    /// new stall, whose later attempts replace the row the first one drew.
    pub fn observe(&mut self, event: &AgentEvent, show_reminders: bool) -> Option<InjectedRow> {
        let AgentEvent::Injected {
            text,
            task_event,
            peer_event,
            automation_event,
            autopilot_event,
            ..
        } = event
        else {
            if let AgentEvent::Nudge { attempt, .. } = event {
                if *attempt == 1 {
                    self.stall_open = false;
                }
                self.stall_pending = true;
            }
            return None;
        };
        let origin = match (peer_event, automation_event, autopilot_event, task_event) {
            (Some(origin), ..) => InjectedOrigin::Peer(origin.clone()),
            (None, Some(origin), ..) => InjectedOrigin::Automation(origin.clone()),
            (None, None, Some(origin), _) => {
                return Some(InjectedRow {
                    origin: InjectedOrigin::Autopilot,
                    text: live_autopilot_text(text.clone(), origin.kind),
                    slot: None,
                });
            }
            (None, None, None, Some(origin)) => InjectedOrigin::Task(origin.clone()),
            (None, None, None, None) => {
                let stall = mem::take(&mut self.stall_pending);
                if !(show_reminders || is_resume_nudge(text)) {
                    return None;
                }
                return Some(InjectedRow {
                    origin: InjectedOrigin::Reminder,
                    text: text.clone(),
                    slot: stall.then(|| self.stall_slot()),
                });
            }
        };
        Some(InjectedRow {
            origin,
            text: text.clone(),
            slot: None,
        })
    }

    /// The row a restored history item draws, `None` for one that draws none or that
    /// [`is_injected_item`] does not count. A stall left one prompt per attempt behind:
    /// consecutive ones share a slot, so restoring them keeps one row, as a live run did. A
    /// person's message between them ends the stall.
    pub fn restore(&mut self, item: &HistoryItem, show_reminders: bool) -> Option<InjectedRow> {
        let HistoryItemKind::User {
            text,
            display_text,
            origin,
            steering,
            task_event,
            peer_event,
            automation_event,
            autopilot_event,
            ..
        } = &item.kind
        else {
            return None;
        };
        let shown = || display_text.clone().unwrap_or_else(|| text.clone());
        let (origin, text) = match (peer_event, automation_event, autopilot_event) {
            (Some(origin), ..) => (InjectedOrigin::Peer((**origin).clone()), shown()),
            (None, Some(origin), _) => (InjectedOrigin::Automation(origin.clone()), shown()),
            (None, None, Some(_)) => (InjectedOrigin::Autopilot, shown()),
            (None, None, None) if harness_written(origin, text, self.conversation) => {
                if !(task_event.is_some()
                    || is_resume_nudge(text)
                    || (show_reminders && text != COMPACTION_ANCHOR))
                {
                    return None;
                }
                let stall = is_stall_prompt(steering.as_ref());
                let slot = if stall {
                    Some(self.stall_slot())
                } else {
                    self.stall_open = false;
                    None
                };
                let origin = task_event
                    .clone()
                    .map_or(InjectedOrigin::Reminder, InjectedOrigin::Task);
                return Some(InjectedRow {
                    origin,
                    text: text.clone(),
                    slot,
                });
            }
            (None, None, None) => {
                self.stall_open = false;
                return None;
            }
        };
        Some(InjectedRow {
            origin,
            text,
            slot: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::{AutopilotMessageKind, AutopilotOrigin, Message};
    use test_case::test_case;

    use super::*;
    use crate::History;
    use crate::restart::{self, NUDGE_OPEN, StopCause};

    const REMINDER: &str = "<system-reminder>\n# Environment\n2026-09-10\n</system-reminder>";
    const REMINDER_TITLE: &str = "Environment";
    const STALL_PROMPT: &str = "Your last response was empty. Continue.";
    const AUTOMATION: &str = "nightly";
    const IMPLEMENT_HEADER: &str = "Implement the plan";
    const PLAN: &str = "1. write it";
    const PASTED_QUESTION: &str = "why did the build stop?";

    /// The reminder a task a shutdown cut off restarts with.
    fn task_reminder() -> String {
        restart::nudge(StopCause::Shutdown, true, &[], None).unwrap()
    }

    fn injected(text: &str) -> AgentEvent {
        AgentEvent::Injected {
            text: text.into(),
            message_id: None,
            task_event: None,
            peer_event: None,
            automation_event: None,
            autopilot_event: None,
        }
    }

    fn nudge(attempt: u32) -> AgentEvent {
        AgentEvent::Nudge { attempt, limit: 3 }
    }

    fn slots(rows: &mut InjectedRows, events: &[AgentEvent]) -> Vec<Option<String>> {
        events
            .iter()
            .filter_map(|event| rows.observe(event, true))
            .map(|row| row.slot)
            .collect()
    }

    #[test]
    fn a_stall_keeps_one_slot_until_the_next_stall_starts() {
        let mut rows = InjectedRows::default();
        let events = [
            nudge(1),
            injected(STALL_PROMPT),
            nudge(2),
            injected(STALL_PROMPT),
            injected(REMINDER),
            nudge(1),
            injected(STALL_PROMPT),
        ];

        let slots = slots(&mut rows, &events);

        assert_eq!(
            slots,
            [
                Some(format!("{STALL_SLOT}:1")),
                Some(format!("{STALL_SLOT}:1")),
                None,
                Some(format!("{STALL_SLOT}:2")),
            ]
        );
    }

    #[test_case(true, REMINDER, true ; "a_reminder_with_reminders_shown")]
    #[test_case(false, REMINDER, false ; "a_reminder_with_reminders_hidden")]
    fn a_reminder_shows_only_when_reminders_do(show_reminders: bool, text: &str, shown: bool) {
        let row = InjectedRows::default().observe(&injected(text), show_reminders);

        assert_eq!(row.is_some(), shown);
    }

    #[test]
    fn a_resume_nudge_shows_with_reminders_hidden() {
        assert!(
            InjectedRows::default()
                .observe(&injected(&task_reminder()), false)
                .is_some()
        );
    }

    #[test]
    fn a_hidden_stall_prompt_closes_the_pending_stall() {
        let mut rows = InjectedRows::default();
        rows.observe(&nudge(1), false);
        rows.observe(&injected(STALL_PROMPT), false);

        let row = rows.observe(&injected(REMINDER), true);

        assert_eq!(row.and_then(|row| row.slot), None);
    }

    #[test]
    fn a_live_implement_row_draws_its_header_alone() {
        let event = AgentEvent::Injected {
            text: format!("{IMPLEMENT_HEADER}\n\n{PLAN}"),
            message_id: None,
            task_event: None,
            peer_event: None,
            automation_event: None,
            autopilot_event: Some(AutopilotOrigin {
                seq: 1,
                kind: AutopilotMessageKind::Implement,
            }),
        };

        let row = InjectedRows::default().observe(&event, false);

        assert_eq!(
            row.map(|row| (row.origin, row.text)),
            Some((InjectedOrigin::Autopilot, IMPLEMENT_HEADER.to_owned()))
        );
    }

    #[test]
    fn a_notice_is_titled_by_who_sent_it() {
        let reminder = InjectedRow {
            origin: InjectedOrigin::Reminder,
            text: REMINDER.into(),
            slot: None,
        };
        let automation = InjectedRow {
            origin: InjectedOrigin::Automation(AutomationEventOrigin {
                automation: AUTOMATION.into(),
                fire_id: String::new(),
                seq: 0,
            }),
            text: PLAN.into(),
            slot: None,
        };

        assert_eq!(reminder.notice().text.lines().next(), Some(REMINDER_TITLE));
        assert_eq!(
            automation.notice().text,
            format!("{AUTOMATION_TITLE} {AUTOMATION}\n{PLAN}")
        );
    }

    fn stall_item() -> Message {
        Message::steering(
            STALL_PROMPT.into(),
            EMPTY_RESPONSE_RULE,
            SteeringKind::Recovery,
        )
    }

    #[test_case(Message::synthetic(REMINDER.into()) ; "a_reminder")]
    #[test_case(Message::user(PLAN.into()) ; "a_persons_prompt")]
    fn restored_stall_prompts_share_a_slot_until_another_message_comes_between(between: Message) {
        let items =
            History::new(vec![stall_item(), stall_item(), between, stall_item()]).into_items();
        let mut rows = InjectedRows::default();

        let slots: Vec<_> = items
            .iter()
            .filter_map(|item| rows.restore(item, true)?.slot)
            .collect();

        assert_eq!(
            slots,
            [
                format!("{STALL_SLOT}:1"),
                format!("{STALL_SLOT}:1"),
                format!("{STALL_SLOT}:2"),
            ]
        );
    }

    #[test_case(true, true ; "shown")]
    #[test_case(false, false ; "hidden")]
    fn a_restored_reminder_shows_only_when_reminders_do(show_reminders: bool, shown: bool) {
        let items = History::new(vec![Message::synthetic(REMINDER.into())]).into_items();

        let row = InjectedRows::default().restore(&items[0], show_reminders);

        assert_eq!(row.is_some(), shown);
    }

    /// A restarted task keeps its resume reminder as an observation. One restarted before that
    /// kept the whole reminder as its prompt, which still draws the reminder's row, with
    /// reminders hidden, in a task's conversation only: a main session's prompts are a
    /// person's, as a conversation is unless told otherwise. A prompt quoting only the
    /// reminder's heading is a person's.
    #[test_case(Message::observation(task_reminder()), Conversation::Task => (true, true) ; "an_observation")]
    #[test_case(Message::user(task_reminder()), Conversation::Task => (true, true) ; "a_prompt_kept_before_it_was_an_observation")]
    #[test_case(Message::user(task_reminder()), Conversation::default() => (false, false) ; "the_same_prompt_in_a_main_session")]
    #[test_case(Message::user(format!("{NUDGE_OPEN}\n{PASTED_QUESTION}")), Conversation::Task => (false, false) ; "a_prompt_quoting_its_heading")]
    fn a_restored_task_resume_reminder_is_a_row_with_reminders_hidden(
        kept: Message,
        conversation: Conversation,
    ) -> (bool, bool) {
        let text = kept.user_text().unwrap().to_owned();
        let items = History::new(vec![kept]).into_items();

        let row = InjectedRows::of(conversation).restore(&items[0], false);

        (
            is_injected_item(&items[0], conversation),
            row.map(|row| (row.origin, row.text)) == Some((InjectedOrigin::Reminder, text)),
        )
    }

    #[test]
    fn the_compaction_anchor_never_shows() {
        let items = History::new(vec![Message::synthetic(COMPACTION_ANCHOR.into())]).into_items();

        assert!(is_injected_item(&items[0], Conversation::Main));
        assert_eq!(InjectedRows::default().restore(&items[0], true), None);
    }
}
