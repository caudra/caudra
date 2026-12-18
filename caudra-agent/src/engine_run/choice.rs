//! Choice questions and the answers a run trusts: every offered key and nothing else,
//! probabilities that sum to one, and a choice that is their argmax.

use std::collections::BTreeMap;

use caudra_decision::{Answer, DecisionResponse, Question, QuestionSet, QuestionType};
use serde_json::{Map, Value};

pub(crate) const MALFORMED: &str = "the decision engine's answer did not hold together";
/// How far the probabilities of one answer may sum from one.
const SUM_TOLERANCE: f64 = 0.02;
const ARGMAX_SLACK: f64 = 1e-9;

/// A choice answer that holds together.
pub(crate) struct Picked {
    pub choice: String,
    pub p: f64,
    pub probabilities: BTreeMap<String, f64>,
}

/// The answer to choice question `name` of `questions`, refused unless it holds together.
pub(crate) fn picked(
    response: &DecisionResponse,
    questions: &QuestionSet,
    name: &str,
) -> Result<Picked, &'static str> {
    let Some(Answer::Choice(answer)) = response.answers.get(name) else {
        return Err(MALFORMED);
    };
    let offered = questions
        .questions()
        .get(name)
        .and_then(|question| question.criteria.as_ref())
        .and_then(Value::as_object)
        .ok_or(MALFORMED)?;
    if answer.probabilities.len() != offered.len()
        || !offered
            .keys()
            .all(|key| answer.probabilities.contains_key(key))
    {
        return Err(MALFORMED);
    }
    let sum: f64 = answer.probabilities.values().sum();
    let most = answer
        .probabilities
        .values()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let p = answer
        .probabilities
        .get(&answer.choice)
        .copied()
        .ok_or(MALFORMED)?;
    if (sum - 1.0).abs() > SUM_TOLERANCE || p + ARGMAX_SLACK < most {
        return Err(MALFORMED);
    }
    Ok(Picked {
        choice: answer.choice.clone(),
        p,
        probabilities: answer.probabilities.clone(),
    })
}

/// A choice question over `options`, each key with what it means or `null` when its key says it.
pub(crate) fn choice(instructions: Value, options: Map<String, Value>) -> Question {
    Question {
        kind: QuestionType::Choice,
        instructions,
        criteria: Some(Value::Object(options)),
    }
}
