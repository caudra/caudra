//! The wording every autopilot surface shares: a decision's line and details, what became of
//! it, why an engagement ended and what it spent, and the rows each draws in a transcript.

use std::iter;
use std::time::Duration;

use caudra_providers::{AutopilotMessageKind, TokenUsage};
use caudra_storage::autopilot::{
    AutopilotBudget, AutopilotEnd, DecisionOutcome, DecisionPayload, StoredAutopilotDecision,
    StoredAutopilotEngagement,
};

use super::format::{format_elapsed, markdown_code_span};
use super::{NoticeKind, NoticeTone, SessionNotice};
use crate::autopilot::{ActionName, EngagementSpend};
use crate::decisions::counted;
use crate::types::AutopilotEvent;

pub const STOPPED: &str = "stopped";
pub const GOAL_MET: &str = "goal met";
pub const GOAL_IMPOSSIBLE: &str = "goal impossible";
pub const CONTINUATIONS_SPENT: &str = "continuation limit reached";
pub const COST_SPENT: &str = "cost limit reached";
pub const TIME_SPENT: &str = "time limit reached";
pub const ERROR_END: &str = "error";
pub const LEFT_TO_YOU_LEAD: &str = "left the";
pub const LEFT_TO_YOU_TAIL: &str = "to you";
pub const REASON_SEPARATOR: &str = " · ";
pub const HUMAN_FIRST_TAG: &str = "you answered first";
pub const TAKEN_OVER_TAG: &str = "you took it";
pub const ANSWERED_TAG: &str = "you";
pub const SUPERSEDED_TAG: &str = "superseded";
pub const CANCELLED_TAG: &str = "cancelled";
pub const DENIED_UNATTENDED_TAG: &str = "denied, nobody to ask";
pub const LEFT_TO_YOU_TAG: &str = "left to you";
const APPLIED_OUTCOME: &str = "autopilot's answer took effect";
const HUMAN_FIRST_OUTCOME: &str = "you answered before autopilot";
const TAKEN_OVER_OUTCOME: &str = "you took it over while autopilot was deciding";
const SUPERSEDED_OUTCOME: &str = "settled before autopilot answered";
const CANCELLED_OUTCOME: &str = "the run stopped before anyone answered";
const ANSWERED_OUTCOME: &str = "left to you, and you answered";
const DENIED_UNATTENDED_OUTCOME: &str = "left to you with nobody to ask, so it was denied";
const GUIDANCE_LABEL: &str = "Guidance";
const REPLY_LABEL: &str = "Reply";
const FEEDBACK_LABEL: &str = "Feedback";
const ANSWER_LABEL: &str = "Answer";
const NOTHING_PICKED: &str = "nothing picked";
const LABEL_SEPARATOR: &str = ", ";
pub const OUTCOME_LABEL: &str = "Outcome";
pub const AGENT_LABEL: &str = "Agent";
pub const MAIN_AGENT: &str = "main";
pub const DELEGATE_LABEL: &str = "Delegate";
const CONTINUATION_WORD: &str = "continuation";
pub const CONTINUATIONS_WORD: &str = "continuations";
const RETRY_WORD: &str = "retry";
const RETRIES_WORD: &str = "retries";
const SUBSCRIPTION_WORD: &str = "subscription";
/// Joins the words of a kind's wire name, such as `second_opinion`.
const NAME_WORD_JOINER: char = '_';
const WORD_SEPARATOR: &str = " ";
pub const MINUTES: &str = "min";
pub const BUDGET_SEPARATOR: &str = " · ";
pub const MS_PER_MINUTE: u64 = 60_000;
pub const ENGAGED_ROW: &str = "engaged";
pub const ENDED_ROW: &str = "ended";
pub const RETRYING_ROW: &str = "retrying";
const LINE_BREAK: &str = "\n";
/// What parts an implement message's header from the plan it carries.
const IMPLEMENT_HEADER_END: &str = "\n\n";
const DECISION_SLOT: &str = "autopilot_decision";

pub fn end_reason(reason: &AutopilotEnd) -> &str {
    match reason {
        AutopilotEnd::Error { message } => message,
        other => end_notice(other),
    }
}

/// The end in fixed words, for text that can leave the terminal: an error's message stays out
/// of it.
pub fn end_notice(reason: &AutopilotEnd) -> &'static str {
    match reason {
        AutopilotEnd::Stopped { .. } => STOPPED,
        AutopilotEnd::GoalMet => GOAL_MET,
        AutopilotEnd::GoalImpossible => GOAL_IMPOSSIBLE,
        AutopilotEnd::Budget {
            kind: AutopilotBudget::Continuations,
        } => CONTINUATIONS_SPENT,
        AutopilotEnd::Budget {
            kind: AutopilotBudget::Cost,
        } => COST_SPENT,
        AutopilotEnd::Budget {
            kind: AutopilotBudget::Time,
        } => TIME_SPENT,
        AutopilotEnd::Error { .. } => ERROR_END,
    }
}

/// What was decided about what, and why. An escalation reads as the thing handed back to the
/// user. `subject` goes in as given, so a caller drawing markdown quotes it first.
pub fn decision_text(kind: &str, action: &str, subject: &str, reason: &str) -> String {
    let kind = kind_words(kind);
    let head = if action == ActionName::Escalate.name() {
        format!("{LEFT_TO_YOU_LEAD} {kind} {LEFT_TO_YOU_TAIL}")
    } else {
        format!("{kind} {action}")
    };
    if subject.is_empty() {
        format!("{head}{REASON_SEPARATOR}{reason}")
    } else {
        format!("{head}: {subject}{REASON_SEPARATOR}{reason}")
    }
}

/// A kind's wire name as words, such as `second opinion`.
pub fn kind_words(kind: &str) -> String {
    kind.replace(NAME_WORD_JOINER, WORD_SEPARATOR)
}

/// A decision's line as [`decision_text`] reads it, or for one autopilot stood down from, its
/// kind and subject. What became of it follows unless autopilot's own action took effect.
/// `subject` goes in as given.
pub fn decision_title(decision: &StoredAutopilotDecision, subject: &str) -> String {
    let head = match &decision.action {
        Some(action) => decision_text(&decision.kind, action, subject, &decision.reason),
        None if subject.is_empty() => kind_words(&decision.kind),
        None => format!("{}: {subject}", kind_words(&decision.kind)),
    };
    match decision.outcome.as_ref().and_then(outcome_tag) {
        Some(tag) => format!("{head}{REASON_SEPARATOR}{tag}"),
        None => head,
    }
}

/// What became of a decision in a few words, `None` when autopilot's own action took effect.
pub fn outcome_tag(outcome: &DecisionOutcome) -> Option<String> {
    let tag = match outcome {
        DecisionOutcome::Applied => return None,
        DecisionOutcome::Answered { answer } => return Some(format!("{ANSWERED_TAG}: {answer}")),
        DecisionOutcome::HumanFirst { .. } => HUMAN_FIRST_TAG,
        DecisionOutcome::TakenOver => TAKEN_OVER_TAG,
        DecisionOutcome::Superseded => SUPERSEDED_TAG,
        DecisionOutcome::Cancelled => CANCELLED_TAG,
        DecisionOutcome::DeniedUnattended => DENIED_UNATTENDED_TAG,
    };
    Some(tag.to_owned())
}

/// Whether autopilot handed the decision back to the user.
pub fn is_escalation(decision: &StoredAutopilotDecision) -> bool {
    decision.action.as_deref() == Some(ActionName::Escalate.name())
}

/// What happened once autopilot decided, in words. An escalation nothing is known to have
/// followed was left to the user. `None` when nothing is known, as on a row stored before
/// outcomes were.
pub fn outcome_sentence(decision: &StoredAutopilotDecision) -> Option<String> {
    let sentence = match &decision.outcome {
        Some(DecisionOutcome::HumanFirst { answer }) => {
            return Some(format!("{HUMAN_FIRST_OUTCOME}: {answer}"));
        }
        Some(DecisionOutcome::Answered { answer }) => {
            return Some(format!("{ANSWERED_OUTCOME}: {answer}"));
        }
        Some(DecisionOutcome::Applied) => APPLIED_OUTCOME,
        Some(DecisionOutcome::TakenOver) => TAKEN_OVER_OUTCOME,
        Some(DecisionOutcome::Superseded) => SUPERSEDED_OUTCOME,
        Some(DecisionOutcome::Cancelled) => CANCELLED_OUTCOME,
        Some(DecisionOutcome::DeniedUnattended) => DENIED_UNATTENDED_OUTCOME,
        None if is_escalation(decision) => LEFT_TO_YOU_TAG,
        None => return None,
    };
    Some(sentence.to_owned())
}

/// What autopilot said beside its reason: its guidance, its reply, its feedback, or the labels
/// it picked for each question, one line each.
pub fn payload_lines(payload: &DecisionPayload) -> Vec<String> {
    match payload {
        DecisionPayload::Guidance(text) => vec![format!("{GUIDANCE_LABEL}: {text}")],
        DecisionPayload::Text(text) => vec![format!("{REPLY_LABEL}: {text}")],
        DecisionPayload::Feedback(text) => vec![format!("{FEEDBACK_LABEL}: {text}")],
        DecisionPayload::Answers(answers) => answers
            .iter()
            .enumerate()
            .map(|(index, labels)| {
                let picked = if labels.is_empty() {
                    NOTHING_PICKED.to_owned()
                } else {
                    labels.join(LABEL_SEPARATOR)
                };
                format!("{ANSWER_LABEL} {}: {picked}", index + 1)
            })
            .collect(),
    }
}

/// The agent a decision was made for, [`MAIN_AGENT`] for the main one.
pub fn agent_name(decision: &StoredAutopilotDecision) -> &str {
    decision.agent.as_deref().unwrap_or(MAIN_AGENT)
}

/// The delegate's model, tokens and cost, as much of it as is known.
pub fn delegate_spend(decision: &StoredAutopilotDecision) -> Option<String> {
    let spend = match (decision.usage, decision.cost) {
        (Some(usage), cost) => Some(TokenUsage::from(usage).format(cost)),
        (None, Some(cost)) => Some(format!("${cost:.3}")),
        (None, None) => None,
    };
    let parts: Vec<String> = decision.model.iter().cloned().chain(spend).collect();
    (!parts.is_empty()).then(|| parts.join(REASON_SEPARATOR))
}

/// What a decision's transcript row opens to: what autopilot said, what happened, the agent,
/// and the delegate's model and spend. What the delegate was shown stays in the log.
pub fn decision_details(decision: &StoredAutopilotDecision) -> Vec<String> {
    let mut details = decision
        .payload
        .as_ref()
        .map(payload_lines)
        .unwrap_or_default();
    details.extend(outcome_sentence(decision).map(|outcome| format!("{OUTCOME_LABEL}: {outcome}")));
    details.push(format!("{AGENT_LABEL}: {}", agent_name(decision)));
    details.extend(delegate_spend(decision).map(|spend| format!("{DELEGATE_LABEL}: {spend}")));
    details
}

/// What an engagement used, such as `12 continuations · $0.42 · 18 min · 2 retries`.
/// Continuations always count, and the rest only once spent.
pub fn spend_summary(engagement: &StoredAutopilotEngagement) -> String {
    let mut parts = vec![counted(
        engagement.continuations as usize,
        CONTINUATION_WORD,
        CONTINUATIONS_WORD,
    )];
    if engagement.cost_usd > 0.0 {
        parts.push(format!("${:.2}", engagement.cost_usd));
    }
    if engagement.subscription_cost_usd > 0.0 {
        parts.push(format!(
            "${:.2} {SUBSCRIPTION_WORD}",
            engagement.subscription_cost_usd
        ));
    }
    let minutes = engagement.elapsed_ms / MS_PER_MINUTE;
    if minutes > 0 {
        parts.push(format!("{minutes} {MINUTES}"));
    }
    if engagement.retries > 0 {
        parts.push(counted(
            engagement.retries as usize,
            RETRY_WORD,
            RETRIES_WORD,
        ));
    }
    parts.join(BUDGET_SEPARATOR)
}

/// A decision row's title, its subject quoted so the markdown title draws it as written, then
/// the details it folds open to, one per line.
pub fn decision_body(decision: &StoredAutopilotDecision) -> String {
    let subject = if decision.subject.is_empty() {
        String::new()
    } else {
        markdown_code_span(&decision.subject)
    };
    iter::once(decision_title(decision, &subject))
        .chain(decision_details(decision))
        .collect::<Vec<_>>()
        .join(LINE_BREAK)
}

/// The row an engagement's end draws: why it ended and what it spent.
pub fn ended_row(end: &AutopilotEnd, engagement: &StoredAutopilotEngagement) -> String {
    format!(
        "{ENDED_ROW}: {}{REASON_SEPARATOR}{}",
        end_reason(end),
        spend_summary(engagement)
    )
}

pub fn retrying_row(attempt: u32, limit: u32, delay_ms: u64, error: &str) -> String {
    let delay = format_elapsed(Duration::from_millis(delay_ms).as_secs());
    format!("{RETRYING_ROW} {attempt}/{limit} in {delay}: {error}")
}

/// A live implement message draws its header alone, under the plan card the handoff already
/// drew, as a human's handoff does. Restored, it is one row with the plan in it, again as a
/// human's is.
pub fn live_autopilot_text(text: String, kind: AutopilotMessageKind) -> String {
    match (kind, text.split_once(IMPLEMENT_HEADER_END)) {
        (AutopilotMessageKind::Implement, Some((header, _))) => header.to_owned(),
        _ => text,
    }
}

pub(super) fn autopilot_row(text: String) -> SessionNotice {
    SessionNotice::new(NoticeKind::Autopilot, NoticeTone::Autopilot, text)
}

/// A decision's row, which the decision's settling redraws in place.
pub fn decision_notice(decision: &StoredAutopilotDecision) -> SessionNotice {
    SessionNotice {
        seq: Some(decision.seq),
        observation: true,
        slot: Some(format!("{DECISION_SLOT}:{}", decision.seq)),
        ..SessionNotice::new(
            NoticeKind::AutopilotDecision,
            NoticeTone::Autopilot,
            decision_body(decision),
        )
    }
}

/// The row an engagement's end draws, from what it spent.
fn ended_notice(end: &AutopilotEnd, engagement: u32, spend: &EngagementSpend) -> SessionNotice {
    let ended = StoredAutopilotEngagement {
        engagement,
        engaged_at_ms: 0,
        engaged_history_len: 0,
        goal: None,
        owns_goal: false,
        ended_at_ms: None,
        ended_history_len: None,
        end: Some(end.clone()),
        continuations: spend.continuations,
        cost_usd: spend.cost_usd,
        subscription_cost_usd: spend.subscription_cost_usd,
        elapsed_ms: spend.elapsed_ms,
        retries: spend.retries,
    };
    autopilot_row(ended_row(end, &ended))
}

/// The row an autopilot event draws. A settled decision redraws the decision's row, which the
/// event alone cannot word: a front end holding the decision draws [`decision_notice`] of it.
/// A caveat's row is due only while its engagement runs, which the front end checks.
pub fn autopilot_notice(event: &AutopilotEvent) -> Option<SessionNotice> {
    let notice = match event {
        AutopilotEvent::Engaged { .. } => autopilot_row(ENGAGED_ROW.to_owned()),
        AutopilotEvent::Decided(decision) => decision_notice(&(**decision).clone().into()),
        AutopilotEvent::StoodDown(stood_down) => decision_notice(&(**stood_down).clone().into()),
        AutopilotEvent::Retrying {
            attempt,
            limit,
            delay_ms,
            error,
        } => autopilot_row(retrying_row(*attempt, *limit, *delay_ms, error)),
        AutopilotEvent::Caveat { caveat, .. } => autopilot_row(caveat.to_string()),
        AutopilotEvent::Ended {
            reason,
            engagement,
            spend,
        } => ended_notice(reason, *engagement, spend),
        AutopilotEvent::Deciding { .. }
        | AutopilotEvent::Settled { .. }
        | AutopilotEvent::ImplementPlan { .. } => return None,
    };
    Some(notice)
}

#[cfg(test)]
mod tests {
    use caudra_storage::autopilot::AutopilotStopper;
    use test_case::test_case;

    use super::*;
    use crate::autopilot::{AutopilotDecision, DecisionKind};

    const SUBJECT: &str = "shell: cargo test";
    const REASON: &str = "the tests need running";
    const SUBAGENT: &str = "research";
    const BOUND_MODEL: &str = "anthropic/claude-haiku-4-5";
    const GOAL: &str = "the suite is green";
    const ERROR: &str = "overloaded";
    const CONTINUATIONS: u32 = 12;
    const COST: f64 = 0.5;
    const ELAPSED_MS: u64 = 5 * MS_PER_MINUTE;
    const SEQ: u32 = 4;
    const RETRYING_TEXT: &str = "retrying 2/5 in 3s: overloaded";
    const ENDED_TEXT: &str = "ended: stopped · 12 continuations · $0.50 · 5 min";

    fn decision() -> AutopilotDecision {
        AutopilotDecision {
            seq: SEQ,
            at_ms: 0,
            kind: DecisionKind::Permission,
            action: ActionName::Allow,
            subject: SUBJECT.into(),
            reason: REASON.into(),
            agent: None,
            tool_use_id: None,
            history_len: 0,
            model: None,
            usage: None,
            cost: None,
            engagement: None,
            item: None,
            payload: None,
            outcome: None,
        }
    }

    fn stored_decision(
        action: Option<ActionName>,
        outcome: Option<DecisionOutcome>,
    ) -> StoredAutopilotDecision {
        StoredAutopilotDecision {
            action: action.map(|action| action.name().to_owned()),
            outcome,
            ..decision().into()
        }
    }

    fn engagement(
        continuations: u32,
        cost_usd: f64,
        subscription: f64,
        elapsed_ms: u64,
        retries: u32,
    ) -> StoredAutopilotEngagement {
        StoredAutopilotEngagement {
            engagement: 1,
            engaged_at_ms: 0,
            engaged_history_len: 0,
            goal: None,
            owns_goal: false,
            ended_at_ms: None,
            ended_history_len: None,
            end: None,
            continuations,
            cost_usd,
            subscription_cost_usd: subscription,
            elapsed_ms,
            retries,
        }
    }

    #[test_case("permission", "allow", SUBJECT, format!("permission allow: {SUBJECT}{REASON_SEPARATOR}{REASON}") ; "a_decision")]
    #[test_case("second_opinion", "agree", "", format!("second opinion agree{REASON_SEPARATOR}{REASON}") ; "words_of_a_kind_and_no_subject")]
    #[test_case("question", "escalate", SUBJECT, format!("{LEFT_TO_YOU_LEAD} question {LEFT_TO_YOU_TAIL}: {SUBJECT}{REASON_SEPARATOR}{REASON}") ; "an_escalation")]
    fn a_decision_reads_as_what_was_decided_and_why(
        kind: &str,
        action: &str,
        subject: &str,
        expected: String,
    ) {
        assert_eq!(decision_text(kind, action, subject, REASON), expected);
    }

    #[test_case(engagement(0, 0.0, 0.0, 0, 0), format!("0 {CONTINUATIONS_WORD}") ; "nothing_spent")]
    #[test_case(engagement(1, 0.0, 0.0, MS_PER_MINUTE - 1, 1), format!("1 {CONTINUATION_WORD}{BUDGET_SEPARATOR}1 {RETRY_WORD}") ; "one_of_each_and_under_a_minute")]
    #[test_case(engagement(CONTINUATIONS, COST, COST, ELAPSED_MS, 2), format!("{CONTINUATIONS} {CONTINUATIONS_WORD}{BUDGET_SEPARATOR}${COST:.2}{BUDGET_SEPARATOR}${COST:.2} {SUBSCRIPTION_WORD}{BUDGET_SEPARATOR}{} {MINUTES}{BUDGET_SEPARATOR}2 {RETRIES_WORD}", ELAPSED_MS / MS_PER_MINUTE) ; "everything")]
    fn the_spend_summary_names_only_what_was_spent(
        engagement: StoredAutopilotEngagement,
        expected: String,
    ) {
        assert_eq!(spend_summary(&engagement), expected);
    }

    #[test_case(Some(ActionName::Allow), Some(DecisionOutcome::Applied), String::new() ; "applied_has_no_tag")]
    #[test_case(Some(ActionName::Escalate), None, String::new() ; "a_bare_escalation_has_no_tag")]
    #[test_case(Some(ActionName::Allow), Some(DecisionOutcome::HumanFirst { answer: GOAL.into() }), format!("{REASON_SEPARATOR}{HUMAN_FIRST_TAG}") ; "human_first")]
    #[test_case(Some(ActionName::Escalate), Some(DecisionOutcome::Answered { answer: GOAL.into() }), format!("{REASON_SEPARATOR}{ANSWERED_TAG}: {GOAL}") ; "answered")]
    fn a_decision_title_tags_what_became_of_it(
        action: Option<ActionName>,
        outcome: Option<DecisionOutcome>,
        tag: String,
    ) {
        let decision = stored_decision(action, outcome);
        let line = decision_text(
            &decision.kind,
            decision.action.as_deref().unwrap_or_default(),
            SUBJECT,
            REASON,
        );

        assert_eq!(decision_title(&decision, SUBJECT), format!("{line}{tag}"));
    }

    #[test]
    fn a_stood_down_title_names_the_kind_and_who_took_it() {
        let decision = stored_decision(None, Some(DecisionOutcome::TakenOver));

        assert_eq!(
            decision_title(&decision, SUBJECT),
            format!(
                "{}: {SUBJECT}{REASON_SEPARATOR}{TAKEN_OVER_TAG}",
                DecisionKind::Permission.name()
            )
        );
    }

    #[test]
    fn the_details_say_what_autopilot_said_what_happened_and_who_paid() {
        let decision = StoredAutopilotDecision {
            payload: Some(DecisionPayload::Answers(vec![
                vec![GOAL.into(), SUBJECT.into()],
                Vec::new(),
            ])),
            agent: Some(SUBAGENT.into()),
            model: Some(BOUND_MODEL.into()),
            cost: Some(COST),
            ..stored_decision(Some(ActionName::Answer), Some(DecisionOutcome::Applied))
        };

        assert_eq!(
            decision_details(&decision),
            [
                format!("{ANSWER_LABEL} 1: {GOAL}{LABEL_SEPARATOR}{SUBJECT}"),
                format!("{ANSWER_LABEL} 2: {NOTHING_PICKED}"),
                format!("{OUTCOME_LABEL}: {APPLIED_OUTCOME}"),
                format!("{AGENT_LABEL}: {SUBAGENT}"),
                format!("{DELEGATE_LABEL}: {BOUND_MODEL}{REASON_SEPARATOR}${COST:.3}"),
            ]
        );
    }

    #[test_case(SUBJECT, markdown_code_span(SUBJECT) ; "a_subject_is_quoted")]
    #[test_case("", String::new() ; "no_subject_stays_empty")]
    fn a_decision_row_quotes_its_subject(subject: &str, quoted: String) {
        let decision = StoredAutopilotDecision {
            subject: subject.to_owned(),
            ..stored_decision(Some(ActionName::Allow), None)
        };

        assert_eq!(
            decision_body(&decision).lines().next(),
            Some(decision_title(&decision, &quoted).as_str())
        );
    }

    #[test]
    fn a_decision_notice_opens_to_its_details_and_is_redrawn_by_seq() {
        let decided = AutopilotEvent::Decided(Box::new(decision()));
        let settled = StoredAutopilotDecision {
            outcome: Some(DecisionOutcome::TakenOver),
            ..decision().into()
        };

        let notice = autopilot_notice(&decided).expect("a decision draws a row");

        assert_eq!(
            (notice.kind, notice.seq, notice.observation),
            (NoticeKind::AutopilotDecision, Some(u64::from(SEQ)), true)
        );
        assert_eq!(notice.slot, decision_notice(&settled).slot);
    }

    #[test_case(AutopilotEvent::Engaged { engagement: 1, goal: None }, ENGAGED_ROW ; "engaged")]
    #[test_case(AutopilotEvent::Retrying { attempt: 2, limit: 5, delay_ms: 3_000, error: ERROR.into() }, RETRYING_TEXT ; "retrying")]
    #[test_case(AutopilotEvent::Ended { reason: AutopilotEnd::Stopped { by: AutopilotStopper::Command }, engagement: 1, spend: EngagementSpend { continuations: CONTINUATIONS, cost_usd: COST, subscription_cost_usd: 0.0, elapsed_ms: ELAPSED_MS, retries: 0 } }, ENDED_TEXT ; "ended")]
    fn an_engagement_event_draws_an_autopilot_row(event: AutopilotEvent, text: &str) {
        let notice = autopilot_notice(&event).expect("the event draws a row");

        assert_eq!(
            (notice.kind, notice.tone, notice.text.as_str()),
            (NoticeKind::Autopilot, NoticeTone::Autopilot, text)
        );
    }

    #[test_case(AutopilotEvent::Settled { seq: SEQ, outcome: DecisionOutcome::Applied } ; "settled")]
    #[test_case(AutopilotEvent::ImplementPlan { seq: SEQ } ; "implement_plan")]
    fn an_event_without_a_row_draws_none(event: AutopilotEvent) {
        assert_eq!(autopilot_notice(&event), None);
    }
}
