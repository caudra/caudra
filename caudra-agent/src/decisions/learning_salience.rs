//! Asks the engine how likely a later session would act differently for
//! knowing one item of a learner's digest, so a run reads the likeliest first
//! and skips history with nothing in it.

use caudra_decision::Answer;
use serde_json::json;

use super::question_tool_nudge::excerpt;
use super::{
    DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions, questions,
    redact_decision_text,
};
use crate::learning::digest::{Entry, Salience};

pub(crate) const QUESTION: &str = "salience";
/// The lowest level worth a learner's time; below it an item is routine.
pub(crate) const SALIENT_LEVEL: usize = 1;
const ITEM_BYTES: usize = 1_280;
const ITEM_HEAD_BYTES: usize = 900;

impl Decisions {
    /// The engine's judgement of `entry`, `None` when the feature is off or
    /// the engine gave no usable answer.
    pub async fn learning_salience(
        &self,
        entry: &Entry,
        context: &DecisionContext,
    ) -> Option<Salience> {
        let state = state(entry.signal.as_str(), &entry.body)?;
        let outcome = self
            .evaluate(
                DecisionFeature::LearningSalience,
                state.value(),
                questions::LEARNING_SALIENCE.as_ref()?,
                context,
            )
            .await?;
        salience(&outcome)
    }
}

/// The request state: the item's kind and a redacted excerpt of its text.
pub(crate) fn state(kind: &str, body: &str) -> Option<DecisionState> {
    if body.trim().is_empty() {
        return None;
    }
    DecisionState::new(&json!({
        "kind": kind,
        "item": excerpt(&redact_decision_text(body), ITEM_BYTES, ITEM_HEAD_BYTES),
    }))
    .ok()
}

pub(crate) fn salience(outcome: &DecisionOutcome) -> Option<Salience> {
    let Answer::Score(answer) = outcome.result.as_ref().ok()?.answers.get(QUESTION)? else {
        return None;
    };
    answer.score.is_finite().then(|| Salience {
        level: answer.score,
        routine: answer.at_most(SALIENT_LEVEL - 1),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::time::Instant;

    use async_trait::async_trait;
    use caudra_config::decisions::{
        DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
    };
    use caudra_decision::{
        Answer, DecisionEngine, DecisionError, DecisionRequest, DecisionResponse, ScoreAnswer,
        Usage,
    };
    use caudra_storage::StateDir;
    use caudra_storage::history_search::{HistoryRef, HistoryStream};
    use caudra_storage::id::{ItemId, SessionId};

    use super::state;
    use crate::decisions::state::MAX_STATE_BYTES;
    use crate::decisions::{DecisionContext, Decisions};
    use crate::learning::digest::{Entry, Signal};

    const KIND: &str = "exchange";
    const ITEM: &str = "user: No, use make test-fast here.";
    const SECRET: &str = "never-send-this-value";
    const ENGINE_URL: &str = "http://127.0.0.1:1";
    const LEVELS: usize = 4;
    const ROUTINE_LEVEL: usize = 0;

    /// Answers every salience question with all its weight on the lowest level.
    struct RoutineEngine;

    #[async_trait]
    impl DecisionEngine for RoutineEngine {
        async fn decide(
            &self,
            request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            let levels = || (0..LEVELS).map(|level| level.to_string());
            let routine = ScoreAnswer {
                score: 0.0,
                legend: levels().map(|level| (level.clone(), level)).collect(),
                probabilities: levels()
                    .enumerate()
                    .map(|(index, level)| (level, f64::from(u8::from(index == ROUTINE_LEVEL))))
                    .collect::<BTreeMap<_, _>>(),
                confidence: 1.0,
            };
            Ok(DecisionResponse {
                model: request.model.clone(),
                answers: request
                    .questions
                    .keys()
                    .map(|id| (id.clone(), Answer::Score(routine.clone())))
                    .collect(),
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

    /// A service that enforces the pre-screen and judges everything routine.
    pub(crate) fn routine_decisions(state: &StateDir) -> Decisions {
        enforced(state, RoutineEngine)
    }

    /// A service that enforces the pre-screen and asks `engine`.
    pub(crate) fn enforced(state: &StateDir, engine: impl DecisionEngine + 'static) -> Decisions {
        let mut config = DecisionsConfig {
            endpoint: Some(DecisionEndpoint::new(
                DecisionProtocol::TypeSafe.as_str(),
                DecisionProtocol::TypeSafe,
                ENGINE_URL.parse().unwrap(),
            )),
            features: DecisionFeatures::OFF,
            ..Default::default()
        };
        config.features.learning_salience = FeatureMode::Enforce;
        Decisions::with_engine(config, state, engine).unwrap()
    }

    #[test]
    fn an_empty_item_is_not_sent() {
        assert!(state(KIND, " \n").is_none());
    }

    #[test]
    fn a_long_item_is_redacted_and_kept_within_the_state_limit() {
        let item = format!("{ITEM} TOKEN={}", SECRET.repeat(MAX_STATE_BYTES));
        let state = state(KIND, &item).unwrap();
        let encoded = state.value().to_string();

        assert!(encoded.len() <= MAX_STATE_BYTES);
        assert!(!encoded.contains(SECRET));
        assert!(state.value()["item"].as_str().unwrap().starts_with(ITEM));
    }

    #[test]
    fn a_routine_answer_marks_the_item_routine() {
        let root = tempfile::tempdir().unwrap();
        let decisions = routine_decisions(&StateDir::from_path(root.path().into()));
        let entry = Entry {
            signal: Signal::Exchange,
            reference: HistoryRef {
                session: SessionId::generate(),
                stream: HistoryStream::Main,
                item: ItemId::generate(),
            },
            session_title: String::new(),
            start_ms: 0,
            at_ms: 0,
            body: ITEM.to_owned(),
            salience: None,
        };

        let salience =
            smol::block_on(decisions.learning_salience(&entry, &DecisionContext::default()))
                .unwrap();

        assert_eq!((salience.level, salience.routine), (0.0, 1.0));
    }
}
