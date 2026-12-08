//! `decide()` and `rerank()` as scripts call them: the `code` tool's `decisions` module, apps'
//! `ctx.decisions` and hooks. Each hands its arguments over as one JSON map, which this reads
//! with one parser, sends through a [`Decisions`] service, and answers in one shape.

use caudra_decision::DecisionError;
use serde_json::{Map, Value, json};

use super::dialect::{
    MAX_RERANK_BATCH, PROBABILITY, RERANK_CANDIDATES_TYPE, RERANK_QUERY_TYPE,
    RERANK_THRESHOLD_RANGE, RERANK_TOP_K_TYPE, RerankRequest, ScriptQuestions, ScriptedRequest,
    ranked, rerank_batches, rerank_scores,
};
use super::{DecisionContext, Decisions, join_answered, rerank_budget_units};
use crate::CancelToken;

/// The most candidates one `rerank()` call judges: four requests of 64, all in flight at once.
pub const MAX_RERANK_CANDIDATES: usize = 256;
/// Batch requests one `rerank()` call keeps in flight at once.
const MAX_RERANK_INFLIGHT: usize = 4;
pub const INPUT_PARAM: &str = "input";
pub const QUESTIONS_PARAM: &str = "questions";
pub const MODEL_PARAM: &str = "model";
pub const TIMEOUT_PARAM: &str = "timeout_ms";
pub const QUERY_PARAM: &str = "query";
pub const CANDIDATES_PARAM: &str = "candidates";
pub const THRESHOLD_PARAM: &str = "threshold";
pub const TOP_K_PARAM: &str = "top_k";
const DECIDE_CALL: &str = "decisions.decide";
const RERANK_CALL: &str = "decisions.rerank";
const INDEX_FIELD: &str = "index";
const SCORE_FIELD: &str = "score";
const MODEL_TYPE: &str = "model must be a non-empty string";
const TIMEOUT_TYPE: &str = "timeout_ms must be a positive integer";
pub const TOO_MANY_CANDIDATES: &str =
    "decisions.rerank() judges at most 256 candidates per call. Filter the list first or split it";
const UNAVAILABLE: &str = "the decision engine could not be reached";
const TIMED_OUT: &str = "the decision engine did not answer in time";
const INVALID_ANSWER: &str = "the decision engine sent an invalid answer";
const REJECTED: &str = "the decision request was rejected";
const REFUSED: &str = "the decision engine refused to answer";
const CANCELLED: &str = "the run was cancelled";

/// Why a call has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// An argument is missing or of the wrong type.
    Type(String),
    /// An argument of the right type does not hold.
    Value(String),
    /// The engine gave no answer, with its error when it sent one.
    Failed {
        message: String,
        engine: Option<DecisionError>,
    },
}

impl CallError {
    pub fn message(&self) -> &str {
        match self {
            Self::Type(message) | Self::Value(message) | Self::Failed { message, .. } => message,
        }
    }

    fn failed(message: &str) -> Self {
        Self::Failed {
            message: message.to_owned(),
            engine: None,
        }
    }
}

/// A `decide()` call: the questions to read the answers back by, and the internal request.
pub struct Decide {
    pub questions: ScriptQuestions,
    pub request: ScriptedRequest,
}

/// Reads `decide(input, questions, { model, timeout_ms })`.
pub fn decide_request(arguments: &Map<String, Value>) -> Result<Decide, CallError> {
    let input = arguments
        .get(INPUT_PARAM)
        .filter(|input| !input.is_null())
        .ok_or_else(|| missing(DECIDE_CALL, INPUT_PARAM))?;
    let questions = arguments
        .get(QUESTIONS_PARAM)
        .ok_or_else(|| missing(DECIDE_CALL, QUESTIONS_PARAM))?;
    let (questions, internal) = ScriptQuestions::parse(questions).map_err(CallError::Value)?;
    Ok(Decide {
        questions,
        request: ScriptedRequest {
            state: input.clone(),
            questions: internal,
            model: model(arguments)?,
            timeout_ms: timeout(arguments)?,
        },
    })
}

/// Reads `rerank(query, candidates, { threshold, top_k, model, timeout_ms })`.
pub fn rerank_request(arguments: &Map<String, Value>) -> Result<RerankRequest, CallError> {
    let query = match arguments.get(QUERY_PARAM) {
        None => return Err(missing(RERANK_CALL, QUERY_PARAM)),
        Some(Value::String(query)) if !query.trim().is_empty() => query.clone(),
        Some(_) => return Err(value_error(RERANK_QUERY_TYPE)),
    };
    let candidates = match arguments.get(CANDIDATES_PARAM) {
        None => return Err(missing(RERANK_CALL, CANDIDATES_PARAM)),
        Some(Value::Array(candidates))
            if candidates
                .iter()
                .all(|candidate| candidate.is_string() || candidate.is_object()) =>
        {
            candidates.clone()
        }
        Some(_) => return Err(CallError::Type(RERANK_CANDIDATES_TYPE.to_owned())),
    };
    if candidates.len() > MAX_RERANK_CANDIDATES {
        return Err(value_error(TOO_MANY_CANDIDATES));
    }
    let threshold = match arguments.get(THRESHOLD_PARAM) {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_f64()
                .filter(|threshold| PROBABILITY.contains(threshold))
                .ok_or_else(|| value_error(RERANK_THRESHOLD_RANGE))?,
        ),
    };
    let top_k = match arguments.get(TOP_K_PARAM) {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|top_k| usize::try_from(top_k).ok())
                .filter(|top_k| *top_k > 0)
                .ok_or_else(|| value_error(RERANK_TOP_K_TYPE))?,
        ),
    };
    Ok(RerankRequest {
        query,
        candidates,
        model: model(arguments)?,
        timeout_ms: timeout(arguments)?,
        threshold,
        top_k,
    })
}

/// Asks one internal request and returns its `{answers, model}`.
pub async fn ask(
    decisions: &Decisions,
    context: &DecisionContext,
    request: &ScriptedRequest,
    cancel: &CancelToken,
) -> Result<Value, CallError> {
    let outcome = cancel
        .race(decisions.scripted(request, context))
        .await
        .map_err(|_| CallError::failed(CANCELLED))?;
    let response = outcome.result.map_err(failure)?;
    Ok(json!({ "answers": response.answers, "model": response.model }))
}

/// Asks `decide`'s request and answers `{ answers, by_name, model }` in the script's terms.
pub async fn decide(
    decisions: &Decisions,
    context: &DecisionContext,
    decide: &Decide,
    cancel: &CancelToken,
) -> Result<Value, CallError> {
    let result = ask(decisions, context, &decide.request, cancel).await?;
    decide
        .questions
        .answers(&result)
        .map_err(|message| CallError::failed(&message))
}

/// Judges every candidate, a few batches at a time, and returns `[{index, score}]` best first.
/// One batch without an answer fails the call. Without a timeout, each batch gets the rerank
/// budget the built-in reranking features use, once per 16 candidates of the largest batch,
/// since a batch outlasts a single decision.
pub async fn rerank(
    decisions: &Decisions,
    context: &DecisionContext,
    request: &RerankRequest,
    cancel: &CancelToken,
) -> Result<Value, CallError> {
    let largest_batch = request.candidates.len().min(MAX_RERANK_BATCH);
    let request = RerankRequest {
        timeout_ms: request.timeout_ms.or(Some(
            decisions
                .config()
                .rerank_timeout_ms
                .saturating_mul(rerank_budget_units(largest_batch)),
        )),
        ..request.clone()
    };
    let request = &request;
    let batches = rerank_batches(request);
    let mut scores = Vec::with_capacity(request.candidates.len());
    for window in batches.chunks(MAX_RERANK_INFLIGHT) {
        let answered = join_answered(
            window
                .iter()
                .map(|(batch, _)| ask(decisions, context, batch, cancel)),
        )
        .await?;
        for ((batch, _), result) in window.iter().zip(answered) {
            let len = batch.questions.as_object().map_or(0, Map::len);
            scores.extend(
                rerank_scores(&result, len, scores.len())
                    .map_err(|message| CallError::failed(&message))?,
            );
        }
    }
    Ok(ranked(&scores, request.threshold, request.top_k)
        .into_iter()
        .map(|(index, score)| json!({ INDEX_FIELD: index, SCORE_FIELD: score }))
        .collect())
}

fn model(arguments: &Map<String, Value>) -> Result<Option<String>, CallError> {
    match arguments.get(MODEL_PARAM) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(model)) if !model.trim().is_empty() => Ok(Some(model.clone())),
        Some(_) => Err(value_error(MODEL_TYPE)),
    }
}

fn timeout(arguments: &Map<String, Value>) -> Result<Option<u64>, CallError> {
    match arguments.get(TIMEOUT_PARAM) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|timeout| *timeout > 0)
            .map(Some)
            .ok_or_else(|| value_error(TIMEOUT_TYPE)),
    }
}

fn failure(error: DecisionError) -> CallError {
    let message = match &error {
        DecisionError::Unreachable | DecisionError::Http { .. } => UNAVAILABLE.to_owned(),
        DecisionError::Timeout => TIMED_OUT.to_owned(),
        DecisionError::Invalid(_) => INVALID_ANSWER.to_owned(),
        DecisionError::Rejected(reason) => format!("{REJECTED}: {reason}"),
        DecisionError::Refused => REFUSED.to_owned(),
    };
    CallError::Failed {
        message,
        engine: Some(error),
    }
}

fn missing(helper: &str, param: &str) -> CallError {
    CallError::Type(format!("{helper}() missing required argument: '{param}'"))
}

fn value_error(message: &str) -> CallError {
    CallError::Value(message.to_owned())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn rerank_error(value: Value) -> CallError {
        rerank_request(&arguments(value)).unwrap_err()
    }

    #[test]
    fn decide_sends_the_input_as_state_with_internal_questions() {
        let decide = decide_request(&arguments(json!({
            "input": {"title": "Crash on save"},
            "questions": [{"type": "predicate", "name": "bug", "instructions": "A bug?"}],
            "timeout_ms": 500,
        })))
        .unwrap();
        assert_eq!(
            decide.request,
            ScriptedRequest {
                state: json!({"title": "Crash on save"}),
                questions: json!({"bug": {"type": "noul", "instructions": "A bug?"}}),
                model: None,
                timeout_ms: Some(500),
            }
        );
    }

    #[test_case(json!({"questions": []}), true ; "missing_input")]
    #[test_case(json!({"input": "x", "questions": {"bug": {}}}), false ; "internal_question_map")]
    #[test_case(json!({"input": "x", "questions": [{"type": "predicate", "name": "a", "instructions": "x"}], "model": ""}), false ; "blank_model")]
    #[test_case(json!({"input": "x", "questions": [{"type": "predicate", "name": "a", "instructions": "x"}], "timeout_ms": 0}), false ; "zero_timeout")]
    fn a_malformed_decide_raises_before_any_call(value: Value, type_error: bool) {
        let Err(error) = decide_request(&arguments(value)) else {
            panic!("expected an error");
        };
        assert_eq!(matches!(error, CallError::Type(_)), type_error);
        assert!(!matches!(error, CallError::Failed { .. }));
    }

    #[test_case(json!({"query": " ", "candidates": []}), RERANK_QUERY_TYPE ; "blank_query")]
    #[test_case(json!({"query": "q", "candidates": [1]}), RERANK_CANDIDATES_TYPE ; "numeric_candidate")]
    #[test_case(json!({"query": "q", "candidates": [], "threshold": 2}), RERANK_THRESHOLD_RANGE ; "threshold_above_one")]
    #[test_case(json!({"query": "q", "candidates": [], "top_k": 0}), RERANK_TOP_K_TYPE ; "zero_top_k")]
    fn a_malformed_rerank_raises_before_any_call(value: Value, message: &str) {
        assert_eq!(rerank_error(value).message(), message);
    }

    #[test]
    fn rerank_refuses_more_candidates_than_it_judges() {
        let candidates = vec![json!("c"); MAX_RERANK_CANDIDATES + 1];
        assert_eq!(
            rerank_error(json!({"query": "q", "candidates": candidates})).message(),
            TOO_MANY_CANDIDATES
        );
    }

    #[test]
    fn apps_cap_rerank_candidates_where_the_engine_does() {
        assert_eq!(
            MAX_RERANK_CANDIDATES,
            caudra_apps::decisions::MAX_RERANK_CANDIDATES
        );
    }
}
