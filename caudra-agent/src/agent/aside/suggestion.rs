//! A suggested answer to a pending question form: the canned request, the
//! schema its reply must match, built from the form's options, and the
//! reading of the reply. The schema rides in the question, so the side
//! question's tools, and the conversation's cached prefix, stay as they are.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SUGGEST_HEADER: &str = "Suggest an answer";
const SUGGEST_PROMPT: &str = "Suggest how I should answer the question form above. I will \
review the suggestion and can change it, and nothing is submitted until I do.

For each question, pick the offered options that fit, using their labels exactly. When none fits, \
or the question takes a typed answer, write a short answer in `custom`. It goes to the agent as my \
own answer, so it must make sense without this conversation. Leave out a question you have no \
basis to answer. `question` is the number after `About:`.

Reply with exactly one fenced ```json block that matches this JSON schema, and nothing after it. \
Put your reasoning, in a sentence or two, in `why`.";
const REPAIR_PREFIX: &str = "That reply does not match the schema:";
const REPAIR_SUFFIX: &str = "Reply again with only the corrected fenced ```json block.";
const FENCE: &str = "```";
const JSON_FENCE_LANGUAGE: &str = "json";
const NO_JSON: &str = "the reply holds no JSON";
const MAX_SCHEMA_ERRORS: usize = 8;
/// A typed answer holds more than whitespace.
const NONBLANK: &str = "\\S";
const REPEATED_PREFIX: &str = "question ";
const REPEATED_SUFFIX: &str = " is answered more than once; answer each question at most once";

/// What the form asks, question by question, numbered from 1 as its
/// clarification context numbers them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestForm {
    pub questions: Vec<SuggestQuestion>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestQuestion {
    /// The options a pick may name, in the form's order.
    #[serde(default)]
    pub labels: Vec<String>,
    /// More than one option may be picked.
    #[serde(default)]
    pub multiple: bool,
    /// The question takes a typed answer rather than options.
    #[serde(default)]
    pub typed: bool,
}

/// A reply that matched the form's schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub answers: Vec<SuggestedAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedAnswer {
    pub question: usize,
    #[serde(default)]
    pub pick: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
}

impl SuggestQuestion {
    fn answer_schema(&self, number: usize) -> Value {
        if self.typed || self.labels.is_empty() {
            return json!({
                "type": "object",
                "properties": {
                    "question": { "const": number },
                    "custom": { "type": "string", "pattern": NONBLANK },
                },
                "required": ["question", "custom"],
                "additionalProperties": false,
            });
        }
        let mut pick = json!({
            "type": "array",
            "items": { "enum": self.labels },
            "uniqueItems": true,
        });
        if !self.multiple {
            pick["maxItems"] = json!(1);
        }
        json!({
            "type": "object",
            "properties": {
                "question": { "const": number },
                "pick": pick,
                "custom": { "type": ["string", "null"] },
            },
            "required": ["question"],
            "anyOf": [
                { "required": ["pick"], "properties": { "pick": { "minItems": 1 } } },
                { "required": ["custom"], "properties": { "custom": { "type": "string", "pattern": NONBLANK } } },
            ],
            "additionalProperties": false,
        })
    }
}

impl SuggestForm {
    /// What a reply must match: an answer per question it answers, each
    /// picking only offered labels, and an optional reason.
    pub fn schema(&self) -> Value {
        let answers: Vec<Value> = self
            .questions
            .iter()
            .enumerate()
            .map(|(index, question)| question.answer_schema(index + 1))
            .collect();
        json!({
            "type": "object",
            "properties": {
                "answers": { "type": "array", "items": { "oneOf": answers } },
                "why": { "type": "string" },
            },
            "required": ["answers"],
            "additionalProperties": false,
        })
    }

    /// The question a suggestion asks, with the schema its reply must match.
    pub fn question(&self) -> String {
        let schema = serde_json::to_string_pretty(&self.schema()).unwrap_or_default();
        format!("{SUGGEST_PROMPT}\n\n{FENCE}{JSON_FENCE_LANGUAGE}\n{schema}\n{FENCE}")
    }

    /// The suggestion `reply` makes, or why it matches no schema.
    pub fn read(&self, reply: &str) -> Result<Suggestion, Vec<String>> {
        let value: Value = serde_json::from_str(last_json_block(reply))
            .map_err(|error| vec![format!("{NO_JSON}: {error}")])?;
        let validator =
            jsonschema::validator_for(&self.schema()).map_err(|error| vec![error.to_string()])?;
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .take(MAX_SCHEMA_ERRORS)
            .map(|error| error.to_string())
            .collect();
        if !errors.is_empty() {
            return Err(errors);
        }
        let suggestion: Suggestion =
            serde_json::from_value(value).map_err(|error| vec![error.to_string()])?;
        let mut seen = HashSet::new();
        let repeated: Vec<String> = suggestion
            .answers
            .iter()
            .filter(|answer| !seen.insert(answer.question))
            .map(|answer| format!("{REPEATED_PREFIX}{}{REPEATED_SUFFIX}", answer.question))
            .collect();
        match repeated.is_empty() {
            true => Ok(suggestion),
            false => Err(repeated),
        }
    }
}

/// The follow-up that asks once more for a reply `errors` refused.
pub fn repair_question(errors: &[String]) -> String {
    format!("{REPAIR_PREFIX}\n{}\n\n{REPAIR_SUFFIX}", errors.join("\n"))
}

/// The last fenced block of `reply`, its language line dropped, or the whole
/// reply when it fences nothing.
fn last_json_block(reply: &str) -> &str {
    let fenced = reply.split(FENCE).skip(1).step_by(2).last();
    let Some(block) = fenced else {
        return reply.trim();
    };
    match block.split_once('\n') {
        Some((language, body))
            if language.trim().is_empty()
                || language.trim().eq_ignore_ascii_case(JSON_FENCE_LANGUAGE) =>
        {
            body
        }
        _ => block,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const DATABASE: &str = "PostgreSQL";
    const OTHER_DATABASE: &str = "SQLite";
    const REGION: &str = "eu-west";
    const CUSTOM: &str = "Whichever the team already runs";
    const WHY: &str = "The repo already ships a migration for it.";

    fn form() -> SuggestForm {
        SuggestForm {
            questions: vec![
                SuggestQuestion {
                    labels: vec![OTHER_DATABASE.into(), DATABASE.into()],
                    multiple: false,
                    typed: false,
                },
                SuggestQuestion {
                    labels: vec![REGION.into(), "us-east".into()],
                    multiple: true,
                    typed: false,
                },
                SuggestQuestion {
                    typed: true,
                    ..SuggestQuestion::default()
                },
            ],
        }
    }

    fn fenced(value: &Value) -> String {
        format!("Here it is.\n\n```json\n{value}\n```\n")
    }

    #[test]
    fn a_reply_that_matches_is_read() {
        let reply = json!({
            "answers": [
                { "question": 1, "pick": [DATABASE] },
                { "question": 2, "pick": [REGION, "us-east"], "custom": null },
                { "question": 3, "custom": CUSTOM },
            ],
            "why": WHY,
        });
        let suggestion = form().read(&fenced(&reply)).unwrap();
        assert_eq!(suggestion.why.as_deref(), Some(WHY));
        assert_eq!(suggestion.answers[0].pick, [DATABASE]);
        assert_eq!(suggestion.answers[2].custom.as_deref(), Some(CUSTOM));
    }

    #[test_case(json!({ "answers": [{ "question": 1, "pick": ["MySQL"] }] }) ; "unoffered_label")]
    #[test_case(json!({ "answers": [{ "question": 1, "pick": [DATABASE, OTHER_DATABASE] }] }) ; "two_picks_on_a_single_choice")]
    #[test_case(json!({ "answers": [{ "question": 3, "pick": [DATABASE] }] }) ; "a_pick_on_a_typed_question")]
    #[test_case(json!({ "answers": [{ "question": 4, "custom": CUSTOM }] }) ; "no_such_question")]
    #[test_case(json!({ "answers": [{ "question": 1 }] }) ; "neither_pick_nor_custom")]
    #[test_case(json!({ "answers": [], "extra": true }) ; "unknown_field")]
    #[test_case(json!({ "answers": [{ "question": 3, "custom": "  " }] }) ; "a_blank_typed_answer")]
    #[test_case(json!({ "answers": [{ "question": 1, "custom": " " }] }) ; "blank_words_instead_of_a_pick")]
    fn a_reply_off_the_schema_is_refused(reply: Value) {
        let errors = form().read(&fenced(&reply)).unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn a_question_answered_twice_is_refused() {
        let reply = json!({
            "answers": [
                { "question": 1, "pick": [DATABASE] },
                { "question": 1, "pick": [OTHER_DATABASE] },
            ],
        });
        let errors = form().read(&fenced(&reply)).unwrap_err();
        assert_eq!(errors, [format!("{REPEATED_PREFIX}1{REPEATED_SUFFIX}")]);
    }

    #[test_case("no json here" ; "prose")]
    #[test_case("```json\n{\"answers\": [\n```" ; "cut_off")]
    fn a_reply_without_json_says_so(reply: &str) {
        let errors = form().read(reply).unwrap_err();
        assert!(errors[0].starts_with(NO_JSON), "{errors:?}");
    }

    #[test_case("```\n{\"answers\": []}\n```" ; "unlabelled_fence")]
    #[test_case("{\"answers\": []}" ; "bare")]
    #[test_case("```json\n{\"answers\": [1]}\n```\nthen\n```json\n{\"answers\": []}\n```" ; "the_last_block_wins")]
    fn the_last_block_is_read(reply: &str) {
        assert_eq!(form().read(reply).unwrap().answers, []);
    }

    #[test]
    fn the_question_carries_the_offered_labels() {
        let question = form().question();
        for label in [DATABASE, OTHER_DATABASE, REGION] {
            assert!(question.contains(label), "{label}");
        }
    }

    #[test]
    fn a_repair_quotes_the_errors() {
        let errors = vec![NO_JSON.to_owned()];
        assert!(repair_question(&errors).contains(NO_JSON));
    }
}
