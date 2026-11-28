use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{Billed, DecisionError};
use crate::openai::Level;
use crate::question_set::{bounded_json, rendered_text};
use crate::wire::{
    Answer, ChoiceAnswer, DecisionImage, DecisionRequest, DecisionResponse, ImageDetail,
    MAX_REQUEST_BYTES, MAX_STATE_CHARS, NoulAnswer, Question as AskedQuestion, QuestionType,
    ScoreAnswer, Usage, unique_map,
};

const MIN_CHOICES: usize = 2;
const CAPTION_BREAK: &str = "\n\n";
const CAPTION_END: &str = "\n";
const LOW_RESOLUTION: &str = "low";
const HIGH_RESOLUTION: &str = "high";
const EMPTY_INPUT: &str = "input must not be empty";
const MAX_OPTION_CHARS: usize = 128;
const MAX_OPTION_BYTES: usize = 512;
const QUESTION_KEY_PREFIX: char = 'q';
const LEVEL_SEPARATOR: &str = ": ";
const NOUL_TRUE: &str = "true";
const NOUL_FALSE: &str = "false";
/// The `error.code` values Google answers a blocked input with.
const SAFETY_CODES: [&str; 5] = [
    "safety",
    "prohibited_content",
    "blocklist",
    "image_safety",
    "content_blocked",
];
const INVALID_SCHEMA: &str = "response does not match the Gemini Decisions JSON schema";
pub(crate) const INVALID_KEYS: &str = "answer keys do not match the requested questions";
const INVALID_LEGEND: &str = "score legend does not match the requested levels";
const MISMATCHED_TYPE: &str = "answer type does not match the question";

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    input: Input,
    questions: BTreeMap<String, Question<'a>>,
}

/// Plain text, or content blocks once images follow the state.
#[derive(Serialize)]
#[serde(untagged)]
enum Input {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Block {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        resolution: Option<&'static str>,
    },
}

impl Block {
    fn image(image: &DecisionImage) -> Self {
        Self::Image {
            data: image.base64(),
            mime_type: image.media_type.mime(),
            resolution: match image.detail {
                ImageDetail::Low => Some(LOW_RESOLUTION),
                ImageDetail::High => Some(HIGH_RESOLUTION),
                ImageDetail::Auto => None,
            },
        }
    }
}

#[derive(Serialize)]
struct Question<'a> {
    instructions: String,
    #[serde(flatten)]
    kind: QuestionKind<'a>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum QuestionKind<'a> {
    Noul {
        #[serde(skip_serializing_if = "Option::is_none")]
        criteria: Option<NoulCriteria>,
    },
    Choice {
        criteria: BTreeMap<&'a str, String>,
    },
    Score {
        criteria: Vec<String>,
    },
}

#[derive(Serialize)]
struct NoulCriteria {
    #[serde(skip_serializing_if = "Option::is_none")]
    true_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    false_description: Option<String>,
}

/// Google takes question keys of `[A-Za-z0-9_-]` only and never shows them to
/// the model, so each question goes out under its position.
fn question_key(index: usize) -> String {
    format!("{QUESTION_KEY_PREFIX}{index}")
}

/// Google shows choice keys to the model, so they go out as they are, within
/// the limits it accepts.
fn is_option_key(key: &str) -> bool {
    (1..=MAX_OPTION_CHARS).contains(&key.chars().count())
        && key.len() <= MAX_OPTION_BYTES
        && key.trim() == key
        && !key.chars().any(|character| {
            character.is_control() || (character.is_whitespace() && !character.is_ascii())
        })
}

fn noul_criteria(criteria: &Value) -> Result<Option<NoulCriteria>, DecisionError> {
    let describe = |outcome| criteria.get(outcome).map(rendered_text).transpose();
    let criteria = NoulCriteria {
        true_description: describe(NOUL_TRUE)?,
        false_description: describe(NOUL_FALSE)?,
    };
    Ok(
        (criteria.true_description.is_some() || criteria.false_description.is_some())
            .then_some(criteria),
    )
}

/// A `{label, description}` level reads as `label: description`, because a
/// Google level is one string.
fn score_level(level: &Value) -> Result<String, DecisionError> {
    let Level { label, description } = Level::from_content(level)?;
    let text = match description {
        Some(description) => format!("{label}{LEVEL_SEPARATOR}{description}"),
        None => label,
    };
    if text.is_empty() {
        return Err(DecisionError::Rejected(
            "Gemini score levels must not be empty",
        ));
    }
    Ok(text)
}

fn score_levels(question: &AskedQuestion) -> Result<Vec<String>, DecisionError> {
    question.score_levels()?.iter().map(score_level).collect()
}

/// The state as text, unless it is empty, followed by a caption and an
/// image block for each image. Google joins adjacent text blocks with no
/// separator, so a caption after another block brings its own line breaks.
fn input(request: &DecisionRequest, state: String) -> (Input, usize) {
    if request.images.is_empty() {
        return (Input::Text(state), 0);
    }
    let mut blocks = Vec::new();
    if !state.is_empty() {
        blocks.push(Block::Text { text: state });
    }
    let mut image_bytes = 0;
    for image in &request.images {
        let gap = if blocks.is_empty() { "" } else { CAPTION_BREAK };
        blocks.push(Block::Text {
            text: format!("{gap}{}{CAPTION_END}", image.caption()),
        });
        let block = Block::image(image);
        if let Block::Image { data, .. } = &block {
            image_bytes += data.len();
        }
        blocks.push(block);
    }
    (Input::Blocks(blocks), image_bytes)
}

/// Text stays within [`MAX_REQUEST_BYTES`], and each image adds its base64.
pub(crate) fn encode(request: &DecisionRequest) -> Result<Vec<u8>, DecisionError> {
    bounded_json(request, MAX_REQUEST_BYTES)?;
    let state = rendered_text(&request.state)?;
    if state.is_empty() && request.images.is_empty() {
        return Err(DecisionError::Rejected(EMPTY_INPUT));
    }
    if state.chars().count() > MAX_STATE_CHARS {
        return Err(DecisionError::Rejected("input exceeds the character limit"));
    }
    let (input, image_bytes) = input(request, state);
    let mut questions = BTreeMap::new();
    for (index, question) in request.questions.values().enumerate() {
        let kind = match question.kind {
            QuestionType::Noul => QuestionKind::Noul {
                criteria: question
                    .criteria
                    .as_ref()
                    .map(noul_criteria)
                    .transpose()?
                    .flatten(),
            },
            QuestionType::Choice => {
                let options = question.choice_options()?;
                if options.len() < MIN_CHOICES {
                    return Err(DecisionError::Rejected(
                        "Gemini choice questions require at least two options",
                    ));
                }
                let criteria = options
                    .iter()
                    .map(|(key, description)| {
                        if !is_option_key(key) {
                            return Err(DecisionError::Rejected(
                                "Gemini choice keys must be 1 to 128 characters without surrounding spaces, control characters, or non-ASCII spaces",
                            ));
                        }
                        let description = match description {
                            Value::Null => String::new(),
                            description => rendered_text(description)?,
                        };
                        Ok((key.as_str(), description))
                    })
                    .collect::<Result<_, DecisionError>>()?;
                QuestionKind::Choice { criteria }
            }
            QuestionType::Score => QuestionKind::Score {
                criteria: score_levels(question)?,
            },
        };
        questions.insert(
            question_key(index),
            Question {
                instructions: rendered_text(&question.instructions)?,
                kind,
            },
        );
    }
    bounded_json(
        &Request {
            model: &request.model,
            input,
            questions,
        },
        MAX_REQUEST_BYTES + image_bytes,
    )
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    model: Option<String>,
    #[serde(deserialize_with = "unique_map")]
    answers: BTreeMap<String, ResponseAnswer>,
    usage: GeminiUsage,
}

#[derive(Deserialize)]
struct GeminiUsage {
    total_input_tokens: u64,
    total_output_tokens: u64,
}

impl From<GeminiUsage> for Usage {
    fn from(usage: GeminiUsage) -> Self {
        Self {
            input_tokens: usage.total_input_tokens,
            output_tokens: usage.total_output_tokens,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ResponseAnswer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        #[serde(deserialize_with = "unique_map")]
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
    Score {
        score: f64,
        #[serde(deserialize_with = "unique_map")]
        legend: BTreeMap<String, String>,
        #[serde(deserialize_with = "unique_map")]
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
}

#[derive(Deserialize)]
struct BilledReply {
    #[serde(default)]
    model: Option<String>,
    usage: GeminiUsage,
}

/// The model and usage of a reply whose answers may not decode. Google may
/// leave the model out, and then the one requested answered.
pub(crate) fn billed(bytes: &[u8], requested: &str) -> Option<Billed> {
    let reply: BilledReply = serde_json::from_slice(bytes).ok()?;
    Some(Billed {
        model: reply.model.unwrap_or_else(|| requested.to_owned()),
        usage: reply.usage.into(),
    })
}

#[derive(Deserialize)]
struct ErrorReply {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: Value,
}

/// Whether an HTTP 400 body says Google's input safety filters blocked the request.
pub(crate) fn is_refusal(bytes: &[u8]) -> bool {
    serde_json::from_slice::<ErrorReply>(bytes).is_ok_and(|reply| {
        reply
            .error
            .code
            .as_str()
            .is_some_and(|code| SAFETY_CODES.contains(&code))
    })
}

pub(crate) fn decode(
    bytes: &[u8],
    request: &DecisionRequest,
) -> Result<DecisionResponse, DecisionError> {
    let mut response: Response =
        serde_json::from_slice(bytes).map_err(|_| DecisionError::Invalid(INVALID_SCHEMA))?;
    if response.answers.len() != request.questions.len() {
        return Err(DecisionError::Invalid(INVALID_KEYS));
    }
    let mut answers = BTreeMap::new();
    for (index, (name, question)) in request.questions.iter().enumerate() {
        let answer = response
            .answers
            .remove(&question_key(index))
            .ok_or(DecisionError::Invalid(INVALID_KEYS))?;
        let answer = match (answer, &question.kind) {
            (ResponseAnswer::Noul { noul }, QuestionType::Noul) => {
                Answer::Noul(NoulAnswer { noul })
            }
            (
                ResponseAnswer::Choice {
                    choice,
                    probabilities,
                    confidence,
                },
                QuestionType::Choice,
            ) => Answer::Choice(ChoiceAnswer {
                choice,
                probabilities,
                confidence,
            }),
            (
                ResponseAnswer::Score {
                    score,
                    legend,
                    probabilities,
                    confidence,
                },
                QuestionType::Score,
            ) => {
                let levels = score_levels(question)?;
                if legend.len() != levels.len()
                    || levels
                        .iter()
                        .enumerate()
                        .any(|(index, level)| legend.get(&index.to_string()) != Some(level))
                {
                    return Err(DecisionError::Invalid(INVALID_LEGEND));
                }
                Answer::Score(ScoreAnswer {
                    score,
                    legend,
                    probabilities,
                    confidence,
                })
            }
            _ => return Err(DecisionError::Invalid(MISMATCHED_TYPE)),
        };
        answers.insert(name.clone(), answer);
    }
    Ok(DecisionResponse {
        model: response.model.unwrap_or_else(|| request.model.clone()),
        answers,
        usage: response.usage.into(),
        cache_hit: false,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{EMPTY_INPUT, INVALID_KEYS, INVALID_LEGEND, billed, decode, encode, is_refusal};
    use crate::engine::{Billed, DecisionError};
    use crate::wire::tests::{IMAGE_BASE64, PAGE, image};
    use crate::wire::{DecisionRequest, DecisionResponse, ImageDetail, MAX_STATE_CHARS};

    const MODEL: &str = "gemini-decision-1";
    const RESPONSE_MODEL: &str = "gemini-decision-1-001";

    pub(crate) fn request() -> DecisionRequest {
        serde_json::from_value(json!({
            "model": MODEL,
            "state": "The screen is broken.",
            "questions": {
                "damaged": {
                    "type": "noul",
                    "instructions": "Does the customer report damage?",
                    "criteria": {"true": "Physical damage", "false": ["No damage"]}
                },
                "queue": {
                    "type": "choice",
                    "instructions": "Select a queue",
                    "criteria": {"shipping": null, "billing": "Refunds and payments"}
                },
                "urgency": {
                    "type": "score",
                    "instructions": "Rate urgency",
                    "criteria": ["low", {"label": "medium", "description": "Blocks one user."}, ["high"]]
                }
            }
        }))
        .unwrap()
    }

    pub(crate) fn encoded() -> Value {
        json!({
            "model": MODEL,
            "input": "The screen is broken.",
            "questions": {
                "q0": {
                    "type": "noul", "instructions": "Does the customer report damage?",
                    "criteria": {"true_description": "Physical damage", "false_description": "[\n  \"No damage\"\n]"}
                },
                "q1": {
                    "type": "choice", "instructions": "Select a queue",
                    "criteria": {"billing": "Refunds and payments", "shipping": ""}
                },
                "q2": {
                    "type": "score", "instructions": "Rate urgency",
                    "criteria": ["low", "medium: Blocks one user.", "[\n  \"high\"\n]"]
                }
            }
        })
    }

    pub(crate) fn response() -> Value {
        json!({
            "answers": {
                "q0": {"type": "noul", "noul": 0.95, "confidence": 0.95},
                "q1": {
                    "type": "choice", "choice": "shipping", "confidence": 0.81,
                    "probabilities": {"shipping": 0.81, "billing": 0.19}
                },
                "q2": {
                    "type": "score", "score": 1.3, "confidence": 0.54,
                    "legend": {"0": "low", "1": "medium: Blocks one user.", "2": "[\n  \"high\"\n]"},
                    "probabilities": {"0": 0.08, "1": 0.54, "2": 0.38}
                }
            },
            "usage": {
                "total_input_tokens": 96,
                "input_tokens_by_modality": [{"modality": "text", "tokens": 96}],
                "total_output_tokens": 0,
                "total_tokens": 96
            }
        })
    }

    pub(crate) fn normalized() -> DecisionResponse {
        serde_json::from_value(json!({
            "model": MODEL,
            "answers": {
                "damaged": {"type": "noul", "noul": 0.95},
                "queue": {"type": "choice", "choice": "shipping", "confidence": 0.81, "probabilities": {"billing": 0.19, "shipping": 0.81}},
                "urgency": {
                    "type": "score", "score": 1.3, "confidence": 0.54,
                    "probabilities": {"0": 0.08, "1": 0.54, "2": 0.38},
                    "legend": {"0": "low", "1": "medium: Blocks one user.", "2": "[\n  \"high\"\n]"}
                }
            },
            "usage": {"input_tokens": 96, "output_tokens": 0}
        }))
        .unwrap()
    }

    fn validated(value: &Value) -> Result<DecisionResponse, DecisionError> {
        let request = request();
        let response = decode(&serde_json::to_vec(value).unwrap(), &request)?;
        response.validate_for(&request)?;
        Ok(response)
    }

    fn encoded_with(question: &str, criteria: Value) -> Result<Value, DecisionError> {
        let mut request = request();
        request.questions.get_mut(question).unwrap().criteria = Some(criteria);
        request.validate().unwrap();
        encode(&request).map(|bytes| serde_json::from_slice(&bytes).unwrap())
    }

    #[test]
    fn encodes_positional_questions_fixture() {
        let request = request();
        request.validate().unwrap();
        let bytes = encode(&request).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), encoded());
        assert_eq!(bytes, encode(&request).unwrap());
    }

    #[test]
    fn encodes_images_as_blocks_after_the_state() {
        let mut request = request();
        let mut high = image("shot");
        high.detail = ImageDetail::High;
        let mut auto = image("crop");
        auto.detail = ImageDetail::Auto;
        request.images = vec![image(PAGE), high, auto];
        request.validate().unwrap();
        let mut expected = encoded();
        expected["input"] = json!([
            {"type": "text", "text": "The screen is broken."},
            {"type": "text", "text": "\n\nImage page:\n"},
            {"type": "image", "data": IMAGE_BASE64, "mime_type": "image/png", "resolution": "low"},
            {"type": "text", "text": "\n\nImage shot:\n"},
            {"type": "image", "data": IMAGE_BASE64, "mime_type": "image/png", "resolution": "high"},
            {"type": "text", "text": "\n\nImage crop:\n"},
            {"type": "image", "data": IMAGE_BASE64, "mime_type": "image/png"}
        ]);
        let encoded: Value = serde_json::from_slice(&encode(&request).unwrap()).unwrap();
        assert_eq!(encoded, expected);
    }

    #[test]
    fn an_image_alone_is_input_enough() {
        let mut request = request();
        request.state = json!("");
        request.images = vec![image(PAGE)];
        request.validate().unwrap();
        let encoded: Value = serde_json::from_slice(&encode(&request).unwrap()).unwrap();
        assert_eq!(
            encoded["input"],
            json!([
                {"type": "text", "text": "Image page:\n"},
                {"type": "image", "data": IMAGE_BASE64, "mime_type": "image/png", "resolution": "low"}
            ])
        );
        request.images.clear();
        assert_eq!(encode(&request), Err(DecisionError::Rejected(EMPTY_INPUT)));
    }

    #[test_case(json!({}), None; "empty")]
    #[test_case(json!({"true": "yes"}), Some(json!({"true_description": "yes"})); "true_only")]
    #[test_case(json!({"false": "no"}), Some(json!({"false_description": "no"})); "false_only")]
    fn noul_criteria_keep_only_the_outcomes_given(criteria: Value, expected: Option<Value>) {
        let encoded = encoded_with("damaged", criteria).unwrap();
        assert_eq!(
            encoded["questions"]["q0"].get("criteria").cloned(),
            expected
        );
    }

    #[test_case(json!({"only": null}); "singleton")]
    #[test_case(json!({" lead": null, "b": null}); "leading_space")]
    #[test_case(json!({"trail ": null, "b": null}); "trailing_space")]
    #[test_case(json!({"tab\there": null, "b": null}); "control_character")]
    #[test_case(json!({"no\u{a0}break": null, "b": null}); "non_ascii_space")]
    #[test_case(json!({"": null, "b": null}); "empty_key")]
    fn rejects_choices_google_refuses(criteria: Value) {
        assert!(matches!(
            encoded_with("queue", criteria),
            Err(DecisionError::Rejected(_))
        ));
    }

    #[test]
    fn choice_keys_keep_internal_spaces_and_unicode() {
        let keys = json!({"wipe with cloth": null, "界": null});
        let encoded = encoded_with("queue", keys).unwrap();
        assert_eq!(
            encoded["questions"]["q1"]["criteria"],
            json!({"wipe with cloth": "", "界": ""})
        );
    }

    #[test]
    fn rejects_an_overlong_choice_key() {
        let mut keys = serde_json::Map::new();
        keys.insert("x".repeat(129), Value::Null);
        keys.insert("b".into(), Value::Null);
        assert!(matches!(
            encoded_with("queue", Value::Object(keys)),
            Err(DecisionError::Rejected(_))
        ));
    }

    #[test]
    fn rejects_an_empty_score_level() {
        assert!(matches!(
            encoded_with("urgency", json!(["", "high"])),
            Err(DecisionError::Rejected(_))
        ));
    }

    #[test_case(json!(""); "empty")]
    #[test_case(json!("x".repeat(MAX_STATE_CHARS + 1)); "over_the_limit")]
    fn rejects_input_google_refuses(state: Value) {
        let mut request = request();
        request.state = state;
        assert!(matches!(encode(&request), Err(DecisionError::Rejected(_))));
    }

    #[test_case(false; "as_sent")]
    #[test_case(true; "with_the_model_named")]
    fn normalizes_fixture(named: bool) {
        let mut response = response();
        let mut expected = normalized();
        if named {
            response["model"] = json!(RESPONSE_MODEL);
            expected.model = RESPONSE_MODEL.into();
        }
        assert_eq!(validated(&response).unwrap(), expected);
    }

    #[test_case("/answers/q0/type", json!("predicate"); "openai_answer_not_accepted")]
    #[test_case("/answers/q1", json!({"type": "noul", "noul": 0.9}); "wrong_kind")]
    #[test_case("/answers/q0/noul", json!(1.1); "noul_above_one")]
    #[test_case("/answers/q0/noul", json!(null); "null_noul")]
    #[test_case("/answers/q1/choice", json!("other"); "unrequested_choice")]
    #[test_case("/answers/q1/probabilities/billing", json!(0.5); "unnormalized_choice")]
    #[test_case("/answers/q1/probabilities", json!({"shipping": 1.0}); "missing_choice_probability")]
    #[test_case("/answers/q2/score", json!(0.5); "wrong_expected_score")]
    #[test_case("/answers/q2/probabilities/0", json!(0.5); "unnormalized_score")]
    #[test_case("/answers/q2/legend", json!({"0": "low", "1": "medium: Blocks one user."}); "missing_level")]
    #[test_case("/usage/total_input_tokens", json!(-1); "negative_usage")]
    #[test_case("/usage", json!({"total_tokens": 96}); "missing_usage")]
    fn rejects_malformed_answers(pointer: &str, replacement: Value) {
        let mut response = response();
        *response.pointer_mut(pointer).unwrap() = replacement;
        assert!(matches!(
            validated(&response),
            Err(DecisionError::Invalid(_))
        ));
    }

    #[test]
    fn a_rewritten_level_names_the_legend() {
        let mut response = response();
        response["answers"]["q2"]["legend"]["1"] = json!("medium");
        assert_eq!(
            validated(&response),
            Err(DecisionError::Invalid(INVALID_LEGEND))
        );
    }

    #[test_case(|answers| { answers.remove("q2"); }; "missing_answer")]
    #[test_case(|answers| { answers.insert("q3".into(), json!({"type": "noul", "noul": 0.5})); }; "extra_answer")]
    #[test_case(|answers| { let answer = answers.remove("q0").unwrap(); answers.insert("damaged".into(), answer); }; "named_by_the_caller")]
    fn requires_exact_positional_keys(change: fn(&mut serde_json::Map<String, Value>)) {
        let mut response = response();
        change(response["answers"].as_object_mut().unwrap());
        assert_eq!(
            validated(&response),
            Err(DecisionError::Invalid(INVALID_KEYS))
        );
    }

    #[test]
    fn rejects_duplicate_answer_keys() {
        let body = r#"{"answers":{"q0":{"type":"noul","noul":0.1},"q0":{"type":"noul","noul":0.2}},"usage":{"total_input_tokens":1,"total_output_tokens":0}}"#;
        assert!(matches!(
            decode(body.as_bytes(), &request()),
            Err(DecisionError::Invalid(_))
        ));
    }

    #[test_case(None, MODEL; "requested_model")]
    #[test_case(Some(RESPONSE_MODEL), RESPONSE_MODEL; "answering_model")]
    fn bills_a_reply_whose_answers_fail(model: Option<&str>, expected: &str) {
        let mut response = response();
        response["answers"] = json!({"q0": "not an answer"});
        if let Some(model) = model {
            response["model"] = json!(model);
        }
        let bytes = serde_json::to_vec(&response).unwrap();
        assert!(decode(&bytes, &request()).is_err());
        assert_eq!(
            billed(&bytes, MODEL),
            Some(Billed {
                model: expected.into(),
                usage: normalized().usage,
            })
        );
    }

    #[test_case(json!({"error": {"code": "safety", "message": "blocked"}}), true; "safety")]
    #[test_case(json!({"error": {"code": "prohibited_content"}}), true; "prohibited_content")]
    #[test_case(json!({"error": {"code": "blocklist"}}), true; "blocklist")]
    #[test_case(json!({"error": {"code": "image_safety"}}), true; "image_safety")]
    #[test_case(json!({"error": {"code": "content_blocked"}}), true; "content_blocked")]
    #[test_case(json!({"error": {"code": 400, "status": "INVALID_ARGUMENT"}}), false; "invalid_argument")]
    #[test_case(json!({"error": {"code": "other"}}), false; "other_code")]
    #[test_case(json!({}), false; "no_error")]
    fn only_safety_codes_are_refusals(body: Value, refused: bool) {
        assert_eq!(is_refusal(&serde_json::to_vec(&body).unwrap()), refused);
    }
}
