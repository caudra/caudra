//! The judgements a dream's worklist asks the engine for: whether a note
//! records something that goes stale on its own, whether a later history
//! item confirms or contradicts it, and how two notes it rereads together
//! relate.

use caudra_decision::Answer;
#[cfg(test)]
use caudra_decision::QuestionSet;
use serde_json::json;

use super::question_tool_nudge::excerpt;
use super::questions::{MEMORY_DUPLICATES, MEMORY_STILL_TRUE, MEMORY_VOLATILITY};
use super::{
    DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions,
    redact_decision_text,
};

pub(crate) const VOLATILE: &str = "volatile";
pub(crate) const STILL_TRUE: &str = "still_true";
pub(crate) const RELATION: &str = "relation";
const NAME_BYTES: usize = 160;
const NAME_HEAD_BYTES: usize = 80;
const TEXT_BYTES: usize = 1_400;
const TEXT_HEAD_BYTES: usize = 900;
/// Each of two notes in one state gets half the room.
const PAIR_TEXT_BYTES: usize = 900;
const PAIR_TEXT_HEAD_BYTES: usize = 600;

/// A note as the engine reads it.
#[derive(Debug, Clone, Copy)]
pub struct NoteText<'a> {
    pub name: &'a str,
    pub text: &'a str,
}

/// What a later history item says of a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bearing {
    Confirms,
    Contradicts,
    Unrelated,
}

impl Bearing {
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "confirms" => Some(Self::Confirms),
            "contradicts" => Some(Self::Contradicts),
            "unrelated" => Some(Self::Unrelated),
            _ => None,
        }
    }
}

/// How a newer note relates to an older one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Duplicate,
    Supersedes,
    Refines,
    Unrelated,
}

impl Relation {
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "duplicate" => Some(Self::Duplicate),
            "supersedes" => Some(Self::Supersedes),
            "refines" => Some(Self::Refines),
            "unrelated" => Some(Self::Unrelated),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duplicate => "duplicate",
            Self::Supersedes => "supersedes",
            Self::Refines => "refines",
            Self::Unrelated => "unrelated",
        }
    }
}

impl Decisions {
    /// The probability that `note` goes stale on its own, `None` when the
    /// feature is off or the engine gave no usable answer.
    pub async fn memory_volatility(
        &self,
        note: NoteText<'_>,
        context: &DecisionContext,
    ) -> Option<f64> {
        let state = volatility_state(note)?;
        let outcome = self
            .evaluate(
                DecisionFeature::MemoryVolatility,
                state.value(),
                MEMORY_VOLATILITY.as_ref()?,
                context,
            )
            .await?;
        volatility(&outcome)
    }

    /// What `later` says of `note`, at `routing_confidence` or above.
    pub async fn memory_still_true(
        &self,
        note: NoteText<'_>,
        later: &str,
        context: &DecisionContext,
    ) -> Option<Bearing> {
        let state = still_true_state(note, later)?;
        let outcome = self
            .evaluate(
                DecisionFeature::MemoryStillTrue,
                state.value(),
                MEMORY_STILL_TRUE.as_ref()?,
                context,
            )
            .await?;
        bearing(&outcome, self.config().thresholds.routing_confidence)
    }

    /// How `newer` relates to `older`, at `routing_confidence` or above.
    pub async fn memory_relation(
        &self,
        older: NoteText<'_>,
        newer: NoteText<'_>,
        context: &DecisionContext,
    ) -> Option<Relation> {
        let state = relation_state(older, newer)?;
        let outcome = self
            .evaluate(
                DecisionFeature::MemoryDuplicates,
                state.value(),
                MEMORY_DUPLICATES.as_ref()?,
                context,
            )
            .await?;
        relation(&outcome, self.config().thresholds.routing_confidence)
    }
}

fn note_value(note: NoteText<'_>, bytes: usize, head: usize) -> serde_json::Value {
    json!({
        "name": excerpt(&redact_decision_text(note.name), NAME_BYTES, NAME_HEAD_BYTES),
        "text": excerpt(&redact_decision_text(note.text), bytes, head),
    })
}

fn has_text(texts: &[&str]) -> bool {
    texts.iter().all(|text| !text.trim().is_empty())
}

pub(crate) fn volatility_state(note: NoteText<'_>) -> Option<DecisionState> {
    has_text(&[note.text]).then_some(())?;
    DecisionState::new(&json!({ "note": note_value(note, TEXT_BYTES, TEXT_HEAD_BYTES) })).ok()
}

pub(crate) fn still_true_state(note: NoteText<'_>, later: &str) -> Option<DecisionState> {
    has_text(&[note.text, later]).then_some(())?;
    DecisionState::new(&json!({
        "note": note_value(note, PAIR_TEXT_BYTES, PAIR_TEXT_HEAD_BYTES),
        "later": excerpt(&redact_decision_text(later), PAIR_TEXT_BYTES, PAIR_TEXT_HEAD_BYTES),
    }))
    .ok()
}

pub(crate) fn relation_state(older: NoteText<'_>, newer: NoteText<'_>) -> Option<DecisionState> {
    has_text(&[older.text, newer.text]).then_some(())?;
    DecisionState::new(&json!({
        "older": note_value(older, PAIR_TEXT_BYTES, PAIR_TEXT_HEAD_BYTES),
        "newer": note_value(newer, PAIR_TEXT_BYTES, PAIR_TEXT_HEAD_BYTES),
    }))
    .ok()
}

pub(crate) fn volatility(outcome: &DecisionOutcome) -> Option<f64> {
    match outcome.result.as_ref().ok()?.answers.get(VOLATILE)? {
        Answer::Noul(answer) => answer.noul.is_finite().then_some(answer.noul),
        _ => None,
    }
}

fn choice(outcome: &DecisionOutcome, question: &str, threshold: f64) -> Option<String> {
    let Answer::Choice(answer) = outcome.result.as_ref().ok()?.answers.get(question)? else {
        return None;
    };
    (answer.confidence >= threshold).then(|| answer.choice.clone())
}

pub(crate) fn bearing(outcome: &DecisionOutcome, threshold: f64) -> Option<Bearing> {
    Bearing::from_key(&choice(outcome, STILL_TRUE, threshold)?)
}

pub(crate) fn relation(outcome: &DecisionOutcome, threshold: f64) -> Option<Relation> {
    Relation::from_key(&choice(outcome, RELATION, threshold)?)
}

/// Every choice a question set offers, for the eval fixtures to check.
#[cfg(test)]
pub(crate) fn choices(set: &QuestionSet, question: &str) -> Vec<String> {
    set.questions()[question]
        .criteria
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .map(|criteria| criteria.keys().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::decisions::state::MAX_STATE_BYTES;

    const NAME: &str = "wip.md";
    const TEXT: &str = "# WIP\nCommit 4f2a9c1 is not pushed yet.";
    const SECRET: &str = "never-send-this-value";
    const THRESHOLD: f64 = 0.8;

    fn note(text: &str) -> NoteText<'_> {
        NoteText { name: NAME, text }
    }

    fn outcome(question: &str, choice: &str, confidence: f64) -> DecisionOutcome {
        DecisionOutcome {
            result: Ok(serde_json::from_value(json!({
                "model": "test",
                "answers": {question: {
                    "type": "choice",
                    "choice": choice,
                    "confidence": confidence,
                    "probabilities": {choice: confidence},
                }},
                "usage": {"input_tokens": 0, "output_tokens": 0},
            }))
            .unwrap()),
            latency_ms: 0,
            receipt: None,
            newly_failing: false,
        }
    }

    #[test]
    fn a_long_pair_is_redacted_and_kept_within_the_state_limit() {
        let text = format!("{TEXT} TOKEN={}", SECRET.repeat(MAX_STATE_BYTES));
        for state in [
            volatility_state(note(&text)).unwrap(),
            still_true_state(note(&text), &text).unwrap(),
            relation_state(note(&text), note(&text)).unwrap(),
        ] {
            let encoded = state.value().to_string();
            assert!(encoded.len() <= MAX_STATE_BYTES);
            assert!(!encoded.contains(SECRET));
        }
    }

    #[test]
    fn an_empty_side_is_never_sent() {
        assert!(still_true_state(note(TEXT), " ").is_none());
        assert!(relation_state(note(TEXT), note("\n")).is_none());
    }

    #[test_case("contradicts", 0.9, Some(Bearing::Contradicts) ; "sure")]
    #[test_case("contradicts", 0.5, None ; "unsure")]
    #[test_case("elsewhere", 0.9, None ; "unknown")]
    fn a_bearing_needs_the_threshold(choice: &str, confidence: f64, expected: Option<Bearing>) {
        assert_eq!(
            bearing(&outcome(STILL_TRUE, choice, confidence), THRESHOLD),
            expected
        );
    }

    #[test]
    fn every_relation_reads_back() {
        for relation in [
            Relation::Duplicate,
            Relation::Supersedes,
            Relation::Refines,
            Relation::Unrelated,
        ] {
            assert_eq!(Relation::from_key(relation.as_str()), Some(relation));
        }
        let set = MEMORY_DUPLICATES.as_ref().unwrap();
        assert_eq!(choices(set, RELATION).len(), 4);
    }
}
