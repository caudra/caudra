//! Which trigger an event matches, and which messaging targets a script may reach. Topic
//! patterns stay opaque: the caller injects the messaging grammar.

use crate::event::{Admission, EventDetail, MessageDetail, SenderKind};
use crate::meta::{MessageFilter, NAME_WILDCARD, Trigger};

pub trait TopicMatcher {
    fn matches(&self, pattern: &str, topic: &str) -> bool;
}

/// The index of the first trigger of the event's kind whose static options match. Schedule
/// events never match here: the scheduler routes them with their trigger index.
pub fn first_match(
    triggers: &[Trigger],
    detail: &EventDetail,
    topics: &dyn TopicMatcher,
) -> Option<usize> {
    triggers
        .iter()
        .position(|trigger| trigger_matches(trigger, detail, topics))
}

/// Whether `name`, spelled `@name`, matches `@name`, `@prefix-*` or `*`.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix(NAME_WILDCARD) {
        Some(prefix) => name.starts_with(prefix),
        None => pattern == name,
    }
}

fn trigger_matches(trigger: &Trigger, detail: &EventDetail, topics: &dyn TopicMatcher) -> bool {
    match (trigger, detail) {
        (Trigger::Armed, EventDetail::Armed { .. })
        | (Trigger::Idle { .. }, EventDetail::Idle(_)) => true,
        (Trigger::NeedsInput { inputs, .. }, EventDetail::NeedsInput { input, .. }) => {
            inputs.contains(input)
        }
        (Trigger::GoalFinished { verdicts }, EventDetail::GoalFinished(goal)) => {
            verdicts.contains(&goal.verdict)
        }
        (Trigger::MessageReceived(filter), EventDetail::MessageReceived(message)) => {
            message_matches(filter, message, topics)
        }
        (Trigger::WorkFinished { groups, states }, EventDetail::WorkFinished(work)) => {
            listed_or_all(groups, &work.group) && states.contains(&work.state)
        }
        (
            Trigger::CommissionFinished { assignees, states },
            EventDetail::CommissionFinished(commission),
        ) => {
            states.contains(&commission.state)
                && (assignees.is_empty()
                    || commission.assignee.as_deref().is_some_and(|assignee| {
                        assignees
                            .iter()
                            .any(|pattern| name_matches(pattern, assignee))
                    }))
        }
        _ => false,
    }
}

fn listed_or_all(listed: &[String], name: &str) -> bool {
    listed.is_empty() || listed.iter().any(|entry| entry == name)
}

fn message_matches(
    filter: &MessageFilter,
    message: &MessageDetail,
    topics: &dyn TopicMatcher,
) -> bool {
    filter.audiences.contains(&message.audience)
        && message.admission == Admission::Queued
        && (filter.from_hooks || message.sender_kind != SenderKind::Hook)
        && (filter.topics.is_empty()
            || message.topic.as_deref().is_some_and(|topic| {
                filter
                    .topics
                    .iter()
                    .any(|pattern| topics.matches(pattern, topic))
            }))
        && sender_matches(filter, message)
}

/// With `senders` set, a session or hook must match a sender pattern by its `@name`, and a
/// script never does.
fn sender_matches(filter: &MessageFilter, message: &MessageDetail) -> bool {
    filter.senders.is_empty()
        || message.sender.as_deref().is_some_and(|sender| {
            message.sender_kind != SenderKind::Script
                && filter
                    .senders
                    .iter()
                    .any(|pattern| name_matches(pattern, sender))
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use test_case::test_case;

    use super::*;
    use crate::event::{
        Admission, ArmedReason, Audience, CommissionFinishedDetail, CommissionOutcome, Delivery,
        GoalFinishedDetail, GoalVerdict, IdleDetail, InputKind, StartedBy, TurnOutcome,
        WorkFinishedDetail, WorkState,
    };
    use crate::meta::{CatchUp, Schedule};
    use crate::untrusted::Untrusted;

    const TOPIC: &str = "ci.failures";
    const OTHER_TOPIC: &str = "swarm.status";
    const WATCHER: &str = "@ci-watcher";
    const WORKER: &str = "@worker-2";
    const WORKERS: &str = "@worker-*";
    const STRANGER: &str = "@librarian";
    const LABEL: &str = "nightly-ci";
    const GROUP: &str = "swarm-tasks";
    const OTHER_GROUP: &str = "review-queue";
    const MESSAGE_ID: &str = "message-1";
    const TEXT: &str = "CI failed on main";
    const POLL_EVERY: Duration = Duration::from_mins(5);
    const POLL_CRON: &str = "*/5 * * * *";

    struct ExactTopics;

    impl TopicMatcher for ExactTopics {
        fn matches(&self, pattern: &str, topic: &str) -> bool {
            pattern == topic
        }
    }

    fn filter() -> MessageFilter {
        MessageFilter {
            audiences: vec![Audience::Direct, Audience::Topic, Audience::Broadcast],
            topics: Vec::new(),
            senders: Vec::new(),
            from_hooks: false,
        }
    }

    fn message(sender_kind: SenderKind, sender: Option<&str>) -> MessageDetail {
        MessageDetail {
            message_id: MESSAGE_ID.to_owned(),
            audience: Audience::Topic,
            topic: Some(TOPIC.to_owned()),
            sender_kind,
            sender: sender.map(str::to_owned),
            sender_hook: None,
            sender_label: None,
            sender_title: None,
            sender_cwd: None,
            text: Untrusted::text(TEXT),
            reply_to: None,
            thread: None,
            admission: Admission::Queued,
            delivery: Delivery::Live,
        }
    }

    fn from_script(label: &str) -> MessageDetail {
        MessageDetail {
            sender_label: Some(Untrusted::text(label)),
            ..message(SenderKind::Script, None)
        }
    }

    fn received(filter: MessageFilter, message: MessageDetail) -> bool {
        first_match(
            &[Trigger::MessageReceived(filter)],
            &EventDetail::MessageReceived(message),
            &ExactTopics,
        )
        .is_some()
    }

    fn idle() -> EventDetail {
        EventDetail::Idle(IdleDetail {
            outcome: TurnOutcome::Completed,
            error_kind: None,
            error: None,
            started_by: StartedBy::User,
            hooks: Vec::new(),
            runs: 1,
            busy_s: 0,
            cost: None,
            work: Vec::new(),
            last_response: Untrusted::text(TEXT),
        })
    }

    fn goal_finished(verdict: GoalVerdict) -> EventDetail {
        EventDetail::GoalFinished(GoalFinishedDetail {
            verdict,
            condition: TEXT.to_owned(),
            reason: Untrusted::text(TEXT),
            evaluations: 1,
            duration_s: 0,
            cost: None,
            autopilot: false,
        })
    }

    fn work_finished(group: &str, state: WorkState) -> EventDetail {
        EventDetail::WorkFinished(WorkFinishedDetail {
            group: group.to_owned(),
            work: MESSAGE_ID.to_owned(),
            message_id: MESSAGE_ID.to_owned(),
            topic: None,
            state,
            attempts: 1,
            max_attempts: 1,
            member: None,
            pause_reason: None,
            detail: None,
        })
    }

    fn commission_finished(assignee: &str, state: CommissionOutcome) -> EventDetail {
        EventDetail::CommissionFinished(CommissionFinishedDetail {
            commission: MESSAGE_ID.to_owned(),
            assignee: Some(assignee.to_owned()),
            state,
            result: None,
            reason: None,
            evidence: Vec::new(),
            chain: None,
        })
    }

    fn polling() -> Trigger {
        Trigger::Schedule(Schedule {
            expression: POLL_CRON.to_owned(),
            cron: POLL_CRON.parse().unwrap(),
            catch_up: CatchUp::Once,
        })
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn the_first_trigger_of_the_kind_wins() {
        let triggers = [
            polling(),
            Trigger::Idle {
                delay: Duration::ZERO,
            },
            Trigger::Armed,
            Trigger::Idle { delay: POLL_EVERY },
        ];
        assert_eq!(first_match(&triggers, &idle(), &ExactTopics), Some(1));
        assert_eq!(
            first_match(
                &triggers,
                &EventDetail::Armed {
                    reason: ArmedReason::Manual
                },
                &ExactTopics
            ),
            Some(2)
        );
    }

    #[test]
    fn schedule_events_are_routed_by_the_scheduler() {
        let detail = EventDetail::Schedule {
            scheduled_for: 0,
            late_by_s: 0,
        };
        assert_eq!(first_match(&[polling()], &detail, &ExactTopics), None);
    }

    #[test]
    fn a_trigger_of_another_kind_never_matches() {
        assert_eq!(first_match(&[Trigger::Armed], &idle(), &ExactTopics), None);
    }

    #[test_case(InputKind::Permission => true; "listed")]
    #[test_case(InputKind::Messages => false; "unlisted")]
    fn needs_input_filters_by_input(input: InputKind) -> bool {
        let trigger = Trigger::NeedsInput {
            delay: Duration::ZERO,
            inputs: vec![InputKind::Permission, InputKind::Question],
        };
        let detail = EventDetail::NeedsInput {
            input,
            tool: None,
            waiting_s: 0,
        };
        first_match(&[trigger], &detail, &ExactTopics).is_some()
    }

    #[test_case(GoalVerdict::Met => true; "listed")]
    #[test_case(GoalVerdict::Cleared => false; "unlisted")]
    fn goal_finished_filters_by_verdict(verdict: GoalVerdict) -> bool {
        let trigger = Trigger::GoalFinished {
            verdicts: vec![GoalVerdict::Met, GoalVerdict::Impossible],
        };
        first_match(&[trigger], &goal_finished(verdict), &ExactTopics).is_some()
    }

    #[test_case(&[GROUP], GROUP, WorkState::Completed => true; "listed_group")]
    #[test_case(&[], OTHER_GROUP, WorkState::Failed => true; "any_group")]
    #[test_case(&[GROUP], OTHER_GROUP, WorkState::Completed => false; "unlisted_group")]
    #[test_case(&[], GROUP, WorkState::Paused => false; "unlisted_state")]
    fn work_finished_filters_by_group_and_state(
        groups: &[&str],
        group: &str,
        state: WorkState,
    ) -> bool {
        let trigger = Trigger::WorkFinished {
            groups: strings(groups),
            states: vec![WorkState::Completed, WorkState::Failed],
        };
        first_match(&[trigger], &work_finished(group, state), &ExactTopics).is_some()
    }

    #[test_case(&[WORKERS], WORKER, CommissionOutcome::DeadlineExceeded => true; "a_matching_assignee")]
    #[test_case(&[], STRANGER, CommissionOutcome::Completed => true; "any_assignee")]
    #[test_case(&[WATCHER], WORKER, CommissionOutcome::Completed => false; "an_unlisted_assignee")]
    #[test_case(&[], WORKER, CommissionOutcome::Declined => false; "an_unlisted_state")]
    fn commission_finished_filters_by_assignee_and_state(
        assignees: &[&str],
        assignee: &str,
        state: CommissionOutcome,
    ) -> bool {
        let trigger = Trigger::CommissionFinished {
            assignees: strings(assignees),
            states: vec![
                CommissionOutcome::Completed,
                CommissionOutcome::DeadlineExceeded,
            ],
        };
        first_match(
            &[trigger],
            &commission_finished(assignee, state),
            &ExactTopics,
        )
        .is_some()
    }

    #[test_case(vec![Audience::Topic] => true; "listed")]
    #[test_case(vec![Audience::Direct] => false; "unlisted")]
    fn messages_filter_by_audience(audiences: Vec<Audience>) -> bool {
        received(
            MessageFilter {
                audiences,
                ..filter()
            },
            message(SenderKind::Session, Some(WATCHER)),
        )
    }

    #[test_case(&[], Some(OTHER_TOPIC) => true; "any_topic")]
    #[test_case(&[], None => true; "any_message")]
    #[test_case(&[OTHER_TOPIC, TOPIC], Some(TOPIC) => true; "a_matching_pattern")]
    #[test_case(&[TOPIC], Some(OTHER_TOPIC) => false; "no_matching_pattern")]
    #[test_case(&[TOPIC], None => false; "a_direct_message")]
    fn messages_filter_by_topic(patterns: &[&str], topic: Option<&str>) -> bool {
        received(
            MessageFilter {
                topics: strings(patterns),
                ..filter()
            },
            MessageDetail {
                topic: topic.map(str::to_owned),
                ..message(SenderKind::Session, Some(WATCHER))
            },
        )
    }

    #[test_case(&[], message(SenderKind::Session, Some(STRANGER)) => true; "no_sender_filter")]
    #[test_case(&[], from_script(LABEL) => true; "a_script_without_a_sender_filter")]
    #[test_case(&[WATCHER], message(SenderKind::Session, Some(WATCHER)) => true; "a_named_session")]
    #[test_case(&[WORKERS], message(SenderKind::Session, Some(WORKER)) => true; "a_prefix_pattern")]
    #[test_case(&[WATCHER], message(SenderKind::Session, Some(STRANGER)) => false; "an_unlisted_session")]
    #[test_case(&["*"], from_script(LABEL) => false; "a_script_against_sender_patterns")]
    fn messages_filter_by_sender(senders: &[&str], message: MessageDetail) -> bool {
        received(
            MessageFilter {
                senders: strings(senders),
                ..filter()
            },
            message,
        )
    }

    #[test_case(false => false; "ignored_by_default")]
    #[test_case(true => true; "when_asked_for")]
    fn hook_senders(from_hooks: bool) -> bool {
        received(
            MessageFilter {
                from_hooks,
                ..filter()
            },
            message(SenderKind::Hook, Some(WATCHER)),
        )
    }

    #[test_case(Admission::Queued => true; "queued")]
    #[test_case(Admission::Held => false; "held")]
    fn messages_filter_by_admission(admission: Admission) -> bool {
        received(
            filter(),
            MessageDetail {
                admission,
                ..message(SenderKind::Session, Some(WATCHER))
            },
        )
    }

    #[test_case("*", WORKER => true; "anyone")]
    #[test_case(WATCHER, WATCHER => true; "exact")]
    #[test_case(WATCHER, WORKER => false; "another_name")]
    #[test_case(WORKERS, WORKER => true; "prefix")]
    #[test_case(WORKERS, "@worker" => false; "the_bare_prefix")]
    #[test_case(WORKERS, "@workers-1" => false; "a_longer_word")]
    fn name_patterns(pattern: &str, name: &str) -> bool {
        name_matches(pattern, name)
    }
}
