use serde_json::json;
use test_case::test_case;

use super::*;

const SEED: u64 = 42;
const TEXT: &str = "Hello, World";
const PADDED: &str = "  hi  ";

/// A firing's handles with `TEXT` as handle 0, a JSON structure as handle 1 and `PADDED` as
/// handle 2, and their tokens.
fn handles() -> (Handles, [String; 3]) {
    let mut handles = Handles::new(SEED);
    let tokens = [
        handles.adopt(Untrusted::text(TEXT)),
        handles.adopt(Untrusted::Json(json!({
            "state": "failure",
            "count": 3,
            "ok": false,
            "labels": ["bug", "ci"],
            "runs": [{ "name": "ci" }, { "name": "nightly" }],
            "missing": null,
        }))),
        handles.adopt(Untrusted::text(PADDED)),
    ];
    (handles, tokens)
}

fn text_of(handles: &Handles, reply: &Value) -> String {
    let token = reply[HANDLE_TAG]
        .as_str()
        .expect("a method answers a handle");
    handles
        .get(token)
        .expect("the handle resolves")
        .to_text()
        .into_owned()
}

#[test]
fn resolve_reads_tokens_as_their_text_and_reports_taint() {
    let (handles, [text, ..]) = handles();
    assert_eq!(
        handles.resolve(&format!("> {text}!")),
        Ok(Resolved {
            text: format!("> {TEXT}!"),
            untrusted: true,
        })
    );
    assert_eq!(
        handles.resolve("plain"),
        Ok(Resolved {
            text: "plain".to_owned(),
            untrusted: false,
        })
    );
}

#[test]
fn a_json_stringify_token_resolves_json_escaped() {
    let mut handles = Handles::new(SEED);
    let token = handles.adopt(Untrusted::text("say \"hi\"\n"));
    let escaped = token.replace(TOKEN_OPEN, &TOKEN_OPEN_JSON.to_string());
    let resolved = handles
        .resolve(&format!("{{\"t\":\"{escaped}\"}}"))
        .expect("resolves");
    assert!(resolved.untrusted);
    assert_eq!(
        serde_json::from_str::<Value>(&resolved.text).expect("stays JSON"),
        json!({ "t": "say \"hi\"\n" })
    );
}

#[test_case(|token: &str| token[..token.len() - 3].to_owned(); "a_cut_token")]
#[test_case(|token: &str| token[3..].to_owned(); "a_token_without_its_opener")]
#[test_case(|token: &str| token.replacen(|c: char| c.is_ascii_hexdigit(), "g", 1); "an_altered_nonce")]
#[test_case(|_: &str| format!("{TOKEN_OPEN}0000000000000000:0{TOKEN_CLOSE}"); "a_token_of_another_nonce")]
#[test_case(|token: &str| token.replace(":0", ":9"); "an_unknown_id")]
#[test_case(|_: &str| TOKEN_CLOSE.to_string(); "a_stray_closer")]
fn broken_tokens_never_resolve(mangle: fn(&str) -> String) {
    let (handles, [text, ..]) = handles();
    assert_eq!(handles.resolve(&mangle(&text)), Err(BrokenToken));
}

#[test]
fn nonces_differ_per_seed_and_repeat_for_the_same_seed() {
    let token = |seed: u64| Handles::new(seed).adopt(Untrusted::text(TEXT));
    assert_eq!(token(SEED), token(SEED));
    assert_ne!(token(SEED), token(SEED + 1));
    let foreign = token(SEED + 1);
    assert_eq!(handles().0.resolve(&foreign), Err(BrokenToken));
}

#[test]
fn host_text_loses_its_delimiters() {
    assert_eq!(
        plain_text(&format!("a{TOKEN_OPEN}b{TOKEN_CLOSE}c{TOKEN_OPEN_JSON}")),
        format!("a{DELIMITER_REPLACEMENT}b{DELIMITER_REPLACEMENT}c{DELIMITER_REPLACEMENT}")
    );
}

#[test]
fn untrusted_content_that_looks_like_a_token_is_not_reparsed() {
    let mut handles = Handles::new(SEED);
    let first = handles.adopt(Untrusted::text(TEXT));
    let mimic = handles.adopt(Untrusted::text(first.clone()));
    assert_eq!(
        handles.resolve(&mimic).map(|resolved| resolved.text),
        Ok(first)
    );
}

#[test]
fn tagged_json_becomes_handles_and_back() {
    let mut handles = Handles::new(SEED);
    let stored = json!({
        "title": { UNTRUSTED_TAG: TEXT },
        "line": { TEXT_TAG: ["Title: ", { UNTRUSTED_TAG: TEXT }] },
        "$$key": 1,
        "plain": format!("x{TOKEN_OPEN}"),
    });
    let adopted = handles.adopt_tagged(&stored);
    let title = adopted["title"][HANDLE_TAG]
        .as_str()
        .expect("a handle")
        .to_owned();
    assert_eq!(adopted["$key"], json!(1));
    assert_eq!(adopted["plain"], json!(format!("x{DELIMITER_REPLACEMENT}")));
    let written = json!({
        "title": title,
        "line": adopted["line"],
        "$key": 1,
        "plain": "x",
        "gone": null,
    });
    assert_eq!(
        handles.store(&written),
        Ok(json!({
            "title": { UNTRUSTED_TAG: TEXT },
            "line": { TEXT_TAG: ["Title: ", { UNTRUSTED_TAG: TEXT }] },
            "$$key": 1,
            "plain": "x",
        }))
    );
}

#[test]
fn a_token_in_a_state_key_refuses() {
    let (handles, [text, ..]) = handles();
    assert_eq!(
        handles.store(&Value::Object(Map::from_iter([(text, json!(1))]))),
        Err(StoreError::TokenInKey)
    );
}

#[test]
fn resolve_value_resolves_keys_and_nested_strings() {
    let (handles, [text, ..]) = handles();
    assert_eq!(
        handles.resolve_value(&json!({ "a": [text.clone(), 1], "b": "plain" })),
        Ok((json!({ "a": [TEXT, 1], "b": "plain" }), true))
    );
    assert_eq!(
        handles.resolve_value(&json!({ "b": "plain" })),
        Ok((json!({ "b": "plain" }), false))
    );
}

#[test_case("length", json!([]) => json!(12); "length")]
#[test_case("isEmpty", json!([]) => json!(false); "is_empty")]
#[test_case("equals", json!([TEXT]) => json!(true); "equals_text")]
#[test_case("equals", json!(["other"]) => json!(false); "equals_other_text")]
#[test_case("contains", json!(["World"]) => json!(true); "contains")]
#[test_case("startsWith", json!(["Hello"]) => json!(true); "starts_with")]
#[test_case("endsWith", json!(["World"]) => json!(true); "ends_with")]
#[test_case("indexOf", json!(["World"]) => json!(7); "index_of")]
#[test_case("indexOf", json!(["absent"]) => json!(-1); "index_of_absent")]
#[test_case("matches", json!(["^Hel+o"]) => json!(true); "matches")]
#[test_case("oneOf", json!([["Hello", TEXT]]) => json!(TEXT); "one_of")]
#[test_case("oneOf", json!([["Hello"]]) => json!(null); "one_of_none")]
#[test_case("parseInt", json!([]) => json!(null); "parse_int_of_text")]
#[test_case("kind", json!([]) => json!("string"); "kind")]
fn text_methods_answer_plain_values(method: &str, args: Value) -> Value {
    let (mut handles, [text, ..]) = handles();
    let args = args.as_array().cloned().unwrap_or_default();
    handles
        .call(&text, method, &args)
        .expect("the method answers")
}

#[test_case(2, "trim", json!([]) => "hi"; "trim")]
#[test_case(0, "toLowerCase", json!([]) => "hello, world"; "to_lower")]
#[test_case(0, "toUpperCase", json!([]) => "HELLO, WORLD"; "to_upper")]
#[test_case(0, "slice", json!([7]) => "World"; "slice_from")]
#[test_case(0, "slice", json!([-5]) => "World"; "slice_from_the_end")]
#[test_case(0, "slice", json!([0, 5]) => "Hello"; "slice_range")]
#[test_case(0, "replace", json!(["World", "there"]) => "Hello, there"; "replace")]
#[test_case(1, "get", json!(["state"]) => "failure"; "get")]
#[test_case(1, "get", json!(["absent"]) => "null"; "get_absent")]
#[test_case(1, "get", json!(["labels"]) => r#"["bug","ci"]"#; "get_structure")]
fn transforming_methods_answer_handles(handle: usize, method: &str, args: Value) -> String {
    let (mut handles, tokens) = handles();
    let args = args.as_array().cloned().unwrap_or_default();
    let reply = handles
        .call(&tokens[handle], method, &args)
        .expect("the method answers");
    text_of(&handles, &reply)
}

#[test]
fn structure_methods_walk_items_and_keys_as_handles() {
    let (mut handles, [_, json, _]) = handles();
    let runs = handles
        .call(&json, "get", &[json!("runs")])
        .expect("a field");
    let runs = runs[HANDLE_TAG].as_str().expect("a handle").to_owned();
    let last = handles.call(&runs, "at", &[json!(-1)]).expect("an item");
    let last = last[HANDLE_TAG].as_str().expect("a handle").to_owned();
    let name = handles
        .call(&last, "get", &[json!("name")])
        .expect("a field");
    assert_eq!(text_of(&handles, &name), "nightly");
    let keys = handles.call(&json, "keys", &[]).expect("keys");
    assert_eq!(keys.as_array().map(Vec::len), Some(6));
    let count = handles
        .call(&json, "get", &[json!("count")])
        .expect("a field");
    let count = count[HANDLE_TAG].as_str().expect("a handle").to_owned();
    assert_eq!(handles.call(&count, "number", &[]), Ok(json!(3)));
    assert_eq!(handles.call(&count, "bool", &[]), Ok(Value::Null));
}

#[test]
fn text_cannot_be_iterated() {
    let (mut handles, [text, ..]) = handles();
    assert_eq!(
        handles.call(&text, "items", &[]),
        Err(MethodError::Invalid(TEXT_ITERATION.to_owned()))
    );
}

#[test]
fn one_of_never_answers_a_choice_holding_a_token() {
    let (mut handles, [text, ..]) = handles();
    assert_eq!(
        handles.call(&text, "oneOf", &[json!([text])]),
        Ok(Value::Null)
    );
}

#[test]
fn an_invalid_pattern_is_an_invalid_argument() {
    let (mut handles, [text, ..]) = handles();
    assert!(matches!(
        handles.call(&text, "matches", &[json!("(")]),
        Err(MethodError::Invalid(message)) if message.starts_with(INVALID_PATTERN)
    ));
}

#[test]
fn a_failure_message_remembers_its_kind_only_as_a_whole_token() {
    let mut handles = Handles::new(SEED);
    let token = handles.adopt_failure(FailureKind::Refused, TEXT);
    assert_eq!(handles.failure_kind(&token), Some(FailureKind::Refused));
    assert_eq!(handles.failure_kind(&format!("{token}!")), None);
}

/// Bytes of text and of its replacement whose naive product would allocate hundreds of MiB.
const AMPLIFIED_BYTES: usize = 16 * 1024;
/// Two bytes that upper-case to six.
const TRIPLING_CHARACTER: char = 'ΐ';

fn handle_of(text: String) -> (Handles, String) {
    let mut handles = Handles::new(SEED);
    let token = handles.adopt(Untrusted::text(text));
    (handles, token)
}

fn too_large() -> Result<Value, MethodError> {
    Err(MethodError::Invalid(TEXT_TOO_LARGE.to_owned()))
}

#[test_case("a".repeat(AMPLIFIED_BYTES), "replace", json!(["", "x".repeat(AMPLIFIED_BYTES)]) => too_large(); "replace_with_an_empty_pattern")]
#[test_case("a".repeat(AMPLIFIED_BYTES), "replace", json!(["a", "x".repeat(AMPLIFIED_BYTES)]) => too_large(); "replace_with_a_long_replacement")]
#[test_case(TRIPLING_CHARACTER.to_string().repeat(MAX_TEXT_BYTES / 4), "toUpperCase", json!([]) => too_large(); "upper_case_that_grows")]
#[test_case("a".repeat(MAX_DERIVED_VALUES), "split", json!([""]) => Err(MethodError::Exhausted); "split_into_characters")]
#[test_case(",".repeat(MAX_DERIVED_VALUES), "split", json!([","]) => Err(MethodError::Exhausted); "split_into_empty_pieces")]
fn amplifying_methods_refuse_before_they_allocate(
    text: String,
    method: &str,
    args: Value,
) -> Result<Value, MethodError> {
    let (mut handles, token) = handle_of(text);
    let args = args.as_array().cloned().unwrap_or_default();
    handles.call(&token, method, &args)
}

#[test]
fn the_values_methods_make_are_bounded_in_count() {
    let (mut handles, [_, _, padded]) = handles();
    for _ in 0..MAX_DERIVED_VALUES {
        handles
            .call(&padded, "trim", &[])
            .expect("within the limit");
    }
    assert_eq!(
        handles.call(&padded, "trim", &[]),
        Err(MethodError::Exhausted)
    );
}

#[test]
fn the_values_methods_make_are_bounded_in_bytes() {
    let (mut handles, token) = handle_of("a".repeat(MAX_TEXT_BYTES));
    for _ in 0..MAX_DERIVED_BYTES / MAX_TEXT_BYTES {
        handles
            .call(&token, "slice", &[json!(0)])
            .expect("within the limit");
    }
    assert_eq!(
        handles.call(&token, "slice", &[json!(0)]),
        Err(MethodError::Exhausted)
    );
    assert_eq!(MethodError::Exhausted.to_string(), DERIVED_EXCEEDED);
}
