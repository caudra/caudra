//! Asks the engine whether a skill draft the learner or a dream proposes
//! holds a reusable procedure, worth a skill a later session loads when the
//! same task comes back, rather than a fact, a one-off fix or a status.

use caudra_decision::Answer;
use serde_json::json;

use super::question_tool_nudge::excerpt;
use super::{
    DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions, questions,
    redact_decision_text,
};

pub(crate) const QUESTION: &str = "skill_candidate";
const NAME_BYTES: usize = 80;
const NAME_HEAD_BYTES: usize = 60;
const DESCRIPTION_BYTES: usize = 240;
const DESCRIPTION_HEAD_BYTES: usize = 160;
const CONTENT_BYTES: usize = 1_100;
const CONTENT_HEAD_BYTES: usize = 800;

/// A draft as the engine reads it: its name, when to use it, its steps, and
/// how many sessions saw it work.
#[derive(Debug, Clone, Copy)]
pub struct Procedure<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub content: &'a str,
    pub sessions: usize,
}

impl Decisions {
    /// The probability that `procedure` is worth a skill, `None` when the
    /// feature is off or the engine gave no usable answer.
    pub async fn skill_candidate(
        &self,
        procedure: Procedure<'_>,
        context: &DecisionContext,
    ) -> Option<f64> {
        let state = state(procedure)?;
        let outcome = self
            .evaluate(
                DecisionFeature::SkillCandidate,
                state.value(),
                questions::SKILL_CANDIDATE.as_ref()?,
                context,
            )
            .await?;
        probability(&outcome)
    }
}

pub(crate) fn state(procedure: Procedure<'_>) -> Option<DecisionState> {
    if procedure.content.trim().is_empty() {
        return None;
    }
    let text = |text: &str, bytes, head| excerpt(&redact_decision_text(text), bytes, head);
    DecisionState::new(&json!({
        "procedure": {
            "name": text(procedure.name, NAME_BYTES, NAME_HEAD_BYTES),
            "description": text(procedure.description, DESCRIPTION_BYTES, DESCRIPTION_HEAD_BYTES),
            "steps": text(procedure.content, CONTENT_BYTES, CONTENT_HEAD_BYTES),
            "sessions": procedure.sessions,
        }
    }))
    .ok()
}

pub(crate) fn probability(outcome: &DecisionOutcome) -> Option<f64> {
    match outcome.result.as_ref().ok()?.answers.get(QUESTION)? {
        Answer::Noul(answer) => answer.noul.is_finite().then_some(answer.noul),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decisions::state::MAX_STATE_BYTES;

    const NAME: &str = "release";
    const DESCRIPTION: &str = "Cut a release";
    const STEPS: &str = "1. Bump the version.\n2. Tag.\n3. Publish.";
    const SECRET: &str = "never-send-this-value";
    const SESSIONS: usize = 3;

    fn procedure(content: &str) -> Procedure<'_> {
        Procedure {
            name: NAME,
            description: DESCRIPTION,
            content,
            sessions: SESSIONS,
        }
    }

    #[test]
    fn an_empty_draft_is_not_sent() {
        assert!(state(procedure("\n ")).is_none());
    }

    #[test]
    fn a_long_draft_is_redacted_and_kept_within_the_state_limit() {
        let content = format!("{STEPS} TOKEN={}", SECRET.repeat(MAX_STATE_BYTES));
        let state = state(procedure(&content)).unwrap();
        let encoded = state.value().to_string();

        assert!(encoded.len() <= MAX_STATE_BYTES);
        assert!(!encoded.contains(SECRET));
        assert_eq!(state.value()["procedure"]["sessions"], SESSIONS);
    }
}
