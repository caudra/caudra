//! The `notice` events a structured client draws a main session's notice rows from: live as the
//! agent's events draw them, and replayed from the session's logs and transcript. A row its log
//! keeps carries the slot [`NoticeSource`] names it by, live and replayed alike, so a client
//! shown it both ways draws it once.

use std::collections::HashMap;

use caudra_agent::notice::autopilot::{autopilot_notice, decision_notice};
use caudra_agent::notice::{
    Conversation, InjectedOrigin, InjectedRows, NoticeLogs, NoticeSource, SessionNotice,
    session_notice,
};
use caudra_agent::types::AutopilotEvent;
use caudra_agent::{AgentEvent, GoalVerdict, History};
use caudra_providers::HistoryItem;
use caudra_storage::auth::now_millis;
use caudra_storage::autopilot::StoredAutopilotDecision;
use serde::Serialize;
use serde_json::{Value, json};

use crate::structured;

/// A structured client of a session offering it is sent `notice` events: live, and replayed
/// among the stored conversation.
pub(crate) const NOTICES_FEATURE: &str = "session/notices";
pub(crate) const NOTICE_EVENT: &str = "notice";
/// Reminders the harness wrote show as rows: a client folds them, and can hide them.
const SHOW_REMINDERS: bool = true;
const STORED_EVENT: &str = "stored";
pub(crate) const HISTORY_EVENT: &str = "history";
/// Marks an event id that names a message by where it stands, in a transcript whose messages
/// keep no id of their own.
pub(crate) const POSITION_MARK: &str = "@";

/// The `notice` event `notice` sends, without what only the agent reads.
pub(crate) fn notice_event(notice: &SessionNotice) -> Value {
    let mut event = json!({
        "type": NOTICE_EVENT,
        "kind": notice.kind.as_str(),
        "tone": notice.tone.as_str(),
        "text": notice.text,
    });
    if notice.observation {
        event["observation"] = json!(true);
    }
    if let Some(slot) = &notice.slot {
        event["slot"] = json!(slot);
    }
    event
}

/// A replayed notice: after the first `position` transcript items, under `event_id`.
pub(crate) struct ReplayedNotice {
    pub(crate) position: usize,
    pub(crate) event_id: String,
    pub(crate) event: Value,
}

/// A notice a page of a task's conversation holds, which the message at `message_index` told.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageNotice {
    pub(crate) event_id: String,
    pub(crate) event: Value,
    pub(crate) message_index: usize,
}

/// The notices a replay of `items` tells, in transcript order: what the harness wrote into the
/// conversation, each after its item, and the rows `logs` hold. `items` start at transcript item
/// `archived`, and a row logged past them, in a run storage does not hold yet, is left to that
/// run to tell.
pub(crate) fn replayed_notices(
    items: &[HistoryItem],
    logs: &NoticeLogs,
    archived: usize,
) -> Vec<ReplayedNotice> {
    let mut injected = InjectedRows::default();
    let observations = items.iter().enumerate().filter_map(|(at, item)| {
        let row = injected.restore(item, SHOW_REMINDERS)?;
        Some(ReplayedNotice {
            position: at + 1,
            event_id: format!("{HISTORY_EVENT}:{}", item.id),
            event: notice_event(&row.notice()),
        })
    });
    let logged = logs
        .place_in(items, archived)
        .into_iter()
        .filter(|stored| stored.position <= items.len())
        .map(|stored| {
            let slot = stored.source.to_string();
            ReplayedNotice {
                position: stored.position,
                event_id: format!("{STORED_EVENT}:{slot}"),
                event: notice_event(&SessionNotice {
                    slot: Some(slot),
                    ..stored.notice
                }),
            }
        });
    let mut notices: Vec<_> = observations.chain(logged).collect();
    notices.sort_by_key(|notice| notice.position);
    notices
}

/// The notices a page of a task's conversation holds: for each message from message `from` on
/// that the harness wrote, the `injected` event its live run told. Where the messages keep
/// their `ids`, it names the message it is kept under, so a client shown it both ways draws it
/// once, and every read of the page tells it under the same event id. A history whose items do
/// not line up with its messages tells none.
pub(crate) fn task_notices(history: &History, from: usize, ids: bool) -> Vec<PageNotice> {
    let mut injected = InjectedRows::of(Conversation::Task);
    let messages: Vec<_> = history
        .active_items()
        .chunk_by(|left, right| left.group_id == right.group_id)
        .collect();
    if messages.len() != history.len() {
        return Vec::new();
    }
    messages
        .into_iter()
        .enumerate()
        .filter_map(|(index, items)| {
            let row = items
                .iter()
                .filter_map(|item| injected.restore(item, SHOW_REMINDERS))
                .next()?;
            let (task_event, peer_event, hook_event) = match row.origin {
                InjectedOrigin::Task(origin) => (Some(origin), None, None),
                InjectedOrigin::Peer(origin) => (None, Some(origin), None),
                InjectedOrigin::Hook(origin) => (None, None, Some(origin)),
                InjectedOrigin::Autopilot | InjectedOrigin::Refusal | InjectedOrigin::Reminder => {
                    (None, None, None)
                }
            };
            let event = structured::event(&AgentEvent::Injected {
                text: row.text,
                message_id: ids.then_some(items[0].group_id),
                task_event,
                peer_event,
                hook_event,
                autopilot_event: None,
            })?;
            let event_id = match ids {
                true => format!("{HISTORY_EVENT}:{}", items[0].group_id),
                false => format!("{HISTORY_EVENT}:{POSITION_MARK}{index}"),
            };
            (index >= from).then_some(PageNotice {
                event_id,
                event,
                message_index: index,
            })
        })
        .collect()
}

/// Follows a main session's events to the rows they draw. A row its log keeps is slotted by its
/// [`NoticeSource`], and a stall by the count [`InjectedRows`] keeps from the session's start.
#[derive(Default)]
pub(crate) struct LiveNotices {
    injected: InjectedRows,
    /// The decisions drawn whose settling redraws them, by seq.
    decisions: HashMap<u64, StoredAutopilotDecision>,
    /// The engagement running, whose caveats draw rows.
    engagement: Option<u32>,
    /// The check whose verdict ends the goal, which the goal's finish draws the row of.
    finishing: Option<u64>,
}

impl LiveNotices {
    /// Notices of a session whose conversation holds `items`, whose stalls it counts on from.
    pub(crate) fn following(items: &[HistoryItem]) -> Self {
        let mut injected = InjectedRows::default();
        for item in items {
            injected.restore(item, SHOW_REMINDERS);
        }
        Self {
            injected,
            ..Self::default()
        }
    }

    /// The `notice` event `event` sends, if it draws a row.
    pub(crate) fn observe(&mut self, event: &AgentEvent) -> Option<Value> {
        if let Some(row) = self.injected.observe(event, SHOW_REMINDERS) {
            return Some(notice_event(&row.notice()));
        }
        let notice = match event {
            AgentEvent::Autopilot(autopilot) => self.autopilot(autopilot)?,
            AgentEvent::GoalEvaluation {
                seq,
                verdict,
                applied: true,
                ..
            } if *verdict != GoalVerdict::NotMet => {
                self.finishing = Some(*seq);
                return None;
            }
            AgentEvent::GoalFinished { .. } => {
                slotted(session_notice(event, now_millis())?, self.finishing.take())
            }
            event => {
                let notice = session_notice(event, now_millis())?;
                let check = notice.seq;
                slotted(notice, check)
            }
        };
        Some(notice_event(&notice))
    }

    fn autopilot(&mut self, event: &AutopilotEvent) -> Option<SessionNotice> {
        let source = match event {
            AutopilotEvent::Engaged { engagement, .. } => {
                self.engagement = Some(*engagement);
                NoticeSource::Engaged(*engagement)
            }
            AutopilotEvent::Ended { engagement, .. } => {
                self.engagement = None;
                self.decisions.clear();
                NoticeSource::Ended(*engagement)
            }
            AutopilotEvent::Decided(decision) => {
                return Some(self.decided((**decision).clone().into()));
            }
            AutopilotEvent::StoodDown(stood_down) => {
                return Some(self.decided((**stood_down).clone().into()));
            }
            AutopilotEvent::Settled { seq, outcome } => {
                let mut decision = self.decisions.remove(&u64::from(*seq))?;
                decision.outcome = Some(outcome.clone());
                return Some(decision_notice(&decision));
            }
            AutopilotEvent::Caveat { engagement, .. } if self.engagement != Some(*engagement) => {
                return None;
            }
            event => return autopilot_notice(event),
        };
        Some(SessionNotice {
            slot: Some(source.to_string()),
            ..autopilot_notice(event)?
        })
    }

    fn decided(&mut self, decision: StoredAutopilotDecision) -> SessionNotice {
        let notice = decision_notice(&decision);
        self.decisions.insert(decision.seq, decision);
        notice
    }
}

/// `notice` slotted as the goal check `seq` the goal log keeps it as.
fn slotted(notice: SessionNotice, seq: Option<u64>) -> SessionNotice {
    SessionNotice {
        slot: seq.map(|seq| NoticeSource::GoalCheck(seq).to_string()),
        ..notice
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use agent_client_protocol_schema::v1::SessionId;
    use caudra_agent::EMPTY_RESPONSE_RULE;
    use caudra_agent::headless::SavedRun;
    use caudra_agent::tools::ToolRegistry;
    use caudra_providers::{Message, SteeringKind};
    use test_case::test_case;

    use super::*;
    use crate::child_work::ChildView;
    use crate::outbound::{ConnectionId, Frames, Outbound};
    use crate::structured::{EVENT_METHOD, Stream};
    use crate::test_support::history_items;

    const RUN: u64 = 3;
    const CWD: &str = "/project";
    const SESSION: &str = "session-1";
    const SUBAGENT: &str = "task-1";
    const PROMPT: &str = "keep going";
    const STALL_PROMPT: &str = "Your last response was empty. Continue.";
    const GOAL_DEFERRED: &str = "goal_deferred";
    const FIRST_STALL: &str = "stall:1";
    const SECOND_STALL: &str = "stall:2";

    fn deferred() -> AgentEvent {
        AgentEvent::GoalDeferred {
            active_background_tasks: 1,
        }
    }

    fn nudge(attempt: u32) -> AgentEvent {
        AgentEvent::Nudge { attempt, limit: 3 }
    }

    fn stall_prompt() -> AgentEvent {
        AgentEvent::Injected {
            text: STALL_PROMPT.into(),
            message_id: None,
            task_event: None,
            peer_event: None,
            hook_event: None,
            autopilot_event: None,
        }
    }

    fn stall_message() -> Message {
        Message::steering(
            STALL_PROMPT.into(),
            EMPTY_RESPONSE_RULE,
            SteeringKind::Recovery,
        )
    }

    fn connection(structured: bool) -> (Outbound, Frames) {
        let (connection, frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        connection.structured(structured);
        (connection, frames)
    }

    /// The params of the `notice` events `frames` hold.
    fn told(frames: &Frames) -> Vec<Value> {
        frames
            .queue
            .try_iter()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == EVENT_METHOD)
            .map(|message| message["params"].clone())
            .filter(|params| params["event"]["type"] == NOTICE_EVENT)
            .collect()
    }

    /// Observes `events` as a main session's run [`RUN`] on `audience`.
    fn observe(stream: &mut Stream, audience: &Outbound, events: &[AgentEvent]) {
        for event in events {
            stream.observe(
                event,
                &ToolRegistry::new(),
                audience,
                &SessionId::new(SESSION),
                Some(RUN),
            );
        }
    }

    #[test]
    fn a_deferral_is_told_once_live_and_once_to_a_connection_attaching_mid_turn() {
        let (opener, opener_frames) = connection(true);
        let audience = opener.session();
        audience.keep_runs(SavedRun::default());
        observe(&mut Stream::new(Path::new(CWD)), &audience, &[deferred()]);
        let (late, late_frames) = connection(true);
        audience
            .attach(&late, &SessionId::new(SESSION), || Ok(Vec::new()))
            .unwrap();

        let live = told(&opener_frames);

        assert_eq!(live.len(), 1);
        assert_eq!(
            (&live[0]["event"]["kind"], &live[0]["runId"]),
            (&json!(GOAL_DEFERRED), &json!(RUN))
        );
        assert_eq!(told(&late_frames), live);
    }

    #[test]
    fn each_deferral_is_a_row_of_its_own() {
        let (opener, frames) = connection(true);
        let audience = opener.session();
        observe(
            &mut Stream::new(Path::new(CWD)),
            &audience,
            &[deferred(), deferred()],
        );

        let ids: Vec<_> = told(&frames)
            .into_iter()
            .map(|params| params["eventId"].clone())
            .collect();

        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    #[test_case(true => 1 ; "a_structured_client")]
    #[test_case(false => 0 ; "a_plain_client")]
    fn only_a_structured_client_is_told_notices(structured: bool) -> usize {
        let (opener, frames) = connection(structured);
        let audience = opener.session();
        observe(&mut Stream::new(Path::new(CWD)), &audience, &[deferred()]);

        told(&frames).len()
    }

    #[test]
    fn a_child_draws_no_notice_and_keeps_its_raw_events() {
        let (opener, frames) = connection(true);
        opener.child_view(ChildView::Sessions);
        let audience = opener.session();
        let mut stream = Stream::new(Path::new(CWD));
        for event in [deferred(), nudge(1), stall_prompt()] {
            stream.observe_child(
                &event,
                &ToolRegistry::new(),
                &audience,
                &SessionId::new(SESSION),
                SUBAGENT,
            );
        }

        let events = frames
            .queue
            .try_iter()
            .map(|frame| frame.message()["params"]["event"]["type"].clone())
            .collect::<Vec<_>>();

        assert!(!events.contains(&json!(NOTICE_EVENT)), "{events:?}");
        assert!(events.contains(&json!(GOAL_DEFERRED)), "{events:?}");
    }

    /// A stall's attempts redraw one row, slotted past the stalls the conversation already
    /// holds, as its replay slots them.
    #[test]
    fn a_stalls_attempts_share_the_slot_its_replay_draws() {
        let (opener, frames) = connection(true);
        let audience = opener.session();
        let mut stream = Stream::new(Path::new(CWD)).following(&history_items(&[
            stall_message(),
            Message::user(PROMPT.into()),
        ]));
        observe(
            &mut stream,
            &audience,
            &[nudge(1), stall_prompt(), nudge(2), stall_prompt()],
        );
        let replayed = replayed_notices(
            &history_items(&[
                stall_message(),
                Message::user(PROMPT.into()),
                stall_message(),
                stall_message(),
            ]),
            &NoticeLogs::default(),
            0,
        );

        let live = told(&frames);

        assert_eq!(
            live.iter()
                .map(|params| &params["event"]["slot"])
                .collect::<Vec<_>>(),
            [&json!(SECOND_STALL), &json!(SECOND_STALL)]
        );
        assert_ne!(live[0]["eventId"], live[1]["eventId"]);
        assert_eq!(
            replayed
                .iter()
                .map(|notice| &notice.event["slot"])
                .collect::<Vec<_>>(),
            [
                &json!(FIRST_STALL),
                &json!(SECOND_STALL),
                &json!(SECOND_STALL)
            ]
        );
    }
}
