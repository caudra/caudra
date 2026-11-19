//! The wording the autopilot panel and cards add to what every autopilot
//! surface shares: the notes a card carries while autopilot decides it or once
//! it left it to the user, the goal line, the engagement's state, and its
//! budget left.

pub(crate) use caudra_agent::notice::autopilot::{
    AGENT_LABEL, BUDGET_SEPARATOR, CONTINUATIONS_WORD, DELEGATE_LABEL, LEFT_TO_YOU_TAG, MINUTES,
    MS_PER_MINUTE, OUTCOME_LABEL, REASON_SEPARATOR, agent_name, decision_title, delegate_spend,
    end_notice, end_reason, is_escalation, kind_words, outcome_sentence, outcome_tag,
    payload_lines,
};
#[cfg(test)]
pub(crate) use caudra_agent::notice::autopilot::{
    ANSWERED_TAG, CANCELLED_TAG, DENIED_UNATTENDED_TAG, ERROR_END, GOAL_MET, HUMAN_FIRST_TAG,
    STOPPED, SUPERSEDED_TAG, TAKEN_OVER_TAG,
};
use caudra_agent::permissions::AutopilotNote;
use caudra_config::AutopilotConfig;
use caudra_storage::autopilot::StoredAutopilot;

const DECIDING_NOTE: &str = "Autopilot is deciding. Press any key to answer yourself.";
const LEFT_TO_YOU_NOTE: &str = "Autopilot left this to you";
const SENTENCE_END: char = '.';
pub(crate) const ENGAGED_STATE: &str = "Engaged";
pub(crate) const DECIDING_STATE: &str = "Deciding";
pub(crate) const WAITING_STATE: &str = "Waiting on you";
const ENDED_STATE: &str = "Ended";
pub(super) const OWNED_GOAL_HEADING: &str = "Goal (autopilot's own)";
pub(super) const GOAL_HEADING: &str = "Goal";
pub(super) const NO_GOAL: &str = "No goal";
const LEFT_SUFFIX: &str = "left";

/// The line a card carries while autopilot decides it or once autopilot
/// handed it back.
pub(crate) fn card_note(note: &AutopilotNote) -> String {
    match note {
        AutopilotNote::Deciding => DECIDING_NOTE.to_owned(),
        AutopilotNote::Escalated { reason } => format!(
            "{LEFT_TO_YOU_NOTE}: {}{SENTENCE_END}",
            reason.trim().trim_end_matches(SENTENCE_END)
        ),
    }
}

/// The goal in one line, saying when autopilot set it.
pub(crate) fn goal_line(goal: Option<&str>, owns_goal: bool) -> String {
    match goal {
        Some(goal) if owns_goal => format!("{OWNED_GOAL_HEADING}: {goal}"),
        Some(goal) => format!("{GOAL_HEADING}: {goal}"),
        None => NO_GOAL.to_owned(),
    }
}

/// The engagement's state in a word or two.
pub(crate) fn state_label(stored: &StoredAutopilot, deciding: bool, escalated: bool) -> String {
    match &stored.last_end {
        Some(end) if !stored.engaged => format!("{ENDED_STATE}: {}", end_reason(end)),
        _ if escalated => WAITING_STATE.to_owned(),
        _ if deciding => DECIDING_STATE.to_owned(),
        _ => ENGAGED_STATE.to_owned(),
    }
}

/// What the engagement may still spend, limit by limit, such as
/// `88 continuations left · $1.50 left · 25 min left`. A limit that is not set
/// has nothing to count down.
pub(crate) fn budget_left(stored: &StoredAutopilot, limits: &AutopilotConfig) -> String {
    let mut left = Vec::new();
    if let Some(max) = limits.max_continuations {
        left.push(format!(
            "{} {CONTINUATIONS_WORD} {LEFT_SUFFIX}",
            max.saturating_sub(stored.continuations)
        ));
    }
    if let Some(max) = limits.max_cost {
        left.push(format!(
            "${:.2} {LEFT_SUFFIX}",
            (max - stored.cost_usd).max(0.0)
        ));
    }
    if let Some(max) = limits.max_minutes {
        left.push(format!(
            "{} {MINUTES} {LEFT_SUFFIX}",
            u64::from(max).saturating_sub(stored.elapsed_ms / MS_PER_MINUTE)
        ));
    }
    left.join(BUDGET_SEPARATOR)
}

#[cfg(test)]
pub(super) mod fixtures {
    use caudra_agent::autopilot::{ActionName, AutopilotDecision, DecisionKind};
    use caudra_storage::autopilot::{AutopilotEnd, StoredAutopilot, StoredAutopilotEngagement};

    use super::MS_PER_MINUTE;

    pub(crate) const SUBJECT: &str = "shell: cargo test";
    pub(crate) const REASON: &str = "the tests need running";
    pub(crate) const CONTINUATIONS: u32 = 12;
    pub(crate) const COST: f64 = 0.5;
    pub(crate) const ELAPSED_MS: u64 = 5 * MS_PER_MINUTE;

    pub(crate) fn stored(engaged: bool, last_end: Option<AutopilotEnd>) -> StoredAutopilot {
        StoredAutopilot {
            engaged,
            engagement: 1,
            owns_goal: true,
            engaged_at_ms: None,
            continuations: CONTINUATIONS,
            cost_usd: COST,
            subscription_cost_usd: 0.0,
            elapsed_ms: ELAPSED_MS,
            retries: 0,
            last_end,
        }
    }

    pub(crate) fn decision() -> AutopilotDecision {
        AutopilotDecision {
            seq: 0,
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

    pub(crate) fn engagement(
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
}

#[cfg(test)]
mod tests {
    use caudra_storage::autopilot::{AutopilotEnd, AutopilotStopper};
    use test_case::test_case;

    use super::fixtures::{CONTINUATIONS, COST, ELAPSED_MS, REASON, stored};
    use super::*;

    const REASON_SENTENCE: &str = "the tests need running.";
    const MAX_CONTINUATIONS: u32 = 100;
    const MAX_COST: f64 = 2.0;
    const MAX_MINUTES: u32 = 30;

    fn limits() -> AutopilotConfig {
        AutopilotConfig {
            max_continuations: Some(MAX_CONTINUATIONS),
            max_cost: Some(MAX_COST),
            max_minutes: Some(MAX_MINUTES),
            ..AutopilotConfig::default()
        }
    }

    #[test_case(stored(true, None), false, false, ENGAGED_STATE ; "engaged")]
    #[test_case(stored(true, None), true, false, DECIDING_STATE ; "deciding")]
    #[test_case(stored(true, None), true, true, WAITING_STATE ; "an_escalation_outranks_deciding")]
    fn the_state_names_what_autopilot_is_doing(
        stored: StoredAutopilot,
        deciding: bool,
        escalated: bool,
        expected: &str,
    ) {
        assert_eq!(state_label(&stored, deciding, escalated), expected);
    }

    #[test]
    fn an_ended_engagement_names_why() {
        let ended = stored(
            false,
            Some(AutopilotEnd::Stopped {
                by: AutopilotStopper::Command,
            }),
        );
        assert_eq!(
            state_label(&ended, false, false),
            format!("{ENDED_STATE}: {STOPPED}")
        );
    }

    #[test]
    fn the_budget_left_counts_down_every_limit() {
        assert_eq!(
            budget_left(&stored(true, None), &limits()),
            [
                format!(
                    "{} {CONTINUATIONS_WORD} {LEFT_SUFFIX}",
                    MAX_CONTINUATIONS - CONTINUATIONS
                ),
                format!("${:.2} {LEFT_SUFFIX}", MAX_COST - COST),
                format!(
                    "{} {MINUTES} {LEFT_SUFFIX}",
                    u64::from(MAX_MINUTES) - ELAPSED_MS / MS_PER_MINUTE
                ),
            ]
            .join(BUDGET_SEPARATOR)
        );
    }

    #[test]
    fn an_uncapped_engagement_has_no_continuations_to_count_down() {
        let uncapped = AutopilotConfig {
            max_continuations: None,
            ..limits()
        };

        assert!(!budget_left(&stored(true, None), &uncapped).contains(CONTINUATIONS_WORD));
    }

    #[test_case(REASON ; "bare")]
    #[test_case(REASON_SENTENCE ; "already_a_sentence")]
    fn the_left_to_you_note_is_one_sentence(reason: &str) {
        let note = AutopilotNote::Escalated {
            reason: reason.into(),
        };
        assert_eq!(
            card_note(&note),
            format!("{LEFT_TO_YOU_NOTE}: {REASON}{SENTENCE_END}")
        );
    }
}
