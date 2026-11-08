//! Whether what a snippet printed or ended on only repeats what one of its calls answered, so the
//! card can show that call's own card open beside the dump, which it draws folded to a tree. The
//! model's text is never changed.
//!
//! Only an object or an array counts, printed by `console.log` as one line of JSON, since that is
//! what folds to a tree. Values compare as JSON: a number by its value, so `1.0` repeats `1`, and
//! an integer the runtime handed over as a decimal string repeats that integer.

use std::iter;

use serde_json::{Map, Number, Value};

const LINE_BREAK: char = '\n';

/// What one call answered, by its index among the run's calls.
pub type Answer = (usize, Value);

/// The calls whose answers `stdout` prints and nothing else, in the order first printed. Empty
/// when any of it is something else.
pub fn printed_repeats(stdout: &str, answers: &[Answer]) -> Vec<usize> {
    let text = stdout.strip_suffix(LINE_BREAK).unwrap_or(stdout);
    if text.is_empty() {
        return Vec::new();
    }
    let mut calls = Vec::new();
    for line in text.split(LINE_BREAK) {
        let Some(call) = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|printed| repeated(&printed, answers))
        else {
            return Vec::new();
        };
        if !calls.contains(&call) {
            calls.push(call);
        }
    }
    calls
}

/// The call whose answer the snippet ended on, when it ended on nothing else.
pub fn result_repeats(result: &Value, answers: &[Answer]) -> Option<usize> {
    repeated(result, answers)
}

fn repeated(value: &Value, answers: &[Answer]) -> Option<usize> {
    candidates(answers)
        .find(|(_, answer)| same(answer, value))
        .map(|(call, _)| call)
}

/// Each answer whole and each of an object's fields, as `const { hits } = await …` keeps one,
/// when it is an object or an array with something in it. A scalar print says something of its
/// own.
fn candidates(answers: &[Answer]) -> impl Iterator<Item = (usize, &Value)> {
    answers
        .iter()
        .flat_map(|(call, value)| {
            let fields = value.as_object().into_iter().flat_map(Map::values);
            iter::once(value)
                .chain(fields)
                .map(move |value| (*call, value))
        })
        .filter(|(_, value)| is_tree(value))
}

fn is_tree(value: &Value) -> bool {
    match value {
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => false,
    }
}

/// Whether `printed` is `answer` as the snippet saw it.
fn same(answer: &Value, printed: &Value) -> bool {
    match (answer, printed) {
        (Value::Number(answer), Value::Number(printed)) => same_number(answer, printed),
        (Value::Number(answer), Value::String(printed)) => answer.to_string() == *printed,
        (Value::Array(answer), Value::Array(printed)) => {
            answer.len() == printed.len()
                && answer
                    .iter()
                    .zip(printed)
                    .all(|(answer, printed)| same(answer, printed))
        }
        (Value::Object(answer), Value::Object(printed)) => {
            answer.len() == printed.len()
                && answer.iter().all(|(key, answer)| {
                    printed
                        .get(key)
                        .is_some_and(|printed| same(answer, printed))
                })
        }
        (answer, printed) => answer == printed,
    }
}

fn same_number(answer: &Number, printed: &Number) -> bool {
    answer == printed
        || answer
            .as_f64()
            .is_some_and(|value| Some(value) == printed.as_f64())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const ENVIRONMENT: usize = 0;
    const SEARCH: usize = 1;
    const NOT_A_REPEAT: &str = "the print says something the calls did not answer";

    fn answers() -> Vec<Answer> {
        vec![
            (
                ENVIRONMENT,
                json!({"runtime": "workcell", "commands": [{"id": "bash", "size": 1.0}]}),
            ),
            (
                SEARCH,
                json!({"summary": "1 hit", "hits": [{"ref": "a", "id": 9_007_199_254_740_993_u64}]}),
            ),
        ]
    }

    #[test_case("{\"runtime\":\"workcell\",\"commands\":[{\"id\":\"bash\",\"size\":1}]}\n", vec![ENVIRONMENT] ; "a_whole_answer")]
    #[test_case("[{\"ref\":\"a\",\"id\":\"9007199254740993\"}]\n", vec![SEARCH] ; "a_field_with_a_large_integer")]
    #[test_case(
        "[{\"id\":\"bash\",\"size\":1}]\n{\"summary\":\"1 hit\",\"hits\":[{\"ref\":\"a\",\"id\":\"9007199254740993\"}]}\n",
        vec![ENVIRONMENT, SEARCH] ;
        "two_prints_in_order"
    )]
    #[test_case(
        "[{\"id\":\"bash\",\"size\":1}]\n[{\"id\":\"bash\",\"size\":1}]",
        vec![ENVIRONMENT] ;
        "a_repeat_counts_once"
    )]
    fn a_print_of_answers_repeats_them(stdout: &str, expected: Vec<usize>) {
        assert_eq!(printed_repeats(stdout, &answers()), expected);
    }

    #[test_case("1 hit\n" ; "a_scalar_field")]
    #[test_case("found [{\"id\":\"bash\",\"size\":1}]\n" ; "a_formatted_print")]
    #[test_case("[{\"id\":\"bash\",\"size\":1}]\ndone\n" ; "trailing_words")]
    #[test_case("[{\"id\":\"bash\"}]\n" ; "a_field_left_out")]
    #[test_case("2\n" ; "a_count")]
    #[test_case("" ; "nothing")]
    fn anything_else_is_no_repeat(stdout: &str) {
        assert!(
            printed_repeats(stdout, &answers()).is_empty(),
            "{NOT_A_REPEAT}"
        );
    }

    #[test]
    fn a_text_answer_is_no_repeat() {
        let answers = vec![(ENVIRONMENT, json!("line one\nline 'two'"))];
        assert!(
            printed_repeats("line one\nline 'two'\n", &answers).is_empty(),
            "{NOT_A_REPEAT}"
        );
    }

    #[test_case(json!([{"id": "bash", "size": 1}]), Some(ENVIRONMENT) ; "a_field")]
    #[test_case(json!({"summary": "1 hit", "hits": [{"ref": "a", "id": "9007199254740993"}]}), Some(SEARCH) ; "a_whole_answer")]
    #[test_case(json!("1 hit"), None ; "a_scalar")]
    #[test_case(json!(null), None ; "nothing")]
    fn an_ending_value_repeats_an_answer(result: Value, expected: Option<usize>) {
        assert_eq!(result_repeats(&result, &answers()), expected);
    }
}
