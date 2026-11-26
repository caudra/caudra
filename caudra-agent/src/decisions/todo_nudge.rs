//! Asks the engine whether a user request needs several distinct steps: work
//! a todo list helps track, so the todo-list reminder may come sooner.

use serde_json::{Map, Value};

use super::question_tool_nudge::{excerpt, sole_noul};
use super::{DecisionOutcome, DecisionState, redact_decision_text};
use crate::memory::search::significant_words;

pub(crate) const QUESTION: &str = "todo_list_warranted";
const USER_REQUEST_KEY: &str = "user_request";
const PREVIOUS_REQUEST_KEY: &str = "previous_request";
const USER_REQUEST_BYTES: usize = 480;
const USER_REQUEST_HEAD_BYTES: usize = 160;
const PREVIOUS_REQUEST_BYTES: usize = 320;
const PREVIOUS_REQUEST_HEAD_BYTES: usize = 120;
const SHORT_REQUEST_WORDS: usize = 3;

/// The request state, `None` for an empty request. The request before it goes
/// along only when this one is too short to say what the work is, as a
/// "go ahead" is.
pub(crate) fn state(user_request: &str, previous_request: Option<&str>) -> Option<DecisionState> {
    if user_request.trim().is_empty() {
        return None;
    }
    let mut fields = Map::new();
    fields.insert(
        USER_REQUEST_KEY.into(),
        Value::String(excerpt(
            &redact_decision_text(user_request),
            USER_REQUEST_BYTES,
            USER_REQUEST_HEAD_BYTES,
        )),
    );
    if let Some(previous) = previous_request
        .filter(|previous| !previous.trim().is_empty())
        .filter(|_| significant_words(user_request).len() <= SHORT_REQUEST_WORDS)
    {
        fields.insert(
            PREVIOUS_REQUEST_KEY.into(),
            Value::String(excerpt(
                &redact_decision_text(previous),
                PREVIOUS_REQUEST_BYTES,
                PREVIOUS_REQUEST_HEAD_BYTES,
            )),
        );
    }
    DecisionState::new(&Value::Object(fields)).ok()
}

pub(crate) fn probability(outcome: &DecisionOutcome) -> Option<f64> {
    sole_noul(outcome, QUESTION)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{PREVIOUS_REQUEST_KEY, USER_REQUEST_KEY, state};
    use crate::decisions::state::MAX_STATE_BYTES;

    const REQUEST: &str = "Add a dry-run flag to sync, document it, and test it.";
    const SHORT: &str = "go ahead";
    const PREVIOUS: &str = "Migrate the storage layer and update its callers.";
    const SECRET: &str = "never-send-this-value";

    #[test_case("" ; "empty")]
    #[test_case("  \n" ; "blank")]
    fn nothing_is_sent_without_a_request(request: &str) {
        assert!(state(request, Some(PREVIOUS)).is_none());
    }

    #[test_case(SHORT, Some(PREVIOUS), true ; "short_request_carries_the_previous")]
    #[test_case(REQUEST, Some(PREVIOUS), false ; "full_request_stands_alone")]
    #[test_case(SHORT, None, false ; "no_previous_request")]
    #[test_case(SHORT, Some(" "), false ; "blank_previous_request")]
    fn previous_request_goes_only_with_a_short_one(
        request: &str,
        previous: Option<&str>,
        expected: bool,
    ) {
        let state = state(request, previous).unwrap();
        assert_eq!(state.value()[USER_REQUEST_KEY], request);
        assert_eq!(state.value().get(PREVIOUS_REQUEST_KEY).is_some(), expected);
    }

    #[test]
    fn long_text_is_redacted_and_kept_within_the_state_limit() {
        let filler = SECRET.repeat(MAX_STATE_BYTES);
        let request = format!("{REQUEST} TOKEN={filler}");
        let encoded = state(&request, Some(&request)).unwrap().value().to_string();

        assert!(encoded.len() <= MAX_STATE_BYTES);
        assert!(!encoded.contains(SECRET));
    }
}
