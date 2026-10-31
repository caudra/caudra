//! A JSON object or array a snippet printed or returned, read back to a value so the `code` card
//! can draw it as a tree. `console.log` writes an object or an array as JSON, and anything that is
//! not one whole JSON object or array stays text.

use serde_json::Value;

const OPENERS: [char; 2] = ['{', '['];

/// `text` as an object or an array with something in it, when that is all it holds.
pub(crate) fn tree(text: &str) -> Option<Value> {
    let text = text.trim();
    if !text.starts_with(OPENERS) {
        return None;
    }
    serde_json::from_str(text).ok().filter(|value| match value {
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    /// serde_json's own nesting limit, past which a print stays text rather than exhausting the
    /// stack.
    const NESTING_LIMIT: usize = 128;

    #[test_case("{\"runtime\":\"workcell\",\"ok\":false,\"commands\":[{\"id\":\"bash\",\"version\":null}]}", json!({"runtime": "workcell", "ok": false, "commands": [{"id": "bash", "version": null}]}) ; "one_line_json")]
    #[test_case("{\n  \"a\": true,\n  \"b\": [1, 2.5, -3e+20]\n}", json!({"a": true, "b": [1, 2.5, -3e20]}) ; "indented_json")]
    #[test_case(r#"["\ud83d\ude00", "a\/b"]"#, json!(["😀", "a/b"]) ; "json_escapes")]
    #[test_case("  [1, 2]\n", json!([1, 2]) ; "surrounding_space")]
    #[test_case("{\"café\": \"界\"}", json!({"café": "界"}) ; "unicode_stays")]
    fn a_printed_value_reads_back(text: &str, expected: Value) {
        assert_eq!(tree(text), Some(expected));
    }

    #[test_case("plain words" ; "text")]
    #[test_case("42" ; "a_scalar")]
    #[test_case("[]" ; "an_empty_list")]
    #[test_case("{}" ; "an_empty_object")]
    #[test_case("{'a': 1}" ; "single_quotes")]
    #[test_case("[1, 2,]" ; "a_trailing_comma")]
    #[test_case("[1, 2] and more" ; "trailing_words")]
    #[test_case("[1, 2]\n[3]" ; "two_values")]
    #[test_case("[\"open" ; "an_unclosed_string")]
    #[test_case(r#"["\ud83d"]"#; "a_lone_surrogate")]
    fn anything_else_stays_text(text: &str) {
        assert_eq!(tree(text), None);
    }

    #[test]
    fn a_print_too_deep_stays_text() {
        let depth = NESTING_LIMIT + 1;
        let deep = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(tree(&deep), None);
    }
}
