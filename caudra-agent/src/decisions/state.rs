use std::sync::LazyLock;

use caudra_decision::wire::{MAX_STATE_CHARS, state_chars};
use caudra_decision::{QuestionType, Questions};
use regex::{Captures, Regex};
use serde_json::{Map, Value};
use thiserror::Error;
use url::Url;

use crate::permissions::review::{redact_text, secret_key};

pub(super) const MAX_STATE_BYTES: usize = 1_500;
const MAX_STATE_DEPTH: usize = 8;
const MAX_UTF8_BYTES: usize = 4;
/// What every feature but the browser may send.
pub(super) const DEFAULT_BUDGET: StateBudget = StateBudget {
    size: StateSize::CompactBytes(MAX_STATE_BYTES),
    nodes: 128,
    string_bytes: 8_192,
};
/// A page's element table and text, as much as the wire takes.
pub(super) const BROWSER_BUDGET: StateBudget = StateBudget {
    size: StateSize::Wire,
    nodes: 8_192,
    string_bytes: MAX_STATE_CHARS * MAX_UTF8_BYTES,
};
const REDACTED: &str = "[redacted]";
static URI_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s\"'`<>]+"#).ok());

/// How much redacted state one request may carry: its size, its values and
/// keys, and the bytes of each string and key before redaction.
pub(super) struct StateBudget {
    size: StateSize,
    nodes: usize,
    string_bytes: usize,
}

enum StateSize {
    /// The bytes of its compact JSON.
    CompactBytes(usize),
    /// What every protocol takes: [`state_chars`] within [`MAX_STATE_CHARS`].
    Wire,
}

impl StateSize {
    fn fits(&self, state: &Value) -> bool {
        match self {
            Self::CompactBytes(bytes) => state.to_string().len() <= *bytes,
            Self::Wire => state_chars(state).is_ok_and(|chars| chars <= MAX_STATE_CHARS),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DecisionStateError {
    #[error("decision state exceeds the bounded context; it was not sent")]
    TooLarge,
}

#[derive(Clone, Debug)]
pub struct DecisionState(Value);

impl DecisionState {
    pub fn new(value: &Value) -> Result<Self, DecisionStateError> {
        Self::within(value, &DEFAULT_BUDGET)
    }

    pub(super) fn within(value: &Value, budget: &StateBudget) -> Result<Self, DecisionStateError> {
        Self::bounded(value, budget, true)
    }

    pub(super) fn label(value: &Value) -> Result<Self, DecisionStateError> {
        Self::bounded(value, &DEFAULT_BUDGET, false)
    }

    fn bounded(
        value: &Value,
        budget: &StateBudget,
        redact_fields: bool,
    ) -> Result<Self, DecisionStateError> {
        let mut nodes = budget.nodes;
        let redacted = redact_value(value, 0, &mut nodes, budget, redact_fields)?;
        if !budget.size.fits(&redacted) {
            return Err(DecisionStateError::TooLarge);
        }
        Ok(Self(redacted))
    }

    pub fn value(&self) -> &Value {
        &self.0
    }
}

fn redact_value(
    value: &Value,
    depth: usize,
    nodes: &mut usize,
    budget: &StateBudget,
    redact_fields: bool,
) -> Result<Value, DecisionStateError> {
    if depth >= MAX_STATE_DEPTH || *nodes == 0 {
        return Err(DecisionStateError::TooLarge);
    }
    *nodes -= 1;
    match value {
        Value::Object(values) => {
            let mut output = Map::new();
            for (key, value) in values {
                if key.len() > budget.string_bytes || *nodes == 0 {
                    return Err(DecisionStateError::TooLarge);
                }
                *nodes -= 1;
                let key = redact_decision_text(key);
                let value = if redact_fields && secret_key(&key) {
                    Value::String(REDACTED.into())
                } else {
                    redact_value(value, depth + 1, nodes, budget, true)?
                };
                output.insert(key, value);
            }
            Ok(Value::Object(output))
        }
        Value::Array(values) => values
            .iter()
            .map(|value| redact_value(value, depth + 1, nodes, budget, true))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::String(value) => {
            if value.len() > budget.string_bytes {
                return Err(DecisionStateError::TooLarge);
            }
            Ok(Value::String(redact_decision_text(value)))
        }
        _ => Ok(value.clone()),
    }
}

pub(crate) fn redact_decision_text(value: &str) -> String {
    let Some(pattern) = URI_PATTERN.as_ref() else {
        return REDACTED.into();
    };
    let text = redact_text(value);
    pattern
        .replace_all(&text, |captures: &Captures<'_>| {
            let uri = &captures[0];
            match Url::parse(uri) {
                Ok(url)
                    if url.username().is_empty()
                        && url.password().is_none()
                        && !url.query_pairs().any(|(key, _)| secret_key(&key)) =>
                {
                    uri.to_owned()
                }
                _ => REDACTED.into(),
            }
        })
        .into_owned()
}

/// Appends `items` to the array at `key` while the state still fits
/// [`DecisionState::new`], so optional evidence is trimmed instead of the
/// whole state being refused. The key is only created for an item that fits.
pub(crate) fn push_fitting(state: &mut Value, key: &str, items: impl IntoIterator<Item = Value>) {
    for item in items {
        let mut candidate = state.clone();
        let Some(object) = candidate.as_object_mut() else {
            return;
        };
        let Value::Array(array) = object
            .entry(key)
            .or_insert_with(|| Value::Array(Vec::new()))
        else {
            return;
        };
        array.push(item);
        if DecisionState::new(&candidate).is_err() {
            return;
        }
        *state = candidate;
    }
}

/// The start of `text`, redacted and at most `limit` bytes. The raw text is
/// cut on whitespace first so redaction sees whole words, and only a bounded
/// prefix of a long prompt is ever scanned.
pub(crate) fn redacted_excerpt(text: &str, limit: usize) -> String {
    let cut = text.floor_char_boundary(limit);
    let raw = if cut < text.len() {
        text[..cut]
            .rsplit_once(char::is_whitespace)
            .map_or("", |(head, _)| head)
    } else {
        text
    };
    let mut excerpt = redact_decision_text(raw);
    excerpt.truncate(excerpt.floor_char_boundary(limit));
    excerpt
}

/// `value` with each string cut to `limit` bytes and redacted on its own, and
/// each secret field's value replaced, so JSON quoting around a string cannot
/// hide a secret from the word-based redaction of its serialized form.
pub(crate) fn redacted_leaves(value: &Value, limit: usize) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                let key = redact_decision_text(key);
                let value = if secret_key(&key) {
                    Value::String(REDACTED.into())
                } else {
                    redacted_leaves(value, limit)
                };
                (key, value)
            })
            .collect(),
        Value::Array(values) => values
            .iter()
            .map(|value| redacted_leaves(value, limit))
            .collect(),
        Value::String(text) => Value::String(redact_decision_text(
            &text[..text.floor_char_boundary(limit)],
        )),
        _ => value.clone(),
    }
}

/// `questions` with the text the engine reads redacted as a state is: the
/// instructions, a predicate's criteria, choice descriptions and score
/// levels. Choice labels stay as they are, since answers name them.
pub(super) fn redacted_questions(questions: &Questions) -> Questions {
    let redacted = |value: &Value| redacted_leaves(value, usize::MAX);
    questions
        .iter()
        .map(|(name, question)| {
            let mut question = question.clone();
            question.instructions = redacted(&question.instructions);
            question.criteria =
                question
                    .criteria
                    .as_ref()
                    .map(|criteria| match (&question.kind, criteria) {
                        (QuestionType::Choice, Value::Object(options)) => options
                            .iter()
                            .map(|(label, description)| (label.clone(), redacted(description)))
                            .collect(),
                        (_, criteria) => redacted(criteria),
                    });
            (name.clone(), question)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::iter;

    use serde_json::{Value, json};
    use test_case::test_case;

    use caudra_decision::Questions;
    use caudra_decision::wire::{MAX_STATE_CHARS, state_chars};

    use super::{
        BROWSER_BUDGET, DecisionState, DecisionStateError, MAX_STATE_BYTES, REDACTED, push_fitting,
        redacted_excerpt, redacted_leaves, redacted_questions,
    };

    const SECRET: &str = "do-not-send-this-value";
    const PAGE_TEXT: &str = "Sign in ";
    const EVIDENCE: &str = "evidence";
    const COMMAND: &str = "cargo build";

    #[test_case(100, true; "trimmed_to_the_cap")]
    #[test_case(MAX_STATE_BYTES, false; "first_item_too_large")]
    fn evidence_fills_the_state_up_to_its_cap(item_bytes: usize, kept: bool) {
        let item = json!("x".repeat(item_bytes));
        let mut state = json!({"command": COMMAND});
        push_fitting(
            &mut state,
            EVIDENCE,
            iter::repeat_n(item.clone(), MAX_STATE_BYTES),
        );
        assert!(DecisionState::new(&state).is_ok());
        assert_eq!(state.get(EVIDENCE).is_some(), kept);
        if kept {
            state[EVIDENCE].as_array_mut().unwrap().push(item);
            assert!(DecisionState::new(&state).is_err());
        }
    }

    #[test_case("fix the build", 64, "fix the build"; "fits")]
    #[test_case("fix the build now", 11, "fix the"; "cut_on_whitespace")]
    #[test_case("refactoring", 4, ""; "no_whitespace_before_the_cut")]
    fn excerpts_keep_whole_words(text: &str, limit: usize, expected: &str) {
        assert_eq!(redacted_excerpt(text, limit), expected);
    }

    #[test]
    fn excerpts_are_redacted_within_the_limit() {
        const LIMIT: usize = 64;
        let text = format!(
            "curl -u {SECRET} https://example.test {}",
            "word ".repeat(100)
        );
        let excerpt = redacted_excerpt(&text, LIMIT);
        assert!(!excerpt.contains(SECRET));
        assert!(excerpt.starts_with("curl -u"));
        assert!(excerpt.len() <= LIMIT);
    }

    #[test_case("api_key"; "api_key")]
    #[test_case("Authorization"; "authorization")]
    #[test_case("private-key"; "private_key")]
    fn credentials_are_redacted_in_nested_values(key: &str) {
        let input = json!({"nested": [{key: SECRET}], "command": "git status"});
        let state = DecisionState::new(&input).unwrap();
        assert_eq!(state.value()["nested"][0][key], REDACTED);
        assert_eq!(state.value()["command"], "git status");
        assert!(!state.value().to_string().contains(SECRET));
    }

    #[test_case("curl -H 'Authorization: Bearer do-not-send-this-value' https://example.com"; "header")]
    #[test_case("TOKEN=do-not-send-this-value command"; "assignment")]
    #[test_case("https://user:do-not-send-this-value@example.com"; "url_credentials")]
    #[test_case("-----BEGIN PRIVATE KEY-----\ndo-not-send-this-value\n-----END PRIVATE KEY-----"; "private_key")]
    fn strings_use_permission_review_redaction(command: &str) {
        let state = DecisionState::new(&json!({"command": command})).unwrap();
        assert!(!state.value().to_string().contains(SECRET));
    }

    #[test_case(json!({"command": format!("make TOKEN={SECRET}")}); "assignment_in_a_quoted_string")]
    #[test_case(json!({"nested": [{"api_key": SECRET}]}); "secret_field")]
    fn serialized_leaves_never_carry_a_secret(input: Value) {
        const LIMIT: usize = 256;
        assert!(!redacted_leaves(&input, LIMIT).to_string().contains(SECRET));
    }

    #[test_case("postgresql"; "postgres")]
    #[test_case("mysql"; "mysql")]
    #[test_case("redis"; "redis")]
    #[test_case("mongodb+srv"; "mongodb")]
    #[test_case("ssh"; "ssh")]
    fn non_http_uri_credentials_never_leave_state(scheme: &str) {
        let uri = format!("{scheme}://alice:{SECRET}@db.example/app");
        let input = json!({"database_url": uri, "command": format!("connect '{uri}'")});
        let state = DecisionState::new(&input).unwrap();
        assert!(!state.value().to_string().contains(SECRET));
        assert_eq!(state.value()["database_url"], REDACTED);
    }

    #[test]
    fn non_http_uri_secret_query_is_redacted() {
        let state =
            DecisionState::new(&json!({"url": format!("postgresql://db/app?password={SECRET}")}))
                .unwrap();
        assert_eq!(state.value()["url"], REDACTED);
    }

    #[test]
    fn oversized_state_is_not_silently_truncated() {
        let input = json!({"command": "x".repeat(MAX_STATE_BYTES)});
        assert_eq!(
            DecisionState::new(&input).unwrap_err(),
            DecisionStateError::TooLarge
        );
    }

    #[test]
    fn escaped_size_is_bounded() {
        let input = json!({"command": "\n".repeat(MAX_STATE_BYTES / 2)});
        assert_eq!(
            DecisionState::new(&input).unwrap_err(),
            DecisionStateError::TooLarge
        );
    }

    #[test_case(0, true; "at_the_wire_limit")]
    #[test_case(1, false; "past_the_wire_limit")]
    fn the_browser_budget_is_the_wire_limit(over: usize, fits: bool) {
        let padding = MAX_STATE_CHARS + over - state_chars(&json!({"page": ""})).unwrap();
        let page: String = PAGE_TEXT.chars().cycle().take(padding).collect();
        let state = json!({"page": page});
        assert_eq!(DecisionState::within(&state, &BROWSER_BUDGET).is_ok(), fits);
    }

    #[test]
    fn choice_labels_survive_question_redaction() {
        let questions: Questions = serde_json::from_value(json!({
            "target": {
                "type": "choice",
                "instructions": format!("Which one? TOKEN={SECRET}"),
                "criteria": {"e1": format!("Sign in TOKEN={SECRET}"), "none": null}
            }
        }))
        .unwrap();
        let redacted = redacted_questions(&questions);
        assert!(!serde_json::to_string(&redacted).unwrap().contains(SECRET));
        let options = redacted["target"].criteria.as_ref().unwrap();
        let options = options.as_object().unwrap();
        assert!(options.keys().eq(["e1", "none"]));
        assert_eq!(options["none"], Value::Null);
    }

    #[test]
    fn deep_values_are_rejected() {
        let mut input = json!("git status");
        for _ in 0..super::MAX_STATE_DEPTH {
            input = json!([input]);
        }
        assert_eq!(
            DecisionState::new(&input).unwrap_err(),
            DecisionStateError::TooLarge
        );
    }
}
