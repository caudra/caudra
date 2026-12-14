//! Asks the engine which collection a memory note belongs in: the project's
//! own `local` collection or a shared one the session sees, each as its
//! description, `belongs` and `excludes` say, and, for `/memory`, this
//! machine only.
//!
//! Every memory tool write asks. `advise` adds the engine's pick to the
//! receipt when it differs from where the note is written. `enforce` does the
//! same, and refuses the write instead when the collection written to has an
//! `excludes` rule, naming the collection the engine picked. A collection
//! without `excludes`, which `local` is unless someone gives it one, never
//! refuses a write.

use caudra_config::decisions::FeatureMode;
use caudra_decision::{Answer, QuestionSet};
use caudra_storage::decision_log::DecisionEffect;
use caudra_storage::memory_collections::{Collection, LOCAL_COLLECTION};
use serde_json::{Map, Value, json};

use super::question_tool_nudge::excerpt;
use super::questions::MEMORY_PLACEMENT;
use super::{
    DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions,
    redact_decision_text,
};

pub(crate) const QUESTION: &str = "note_placement";
const MACHINE_KEY: &str = "machine";
const COLLECTION_PREFIX: &str = "collection:";
const WHAT_KEY: &str = "what";
const BELONGS_KEY: &str = "belongs";
const EXCLUDES_KEY: &str = "excludes";
const COLLECTION_SLOT: &str = "{collection}";
const SHARED_WHAT: &str = "The user's shared collection `{collection}`, named for its topic: the user's habits, preferences and practices about `{collection}` that hold in every project it reaches, not only this one.";
const LOCAL_MACHINE_SETUP: &str = ", and setup true only on this computer.";
const NAME_BYTES: usize = 160;
const NAME_HEAD_BYTES: usize = 80;
const TEXT_BYTES: usize = 1_600;
const TEXT_HEAD_BYTES: usize = 800;
const RULE_BYTES: usize = 320;
const RULE_HEAD_BYTES: usize = 240;

/// Where a note lives, or could.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    Local,
    /// This project on this machine only: `AGENTS.local.md`, never a note.
    Machine,
    Collection(Collection),
}

impl Placement {
    fn key(&self) -> String {
        match self {
            Self::Local => LOCAL_COLLECTION.to_owned(),
            Self::Machine => MACHINE_KEY.to_owned(),
            Self::Collection(collection) => format!("{COLLECTION_PREFIX}{collection}"),
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            LOCAL_COLLECTION => Some(Self::Local),
            MACHINE_KEY => Some(Self::Machine),
            _ => Collection::new(key.strip_prefix(COLLECTION_PREFIX)?)
                .ok()
                .map(Self::Collection),
        }
    }

    /// How a receipt or a refusal names the place.
    pub fn label(&self) -> String {
        match self {
            Self::Local => format!("collection `{LOCAL_COLLECTION}`"),
            Self::Machine => "this machine's `AGENTS.local.md`".to_owned(),
            Self::Collection(collection) => format!("collection `{collection}`"),
        }
    }
}

/// A collection a note may go to, as its metadata describes it. An empty
/// field says nothing, and an empty description falls back to a built-in one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub placement: Placement,
    pub description: String,
    pub belongs: String,
    pub excludes: String,
}

impl Choice {
    /// A collection known only by where it is.
    #[cfg(test)]
    pub(crate) fn named(placement: Placement) -> Self {
        Self {
            placement,
            description: String::new(),
            belongs: String::new(),
            excludes: String::new(),
        }
    }

    /// Writes what the metadata says over the built-in criterion, if any.
    fn describe(&self, criterion: &mut Map<String, Value>) {
        let what = match &self.placement {
            _ if !self.description.trim().is_empty() => Some(rule(&self.description)),
            Placement::Collection(collection) => {
                Some(SHARED_WHAT.replace(COLLECTION_SLOT, collection.as_str()))
            }
            Placement::Local | Placement::Machine => None,
        };
        if let Some(what) = what {
            criterion.insert(WHAT_KEY.to_owned(), what.into());
        }
        for (key, text) in [(BELONGS_KEY, &self.belongs), (EXCLUDES_KEY, &self.excludes)] {
            if !text.trim().is_empty() {
                criterion.insert(key.to_owned(), rule(text).into());
            }
        }
    }
}

fn rule(text: &str) -> String {
    excerpt(&redact_decision_text(text), RULE_BYTES, RULE_HEAD_BYTES)
}

/// The note the engine judges, and where it lives now.
pub struct PlacedNote<'a> {
    /// The project's directory name, never its path.
    pub project: &'a str,
    pub current: &'a Placement,
    pub name: &'a str,
    pub text: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacementAdvice {
    pub placement: Placement,
    pub confidence: f64,
}

/// What a memory write does about the engine's pick.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Write the note, and say where the engine would keep it.
    Suggest(PlacementAdvice),
    /// Refuse the write: the collection written to excludes the note.
    Refuse(PlacementAdvice),
}

/// Where the engine would keep `note`, at `routing_confidence` or above,
/// with this machine's `AGENTS.local.md` among the choices. For `/memory`,
/// where only the user moves a note. `None` unless the feature advises or
/// enforces, and on a failure.
pub async fn advise(
    decisions: &Decisions,
    note: &PlacedNote<'_>,
    choices: &[Choice],
    context: &DecisionContext,
) -> Option<PlacementAdvice> {
    let feature = DecisionFeature::MemoryPlacement;
    let outcome = ask(decisions, note, choices, true, context).await?;
    let advice = advice(&outcome, decisions.config().thresholds.routing_confidence);
    advice.filter(|_| acts(decisions.mode(&feature)))
}

/// What a write of `note` does about the engine's pick at
/// `routing_confidence` or above. `None` writes it as it is: with only one
/// choice, in shadow, on a failure, when the engine is unsure, and when it
/// picks where the note is written.
pub async fn judge_write(
    decisions: &Decisions,
    note: &PlacedNote<'_>,
    choices: &[Choice],
    context: &DecisionContext,
) -> Option<Verdict> {
    let feature = DecisionFeature::MemoryPlacement;
    if choices.len() < 2 {
        return None;
    }
    let outcome = ask(decisions, note, choices, false, context).await?;
    let advice = advice(&outcome, decisions.config().thresholds.routing_confidence)
        .filter(|advice| advice.placement != *note.current)?;
    let mode = decisions.mode(&feature);
    if !acts(mode) {
        return None;
    }
    let excluded = choices
        .iter()
        .find(|choice| choice.placement == *note.current)
        .is_some_and(|choice| !choice.excludes.trim().is_empty());
    let (verdict, effect) = match mode {
        FeatureMode::Enforce if excluded => (Verdict::Refuse(advice), DecisionEffect::Rerouted),
        _ => (Verdict::Suggest(advice), DecisionEffect::Advised),
    };
    if let Some(receipt) = &outcome.receipt {
        decisions.record_effect_detached(receipt, effect);
    }
    Some(verdict)
}

fn acts(mode: &FeatureMode) -> bool {
    matches!(mode, FeatureMode::Advise | FeatureMode::Enforce)
}

async fn ask(
    decisions: &Decisions,
    note: &PlacedNote<'_>,
    choices: &[Choice],
    machine: bool,
    context: &DecisionContext,
) -> Option<DecisionOutcome> {
    let questions = questions(choices, machine)?;
    let state = state(note)?;
    decisions
        .evaluate(
            DecisionFeature::MemoryPlacement,
            state.value(),
            &questions,
            context,
        )
        .await
}

/// The built-in choices, `machine` only when offered, each described by
/// `choices`, plus one per shared collection among them.
pub(crate) fn questions(choices: &[Choice], machine: bool) -> Option<QuestionSet> {
    let base = MEMORY_PLACEMENT.as_ref()?;
    let mut questions = base.questions().clone();
    let criteria = questions
        .get_mut(QUESTION)?
        .criteria
        .as_mut()?
        .as_object_mut()?;
    if !machine {
        criteria.remove(MACHINE_KEY);
        let local = criteria.get_mut(LOCAL_COLLECTION)?.as_object_mut()?;
        let what = local.get(WHAT_KEY)?.as_str()?.trim_end_matches('.');
        let what = format!("{what}{LOCAL_MACHINE_SETUP}");
        local.insert(WHAT_KEY.to_owned(), what.into());
    }
    for choice in choices {
        let criterion = criteria
            .entry(choice.placement.key())
            .or_insert_with(|| json!({}));
        choice.describe(criterion.as_object_mut()?);
    }
    QuestionSet::new(base.id(), questions).ok()
}

/// The request state, `None` for a note with no text.
pub(crate) fn state(note: &PlacedNote<'_>) -> Option<DecisionState> {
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
pub(crate) fn advice(outcome: &DecisionOutcome, threshold: f64) -> Option<PlacementAdvice> {
    let response = outcome.result.as_ref().ok()?;
    let Answer::Choice(answer) = response.answers.get(QUESTION)? else {
        return None;
    };
    if answer.confidence < threshold {
        return None;
    }
    Some(PlacementAdvice {
        placement: Placement::from_key(&answer.choice)?,
        confidence: answer.confidence,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Instant;

    use async_trait::async_trait;
    use caudra_decision::{
        ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest, DecisionResponse,
        QuestionType, Usage,
    };
    use test_case::test_case;

    use super::*;
    use crate::decisions::state::MAX_STATE_BYTES;
    use crate::memory::relevance::tests::note_decisions;
    use crate::tools::native::tests::tempdir;

    const WORK: &str = "work";
    const PROJECT: &str = "caudra";
    const NAME: &str = "release-tags.md";
    const TEXT: &str = "# Release tags\nSign release tags with the team key.";
    const SECRET: &str = "never-send-this-value";
    pub(crate) const SURE: f64 = 0.9;
    pub(crate) const UNSURE: f64 = 0.5;
    const DESCRIPTION: &str = "Team release habits";
    const BELONGS: &str = "Signing, tagging and publishing";
    const EXCLUDES: &str = "Anything about one project's code";

    /// Picks `choice` at `confidence` for every placement question.
    pub(crate) struct PlacementEngine {
        pub(crate) choice: String,
        pub(crate) confidence: f64,
    }

    impl PlacementEngine {
        pub(crate) fn picking(placement: &Placement, confidence: f64) -> Self {
            Self {
                choice: placement.key(),
                confidence,
            }
        }
    }

    #[async_trait]
    impl DecisionEngine for PlacementEngine {
        async fn decide(
            &self,
            request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            let options: Vec<String> = request.questions[QUESTION]
                .criteria
                .as_ref()
                .and_then(Value::as_object)
                .map(|criteria| criteria.keys().cloned().collect())
                .unwrap_or_default();
            let rest = (1.0 - self.confidence) / options.len().saturating_sub(1).max(1) as f64;
            let probabilities = options
                .into_iter()
                .map(|option| {
                    let probability = if option == self.choice {
                        self.confidence
                    } else {
                        rest
                    };
                    (option, probability)
                })
                .collect();
            let answer = Answer::Choice(ChoiceAnswer {
                choice: self.choice.clone(),
                probabilities,
                confidence: self.confidence,
            });
            Ok(DecisionResponse {
                model: request.model.clone(),
                answers: [(QUESTION.to_owned(), answer)].into(),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                cache_hit: false,
            })
        }
    }

    fn work() -> Collection {
        Collection::new(WORK).unwrap()
    }

    fn described(excludes: &str) -> Vec<Choice> {
        vec![
            Choice::named(Placement::Local),
            Choice {
                placement: Placement::Collection(work()),
                description: DESCRIPTION.to_owned(),
                belongs: BELONGS.to_owned(),
                excludes: excludes.to_owned(),
            },
        ]
    }

    fn criteria(questions: &QuestionSet) -> Map<String, Value> {
        questions.questions()[QUESTION]
            .criteria
            .as_ref()
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    }

    fn note(current: &Placement) -> PlacedNote<'_> {
        PlacedNote {
            project: PROJECT,
            current,
            name: NAME,
            text: TEXT,
        }
    }

    #[test_case(true, &["collection:work", LOCAL_COLLECTION, MACHINE_KEY] ; "for_memory")]
    #[test_case(false, &["collection:work", LOCAL_COLLECTION] ; "for_a_write")]
    fn every_visible_collection_is_a_choice(machine: bool, expected: &[&str]) {
        let questions = questions(&described(EXCLUDES), machine).unwrap();
        questions
            .validate_required(&[(QUESTION, QuestionType::Choice)])
            .unwrap();
        let mut keys: Vec<String> = criteria(&questions).keys().cloned().collect();
        keys.sort_unstable();
        assert_eq!(keys, expected);
    }

    #[test]
    fn a_choice_carries_its_description_belongs_and_excludes() {
        let questions = questions(&described(EXCLUDES), false).unwrap();
        let criteria = criteria(&questions);

        let shared = &criteria["collection:work"];
        assert_eq!(shared[WHAT_KEY], DESCRIPTION);
        assert_eq!(shared[BELONGS_KEY], BELONGS);
        assert_eq!(shared[EXCLUDES_KEY], EXCLUDES);
        let local = criteria[LOCAL_COLLECTION].as_object().unwrap();
        assert!(
            local[WHAT_KEY]
                .as_str()
                .is_some_and(|what| !what.is_empty())
        );
        assert!(!local.contains_key(EXCLUDES_KEY));
    }

    #[test]
    fn an_undescribed_collection_falls_back_to_its_name() {
        let questions = questions(&[Choice::named(Placement::Collection(work()))], false).unwrap();

        let what = criteria(&questions)["collection:work"][WHAT_KEY].clone();

        assert_eq!(what, SHARED_WHAT.replace(COLLECTION_SLOT, WORK));
    }

    #[test_case(true ; "machine_offered")]
    #[test_case(false ; "machine_left_out")]
    fn local_takes_machine_setup_only_without_machine(machine: bool) {
        let questions = questions(&[Choice::named(Placement::Local)], machine).unwrap();

        let what = criteria(&questions)[LOCAL_COLLECTION][WHAT_KEY].clone();

        assert_eq!(
            what.as_str().unwrap().ends_with(LOCAL_MACHINE_SETUP),
            !machine
        );
    }

    #[test_case(Placement::Local ; "local")]
    #[test_case(Placement::Machine ; "machine")]
    #[test_case(Placement::Collection(work()) ; "collection")]
    fn a_placement_reads_back_from_its_key(placement: Placement) {
        assert_eq!(Placement::from_key(&placement.key()), Some(placement));
    }

    #[test_case("collection:../up" ; "invalid_collection")]
    #[test_case("collection:local" ; "reserved_collection")]
    #[test_case("elsewhere" ; "unknown")]
    fn an_unknown_key_names_no_placement(key: &str) {
        assert_eq!(Placement::from_key(key), None);
    }

    #[test_case(SURE, Some(Placement::Collection(work())) ; "sure")]
    #[test_case(UNSURE, None ; "unsure")]
    fn advice_needs_the_threshold(confidence: f64, expected: Option<Placement>) {
        let choice = Placement::Collection(work()).key();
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
        let advised = advice(&outcome, SURE).map(|advice| advice.placement);
        assert_eq!(advised, expected);
    }

    #[test_case(FeatureMode::Advise, EXCLUDES, SURE => Some(true) ; "advise_suggests")]
    #[test_case(FeatureMode::Enforce, EXCLUDES, SURE => Some(false) ; "enforce_refuses_an_excluded_note")]
    #[test_case(FeatureMode::Enforce, "", SURE => Some(true) ; "enforce_without_excludes_suggests")]
    #[test_case(FeatureMode::Enforce, EXCLUDES, UNSURE => None ; "enforce_unsure_keeps_the_write")]
    #[test_case(FeatureMode::Shadow, EXCLUDES, SURE => None ; "shadow_keeps_the_write")]
    fn a_write_to_another_collection_than_the_pick(
        mode: FeatureMode,
        excludes: &str,
        confidence: f64,
    ) -> Option<bool> {
        let root = tempdir();
        let decisions = note_decisions(
            root.path(),
            |features| features.memory_placement = mode,
            PlacementEngine::picking(&Placement::Local, confidence),
        );
        let current = Placement::Collection(work());

        let verdict = smol::block_on(judge_write(
            &decisions,
            &note(&current),
            &described(excludes),
            &DecisionContext::default(),
        ));

        verdict.map(|verdict| {
            let (Verdict::Suggest(advice) | Verdict::Refuse(advice)) = &verdict;
            assert_eq!(advice.placement, Placement::Local);
            matches!(verdict, Verdict::Suggest(_))
        })
    }

    #[test]
    fn a_write_where_the_engine_would_keep_it_stays_quiet() {
        let root = tempdir();
        let decisions = note_decisions(
            root.path(),
            |features| features.memory_placement = FeatureMode::Enforce,
            PlacementEngine::picking(&Placement::Local, SURE),
        );

        let verdict = smol::block_on(judge_write(
            &decisions,
            &note(&Placement::Local),
            &described(EXCLUDES),
            &DecisionContext::default(),
        ));

        assert_eq!(verdict, None);
    }

    #[test]
    fn a_note_without_text_is_never_sent() {
        let note = PlacedNote {
            text: " \n",
            ..note(&Placement::Local)
        };
        assert!(state(&note).is_none());
    }

    #[test]
    fn long_text_is_redacted_and_kept_within_the_state_limit() {
        let text = format!("{TEXT} TOKEN={}", SECRET.repeat(MAX_STATE_BYTES));
        let current = Placement::Collection(work());
        let note = PlacedNote {
            text: &text,
            ..note(&current)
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
