//! The rows a goal's checks and stops draw.

use std::time::Duration;

use caudra_storage::goal_log::{GoalEvaluationOutcome, StoredGoalEvaluation};

use super::format::format_elapsed;
use super::{NoticeKind, NoticeTone, SessionNotice};
use crate::{AgentEvent, GoalVerdict};

pub const GOAL_DEFERRED_ROW: &str =
    "Goal evaluation deferred until outstanding work, result delivery, and queued input settle.";
const ACHIEVED_LABEL: &str = "Goal achieved";
const NOT_ACHIEVED_LABEL: &str = "Goal could not be achieved";

/// The row an applied not-met verdict draws.
pub fn not_met_row(evaluation: u32, reason: &str) -> String {
    format!("Goal not yet met (#{evaluation}): {reason}")
}

/// The row a failed check draws while its goal stays active.
pub fn evaluation_failed_row(evaluation: u32, message: &str) -> String {
    format!("Goal evaluation #{evaluation} failed; the goal remains active: {message}")
}

/// The row a goal's end by verdict draws, and the tone it draws in.
pub fn finished_row(verdict: GoalVerdict, reason: &str) -> (NoticeTone, String) {
    let (tone, label) = match verdict {
        GoalVerdict::Met => (NoticeTone::Success, ACHIEVED_LABEL),
        GoalVerdict::Impossible | GoalVerdict::NotMet => (NoticeTone::Error, NOT_ACHIEVED_LABEL),
    };
    (tone, format!("{label}: {reason}"))
}

/// The row a goal the run cleared after it failed draws.
pub fn cleared_after_error_row(condition: &str, message: &str) -> String {
    format!("Goal cleared after an unrecoverable error: {condition} ({message})")
}

fn loop_cap_row(evaluations: u32, continuations: u32, limit: u32) -> String {
    format!(
        "Goal remains active after {continuations} automatic continuations in this run ({evaluations} total evaluations); the session limit is {limit}. Send another message to resume."
    )
}

fn stalled_row(evaluations: u32, turns: u32) -> String {
    format!(
        "Goal remains active, but its last {turns} turns made no progress ({evaluations} total evaluations), so the run stopped. Send another message to resume."
    )
}

fn waiting_row(evaluations: u32, attempt: u32, limit: u32, delay_ms: u64) -> String {
    format!(
        "Goal waits on a change outside the session ({evaluations} total evaluations); checking again in {} (wait {attempt}/{limit}). Send a message to go on sooner.",
        format_elapsed(Duration::from_millis(delay_ms).as_secs())
    )
}

fn turn_limit_row(evaluations: u32) -> String {
    format!(
        "Goal remains active after {evaluations} evaluations; the agent turn limit was reached. Send another message to resume."
    )
}

/// The evaluator's own verdict as the log stores it.
pub fn stored_verdict(evaluation: &StoredGoalEvaluation) -> Option<GoalVerdict> {
    [
        GoalVerdict::Met,
        GoalVerdict::NotMet,
        GoalVerdict::Impossible,
    ]
    .into_iter()
    .find(|verdict| evaluation.verdict.as_deref() == Some(verdict.to_string().as_str()))
}

fn evaluation_notice(kind: NoticeKind, seq: u64, tone: NoticeTone, text: String) -> SessionNotice {
    SessionNotice {
        seq: Some(seq),
        ..SessionNotice::new(kind, tone, text)
    }
}

pub(super) fn cleared_notice(condition: &str, message: &str) -> SessionNotice {
    SessionNotice::new(
        NoticeKind::GoalCleared,
        NoticeTone::Error,
        cleared_after_error_row(condition, message),
    )
}

/// The row a goal event draws: a verdict that took effect and did not end the goal, a check that
/// failed and stood, the end, and each reason the goal stays active without a run. Checks that
/// started, were skipped or did not stand draw none.
pub(super) fn goal_notice(event: &AgentEvent) -> Option<SessionNotice> {
    let notice = match event {
        AgentEvent::GoalEvaluation {
            seq,
            verdict: GoalVerdict::NotMet,
            reason,
            evaluation,
            applied: true,
            ..
        } => evaluation_notice(
            NoticeKind::GoalEvaluation,
            *seq,
            NoticeTone::Info,
            not_met_row(*evaluation, reason),
        ),
        AgentEvent::GoalFinished { result, .. } => {
            let (tone, text) = finished_row(result.verdict, &result.reason);
            SessionNotice::new(NoticeKind::GoalFinished, tone, text)
        }
        AgentEvent::GoalDeferred { .. } => SessionNotice::new(
            NoticeKind::GoalDeferred,
            NoticeTone::Info,
            GOAL_DEFERRED_ROW.to_owned(),
        ),
        AgentEvent::GoalLoopCap {
            evaluations,
            continuations,
            limit,
            ..
        } => SessionNotice::new(
            NoticeKind::GoalLoopCap,
            NoticeTone::Warning,
            loop_cap_row(*evaluations, *continuations, *limit),
        ),
        AgentEvent::GoalStalled {
            evaluations, turns, ..
        } => SessionNotice::new(
            NoticeKind::GoalStalled,
            NoticeTone::Warning,
            stalled_row(*evaluations, *turns),
        ),
        AgentEvent::GoalWaiting {
            evaluations,
            attempt,
            limit,
            delay_ms,
        } => SessionNotice::new(
            NoticeKind::GoalWaiting,
            NoticeTone::Info,
            waiting_row(*evaluations, *attempt, *limit, *delay_ms),
        ),
        AgentEvent::GoalTurnLimit { evaluations } => SessionNotice::new(
            NoticeKind::GoalTurnLimit,
            NoticeTone::Error,
            turn_limit_row(*evaluations),
        ),
        AgentEvent::GoalEvaluationFailed {
            seq,
            evaluation,
            message,
            applied: true,
            ..
        } => evaluation_notice(
            NoticeKind::GoalEvaluationFailed,
            *seq,
            NoticeTone::Error,
            evaluation_failed_row(*evaluation, message),
        ),
        AgentEvent::GoalClearedAfterError {
            condition, message, ..
        } => cleared_notice(condition, message),
        _ => return None,
    };
    Some(notice)
}

/// The row a logged check drew when it was made, if any: a verdict that took effect, or a
/// failure that stood.
pub fn stored_evaluation_notice(evaluation: &StoredGoalEvaluation) -> Option<SessionNotice> {
    let not_met = || {
        evaluation_notice(
            NoticeKind::GoalEvaluation,
            evaluation.seq,
            NoticeTone::Info,
            not_met_row(evaluation.evaluation, &evaluation.reason),
        )
    };
    match &evaluation.outcome {
        GoalEvaluationOutcome::Reconsidered => Some(not_met()),
        GoalEvaluationOutcome::Applied => match stored_verdict(evaluation)? {
            GoalVerdict::NotMet => Some(not_met()),
            verdict => {
                let (tone, text) = finished_row(verdict, &evaluation.reason);
                Some(evaluation_notice(
                    NoticeKind::GoalFinished,
                    evaluation.seq,
                    tone,
                    text,
                ))
            }
        },
        GoalEvaluationOutcome::Failed {
            message,
            applied: true,
        } => Some(evaluation_notice(
            NoticeKind::GoalEvaluationFailed,
            evaluation.seq,
            NoticeTone::Error,
            evaluation_failed_row(evaluation.evaluation, message),
        )),
        GoalEvaluationOutcome::Failed { applied: false, .. }
        | GoalEvaluationOutcome::Deferred
        | GoalEvaluationOutcome::Stale
        | GoalEvaluationOutcome::Skipped { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_providers::{Billing, TokenUsage};
    use test_case::test_case;

    use super::*;
    use crate::GoalResult;

    const REASON: &str = "the suite still fails";
    const MESSAGE: &str = "rate limited";
    const CONDITION: &str = "the tests pass";
    const EVALUATION: u32 = 2;
    const SEQ: u64 = 7;
    const NOT_MET_TEXT: &str = "Goal not yet met (#2): the suite still fails";
    const MET_TEXT: &str = "Goal achieved: the suite still fails";
    const IMPOSSIBLE_TEXT: &str = "Goal could not be achieved: the suite still fails";
    const FAILED_TEXT: &str = "Goal evaluation #2 failed; the goal remains active: rate limited";
    const CLEARED_TEXT: &str =
        "Goal cleared after an unrecoverable error: the tests pass (rate limited)";
    const LOOP_CAP_TEXT: &str = "Goal remains active after 3 automatic continuations in this run (4 total evaluations); the session limit is 5. Send another message to resume.";
    const STALLED_TEXT: &str = "Goal remains active, but its last 3 turns made no progress (4 total evaluations), so the run stopped. Send another message to resume.";
    const WAITING_TEXT: &str = "Goal waits on a change outside the session (4 total evaluations); checking again in 1m30s (wait 1/3). Send a message to go on sooner.";
    const TURN_LIMIT_TEXT: &str = "Goal remains active after 4 evaluations; the agent turn limit was reached. Send another message to resume.";

    fn evaluated(verdict: GoalVerdict, applied: bool) -> AgentEvent {
        AgentEvent::GoalEvaluation {
            seq: SEQ,
            goal: 1,
            started_at_ms: 0,
            at_ms: 0,
            verdict,
            reason: REASON.into(),
            evaluation: EVALUATION,
            applied,
            outcome: GoalEvaluationOutcome::Applied,
            usage: TokenUsage::default(),
            cost: None,
            billing: Billing::Api,
            provider_account: None,
            model: String::new(),
        }
    }

    fn failed(applied: bool) -> AgentEvent {
        AgentEvent::GoalEvaluationFailed {
            seq: SEQ,
            goal: 1,
            started_at_ms: 0,
            at_ms: 0,
            evaluation: EVALUATION,
            message: MESSAGE.into(),
            applied,
            usage: TokenUsage::default(),
            cost: None,
            billing: Billing::Api,
            provider_account: None,
            model: String::new(),
        }
    }

    fn finished(verdict: GoalVerdict) -> AgentEvent {
        AgentEvent::GoalFinished {
            result: GoalResult {
                goal: 1,
                set_at_ms: 0,
                condition: Arc::from(CONDITION),
                verdict,
                reason: Arc::from(REASON),
                evaluations: EVALUATION,
                duration: Duration::ZERO,
                usage: TokenUsage::default(),
                cost: None,
                subscription_cost: None,
            },
            autopilot_owned: false,
        }
    }

    #[test_case(evaluated(GoalVerdict::NotMet, true), NoticeKind::GoalEvaluation, NoticeTone::Info, NOT_MET_TEXT, Some(SEQ) ; "applied_not_met")]
    #[test_case(failed(true), NoticeKind::GoalEvaluationFailed, NoticeTone::Error, FAILED_TEXT, Some(SEQ) ; "applied_failure")]
    #[test_case(finished(GoalVerdict::Met), NoticeKind::GoalFinished, NoticeTone::Success, MET_TEXT, None ; "met")]
    #[test_case(finished(GoalVerdict::Impossible), NoticeKind::GoalFinished, NoticeTone::Error, IMPOSSIBLE_TEXT, None ; "impossible")]
    #[test_case(AgentEvent::GoalDeferred { active_background_tasks: 1 }, NoticeKind::GoalDeferred, NoticeTone::Info, GOAL_DEFERRED_ROW, None ; "deferred")]
    #[test_case(AgentEvent::GoalLoopCap { evaluations: 4, continuations: 3, limit: 5, autopilot_owned: false }, NoticeKind::GoalLoopCap, NoticeTone::Warning, LOOP_CAP_TEXT, None ; "loop_cap")]
    #[test_case(AgentEvent::GoalStalled { evaluations: 4, turns: 3, autopilot_owned: false }, NoticeKind::GoalStalled, NoticeTone::Warning, STALLED_TEXT, None ; "stalled")]
    #[test_case(AgentEvent::GoalWaiting { evaluations: 4, attempt: 1, limit: 3, delay_ms: 90_000 }, NoticeKind::GoalWaiting, NoticeTone::Info, WAITING_TEXT, None ; "waiting")]
    #[test_case(AgentEvent::GoalTurnLimit { evaluations: 4 }, NoticeKind::GoalTurnLimit, NoticeTone::Error, TURN_LIMIT_TEXT, None ; "turn_limit")]
    #[test_case(AgentEvent::GoalClearedAfterError { condition: CONDITION.into(), message: MESSAGE.into(), autopilot_owned: false }, NoticeKind::GoalCleared, NoticeTone::Error, CLEARED_TEXT, None ; "cleared_after_error")]
    fn a_goal_event_draws_its_notice(
        event: AgentEvent,
        kind: NoticeKind,
        tone: NoticeTone,
        text: &str,
        seq: Option<u64>,
    ) {
        let notice = goal_notice(&event).expect("the event draws a row");

        assert_eq!(
            (notice.kind, notice.tone, notice.text.as_str(), notice.seq),
            (kind, tone, text, seq)
        );
    }

    #[test_case(evaluated(GoalVerdict::NotMet, false) ; "unapplied_not_met")]
    #[test_case(evaluated(GoalVerdict::Met, true) ; "met_waits_for_the_finish")]
    #[test_case(failed(false) ; "a_failure_that_did_not_stand")]
    #[test_case(AgentEvent::GoalEvaluating { evaluation: EVALUATION } ; "evaluating")]
    fn a_goal_event_without_a_row_draws_none(event: AgentEvent) {
        assert_eq!(goal_notice(&event), None);
    }

    fn stored(
        verdict: Option<GoalVerdict>,
        outcome: GoalEvaluationOutcome,
    ) -> StoredGoalEvaluation {
        StoredGoalEvaluation {
            seq: SEQ,
            goal: 1,
            evaluation: EVALUATION,
            started_at_ms: 0,
            at_ms: 0,
            history_len: 0,
            verdict: verdict.map(|verdict| verdict.to_string()),
            reason: REASON.into(),
            outcome,
            model: None,
            usage: None,
            cost: None,
        }
    }

    #[test_case(Some(GoalVerdict::NotMet), GoalEvaluationOutcome::Applied, Some(NOT_MET_TEXT) ; "not_met")]
    #[test_case(Some(GoalVerdict::Impossible), GoalEvaluationOutcome::Reconsidered, Some(NOT_MET_TEXT) ; "reconsidered_reads_not_met")]
    #[test_case(Some(GoalVerdict::Met), GoalEvaluationOutcome::Applied, Some(MET_TEXT) ; "met")]
    #[test_case(Some(GoalVerdict::Impossible), GoalEvaluationOutcome::Applied, Some(IMPOSSIBLE_TEXT) ; "impossible")]
    #[test_case(None, GoalEvaluationOutcome::Failed { message: MESSAGE.into(), applied: true }, Some(FAILED_TEXT) ; "a_failure_that_stood")]
    #[test_case(None, GoalEvaluationOutcome::Failed { message: MESSAGE.into(), applied: false }, None ; "a_failure_that_did_not")]
    #[test_case(Some(GoalVerdict::Met), GoalEvaluationOutcome::Stale, None ; "stale")]
    #[test_case(Some(GoalVerdict::Met), GoalEvaluationOutcome::Deferred, None ; "deferred")]
    #[test_case(None, GoalEvaluationOutcome::Skipped { pass_probability: 0.1 }, None ; "skipped")]
    fn a_check_redraws_the_row_it_drew(
        verdict: Option<GoalVerdict>,
        outcome: GoalEvaluationOutcome,
        text: Option<&str>,
    ) {
        let notice = stored_evaluation_notice(&stored(verdict, outcome));

        assert_eq!(
            notice
                .as_ref()
                .map(|notice| (notice.text.as_str(), notice.seq)),
            text.map(|text| (text, Some(SEQ)))
        );
    }
}
