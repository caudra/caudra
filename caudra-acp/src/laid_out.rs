//! The `code` snippets a call ran, laid out for reading, which a client shows
//! in place of the source as written. Computed as the update is sent, never
//! stored: a client that does not know the field draws the source as before.

use caudra_agent::ToolOutput;
use caudra_agent::code::CODE_LANGUAGE;
use caudra_agent::types::ToolInput;
use caudra_format::format_snippet;
use serde_json::{Map, Value};

pub(crate) const LAID_OUT: &str = "laidOut";
/// The most bytes of snippets, as written and laid out, one update carries.
/// Past it the rest show as written.
const MAX_BYTES: usize = 64 * 1024;

/// Every snippet `input` and `output` name that reads differently laid out,
/// by its text as written, else `None`.
pub(crate) fn laid_out(input: Option<&ToolInput>, output: Option<&ToolOutput>) -> Option<Value> {
    let mut sources = Vec::new();
    if let Some(input) = input {
        input_snippet(input, &mut sources);
    }
    if let Some(output) = output {
        output_snippets(output, &mut sources);
    }
    let mut snippets = Map::new();
    let mut bytes = 0;
    for source in sources {
        if snippets.contains_key(source) {
            continue;
        }
        let Some(laid_out) = format_snippet(source) else {
            continue;
        };
        bytes += source.len() + laid_out.len();
        if bytes > MAX_BYTES {
            break;
        }
        snippets.insert(source.to_owned(), laid_out.into());
    }
    (!snippets.is_empty()).then_some(Value::Object(snippets))
}

fn input_snippet<'a>(input: &'a ToolInput, sources: &mut Vec<&'a str>) {
    if let ToolInput::Code { language, code } = input
        && language == CODE_LANGUAGE
    {
        sources.push(code);
    }
}

fn output_snippets<'a>(output: &'a ToolOutput, sources: &mut Vec<&'a str>) {
    match output {
        ToolOutput::Code(snippet) => {
            sources.push(&snippet.code);
            for hosted in snippet
                .calls
                .iter()
                .filter_map(|call| call.hosted.as_deref())
            {
                nested(hosted.input.as_ref(), hosted.output.as_ref(), sources);
            }
        }
        ToolOutput::Batch { entries, .. } => {
            for entry in entries {
                nested(entry.input.as_ref(), entry.output.as_ref(), sources);
            }
        }
        _ => {}
    }
}

fn nested<'a>(
    input: Option<&'a ToolInput>,
    output: Option<&'a ToolOutput>,
    sources: &mut Vec<&'a str>,
) {
    if let Some(input) = input {
        input_snippet(input, sources);
    }
    if let Some(output) = output {
        output_snippets(output, sources);
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::ToolOutput;
    use caudra_agent::code::CODE_LANGUAGE;
    use caudra_agent::types::ToolInput;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::laid_out;

    const CRAMMED: &str = "const n = await count({ open: true }); return n";
    const SHOWN: &str = "const n = await count({ open: true });\nreturn n;";
    const OTHER: &str = "const xs = []; return xs";
    const OTHER_SHOWN: &str = "const xs = [];\nreturn xs;";

    fn snippet(code: &str) -> Value {
        json!({ "Code": { "code": code, "outcome": { "status": "completed" } } })
    }

    fn code_input(code: &str) -> Value {
        json!({ "Code": { "language": CODE_LANGUAGE, "code": code } })
    }

    fn hosting(code: &str, input: Value, output: Value) -> Value {
        let hosted = json!({ "tool": "batch", "input": input, "output": output });
        json!({ "Code": { "code": code, "outcome": { "status": "completed" }, "calls": [
            { "server": "tools", "tool": "batch", "input": {}, "status": "success", "hosted": hosted }
        ] } })
    }

    fn batch(input: Value) -> Value {
        json!({ "Batch": { "text": "", "entries": [
            { "tool": "code", "summary": "", "status": "Success", "input": input }
        ] } })
    }

    fn output(value: Value) -> ToolOutput {
        serde_json::from_value(value).unwrap()
    }

    #[test_case(snippet(CRAMMED), json!({ CRAMMED: SHOWN }); "a_snippet")]
    #[test_case(snippet(SHOWN), Value::Null; "a_snippet_laid_out_already")]
    #[test_case(snippet("return {"), Value::Null; "a_snippet_that_does_not_parse")]
    #[test_case(batch(code_input(CRAMMED)), json!({ CRAMMED: SHOWN }); "a_snippet_in_a_batch")]
    #[test_case(hosting(CRAMMED, code_input(OTHER), batch(code_input(OTHER))), json!({ CRAMMED: SHOWN, OTHER: OTHER_SHOWN }); "every_depth_once")]
    fn an_output_carries_its_snippets_laid_out(value: Value, expected: Value) {
        assert_eq!(
            laid_out(None, Some(&output(value))).unwrap_or_default(),
            expected
        );
    }

    #[test_case("typescript", true; "a_snippet")]
    #[test_case("bash", false; "a_command")]
    fn an_input_carries_only_a_snippet(language: &str, carried: bool) {
        let input = ToolInput::Code {
            language: language.into(),
            code: CRAMMED.into(),
        };
        assert_eq!(laid_out(Some(&input), None).is_some(), carried);
    }

    #[test]
    fn snippets_past_the_budget_show_as_written() {
        let entries: Vec<_> = (0..2_000)
            .map(|index| json!({ "tool": "code", "summary": "", "status": "Success", "input": code_input(&format!("const v{index} = {{ a: 1 }}; return v{index}")) }))
            .collect();
        let carried = laid_out(
            None,
            Some(&output(
                json!({ "Batch": { "text": "", "entries": entries } }),
            )),
        )
        .unwrap();
        let bytes: usize = carried
            .as_object()
            .unwrap()
            .iter()
            .map(|(written, shown)| written.len() + shown.as_str().unwrap().len())
            .sum();
        assert!(bytes <= super::MAX_BYTES);
    }
}
