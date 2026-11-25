//! Asks the engine where a memory note belongs: the project, this machine
//! only, or one of the global collections the project sees. Advice for
//! `/memory`, where only the user moves a note.

use caudra_config::decisions::FeatureMode;
use caudra_decision::{Answer, QuestionSet};
use caudra_storage::memory_collections::Collection;
use serde_json::json;

use super::question_tool_nudge::excerpt;
use super::questions::MEMORY_SCOPE;
use super::{
    DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions,
    redact_decision_text,
};

pub(crate) const QUESTION: &str = "note_scope";
const PROJECT_KEY: &str = "project";
const MACHINE_KEY: &str = "machine";
const COLLECTION_PREFIX: &str = "collection:";
const COLLECTION_SLOT: &str = "{collection}";
const COLLECTION_WHAT: &str = "The user's global collection `{collection}`: a habit, preference or practice of the user that holds in every project the collection covers, not only this one.";
const NAME_BYTES: usize = 160;
const NAME_HEAD_BYTES: usize = 80;
const TEXT_BYTES: usize = 1_600;
const TEXT_HEAD_BYTES: usize = 800;

/// Where a note lives, or could.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteScope {
    Project,
    /// This project on this machine only: `AGENTS.local.md`, never a note.
    Machine,
    Collection(Collection),
}

impl NoteScope {
    fn key(&self) -> String {
        match self {
            Self::Project => PROJECT_KEY.to_owned(),
            Self::Machine => MACHINE_KEY.to_owned(),
            Self::Collection(collection) => format!("{COLLECTION_PREFIX}{collection}"),
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            PROJECT_KEY => Some(Self::Project),
            MACHINE_KEY => Some(Self::Machine),
            _ => Collection::new(key.strip_prefix(COLLECTION_PREFIX)?)
                .ok()
                .map(Self::Collection),
        }
    }
}

/// The note the engine judges, and where it lives now.
pub struct ScopedNote<'a> {
    /// The project's directory name, never its path.
    pub project: &'a str,
    pub current: &'a NoteScope,
    pub name: &'a str,
    pub text: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScopeAdvice {
    pub scope: NoteScope,
    pub confidence: f64,
}

/// Where the engine would keep `note`, at `routing_confidence` or above.
/// `None` unless the feature advises, and on a failure.
pub async fn advise(
    decisions: &Decisions,
    note: &ScopedNote<'_>,
    collections: &[Collection],
    context: &DecisionContext,
) -> Option<ScopeAdvice> {
    let feature = DecisionFeature::MemoryScope;
    let questions = questions(collections)?;
    let state = state(note)?;
    let outcome = decisions
        .evaluate(feature.clone(), state.value(), &questions, context)
        .await?;
    let advice = advice(&outcome, decisions.config().thresholds.routing_confidence);
    advice.filter(|_| *decisions.mode(&feature) == FeatureMode::Advise)
}

/// The built-in choices plus one per collection.
pub(crate) fn questions(collections: &[Collection]) -> Option<QuestionSet> {
    let base = MEMORY_SCOPE.as_ref()?;
    let mut questions = base.questions().clone();
    let criteria = questions
        .get_mut(QUESTION)?
        .criteria
        .as_mut()?
        .as_object_mut()?;
    for collection in collections {
        criteria.insert(
            NoteScope::Collection(collection.clone()).key(),
            json!({ "what": COLLECTION_WHAT.replace(COLLECTION_SLOT, collection.as_str()) }),
        );
    }
    QuestionSet::new(base.id(), questions).ok()
}

/// The request state, `None` for a note with no text.
pub(crate) fn state(note: &ScopedNote<'_>) -> Option<DecisionState> {
    if note.text.trim().is_empty() {
        return None;
    }
    DecisionState::new(&json!({
        "project": note.project,
        "current": note.current.key(),
        "note": {
            "name": excerpt(&redact_decision_text(note.name), NAME_BYTES, NAME_HEAD_BYTES),
            "text": excerpt(&redact_decision_text(note.text), TEXT_BYTES, TEXT_HEAD_BYTES),
        },
    }))
    .ok()
}

/// The answer's choice, when the engine is at least `threshold` sure of it.
pub(crate) fn advice(outcome: &DecisionOutcome, threshold: f64) -> Option<ScopeAdvice> {
    let response = outcome.result.as_ref().ok()?;
    let Answer::Choice(answer) = response.answers.get(QUESTION)? else {
        return None;
    };
    if answer.confidence < threshold {
        return None;
    }
    Some(ScopeAdvice {
        scope: NoteScope::from_key(&answer.choice)?,
        confidence: answer.confidence,
    })
}

#[cfg(test)]
mod tests {
    use caudra_decision::QuestionType;
    use test_case::test_case;

    use super::*;
    use crate::decisions::state::MAX_STATE_BYTES;

    const WORK: &str = "work";
    const PROJECT: &str = "caudra";
    const NAME: &str = "release-tags.md";
    const TEXT: &str = "# Release tags\nSign release tags with the team key.";
    const SECRET: &str = "never-send-this-value";
    const THRESHOLD: f64 = 0.8;

    fn work() -> Collection {
        Collection::new(WORK).unwrap()
    }

    #[test]
    fn every_visible_collection_is_a_choice() {
        let questions = questions(&[work()]).unwrap();
        questions
            .validate_required(&[(QUESTION, QuestionType::Choice)])
            .unwrap();
        let choices = questions.questions()[QUESTION]
            .criteria
            .as_ref()
            .unwrap()
            .as_object()
            .unwrap();
        let mut keys: Vec<_> = choices.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["collection:work", MACHINE_KEY, PROJECT_KEY]);
    }

    #[test_case(NoteScope::Project ; "project")]
    #[test_case(NoteScope::Machine ; "machine")]
    #[test_case(NoteScope::Collection(work()) ; "collection")]
    fn a_scope_reads_back_from_its_key(scope: NoteScope) {
        assert_eq!(NoteScope::from_key(&scope.key()), Some(scope));
    }

    #[test_case("collection:../up" ; "invalid_collection")]
    #[test_case("elsewhere" ; "unknown")]
    fn an_unknown_key_names_no_scope(key: &str) {
        assert_eq!(NoteScope::from_key(key), None);
    }

    #[test_case(0.9, Some(NoteScope::Collection(work())) ; "sure")]
    #[test_case(0.5, None ; "unsure")]
    fn advice_needs_the_threshold(confidence: f64, expected: Option<NoteScope>) {
        let choice = NoteScope::Collection(work()).key();
        let outcome = DecisionOutcome {
            result: Ok(serde_json::from_value(json!({
                "model": "test",
                "answers": {QUESTION: {
                    "type": "choice",
                    "choice": &choice,
                    "confidence": confidence,
                    "probabilities": {choice.as_str(): confidence},
                }},
                "usage": {"input_tokens": 0, "output_tokens": 0},
            }))
            .unwrap()),
            latency_ms: 0,
            receipt: None,
            newly_failing: false,
        };
        let advised = advice(&outcome, THRESHOLD).map(|advice| advice.scope);
        assert_eq!(advised, expected);
    }

    #[test]
    fn a_note_without_text_is_never_sent() {
        let note = ScopedNote {
            project: PROJECT,
            current: &NoteScope::Project,
            name: NAME,
            text: " \n",
        };
        assert!(state(&note).is_none());
    }

    #[test]
    fn long_text_is_redacted_and_kept_within_the_state_limit() {
        let text = format!("{TEXT} TOKEN={}", SECRET.repeat(MAX_STATE_BYTES));
        let note = ScopedNote {
            project: PROJECT,
            current: &NoteScope::Collection(work()),
            name: NAME,
            text: &text,
        };
        let state = state(&note).unwrap();
        let encoded = state.value().to_string();

        assert!(encoded.len() <= MAX_STATE_BYTES);
        assert!(!encoded.contains(SECRET));
        assert_eq!(state.value()["current"], "collection:work");
        assert!(
            state.value()["note"]["text"]
                .as_str()
                .unwrap()
                .starts_with(TEXT)
        );
    }
}
