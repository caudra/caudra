//! Executes snippets through the group on the real JavaScript guest.

use serde_json::{Value, json};
use test_case::test_case;
use tokio_util::sync::CancellationToken;
use workcell_mcp_code::{
    CodeConfiguration, CodeInput, CodeOutput, CodeToolGroup, MAX_CODE_BYTES, MAX_TIMEOUT_SECS,
    Outcome,
};

const CHECKED: bool = true;
const UNCHECKED: bool = false;
const TYPE_MISMATCH: &str = "TS2322";

async fn group(type_check: bool) -> CodeToolGroup {
    CodeToolGroup::new(CodeConfiguration { type_check })
        .await
        .expect("code tool group")
}

fn input(code: &str) -> CodeInput {
    CodeInput {
        code: code.to_owned(),
        timeout_sec: None,
    }
}

async fn run(group: &CodeToolGroup, input: CodeInput) -> CodeOutput {
    group
        .execute(input, CancellationToken::new())
        .await
        .expect("valid input")
        .expect("not cancelled")
        .output
}

async fn run_code(type_check: bool, code: &str) -> CodeOutput {
    run(&group(type_check).await, input(code)).await
}

#[test_case(CHECKED ; "checked")]
#[test_case(UNCHECKED ; "unchecked")]
#[tokio::test]
async fn returns_the_value_the_snippet_returns(type_check: bool) {
    let output = run_code(
        type_check,
        "const xs = [3, 1, 2];\nreturn { sorted: xs.sort(), sum: xs.reduce((a, b) => a + b, 0) };",
    )
    .await;
    assert_eq!(output.outcome, Outcome::Completed, "{output:?}");
    assert_eq!(output.result, json!({"sorted": [1, 2, 3], "sum": 6}));
    assert_eq!(output.type_checked, type_check);
}

#[tokio::test]
async fn a_snippet_that_returns_nothing_gives_null() {
    let output = run_code(UNCHECKED, "const x = 1;").await;
    assert_eq!(output.outcome, Outcome::Completed);
    assert_eq!(output.result, Value::Null);
}

#[tokio::test]
async fn console_output_is_captured_per_stream_in_order() {
    let output = run_code(
        UNCHECKED,
        "console.log('a', 1, {b: 2});\nconsole.warn('careful');\nconsole.info('c');\nconsole.error(new TypeError('bad'));\nreturn 0;",
    )
    .await;
    assert_eq!(output.stdout, "a 1 {\"b\":2}\nc\n");
    assert!(
        output.stderr.starts_with("careful\nTypeError: bad"),
        "{}",
        output.stderr
    );
    assert_eq!(output.stdout_utf8_bytes, output.stdout.len() as u64);
    assert!(!output.stdout_truncated);
}

#[tokio::test]
async fn typescript_runs_when_checked() {
    let output = run_code(CHECKED, "const n: number = 41;\nreturn n + 1;").await;
    assert_eq!(output.outcome, Outcome::Completed, "{output:?}");
    assert_eq!(output.result, json!(42));
}

#[tokio::test]
async fn a_type_error_is_rejected_before_anything_runs() {
    let output = run_code(
        CHECKED,
        "console.log('ran');\nconst n: number = 'one';\nreturn n;",
    )
    .await;
    assert_eq!(output.outcome, Outcome::Rejected);
    assert!(output.stdout.is_empty());
    let diagnostic = output.diagnostic.expect("type errors");
    assert!(diagnostic.contains(TYPE_MISMATCH), "{diagnostic}");
    assert!(diagnostic.starts_with("2:"), "{diagnostic}");
}

#[tokio::test]
async fn unchecked_snippets_are_plain_javascript() {
    let output = run_code(UNCHECKED, "const n: number = 1;\nreturn n;").await;
    assert_eq!(output.outcome, Outcome::Rejected);
    assert!(output.diagnostic.is_some());
}

#[tokio::test]
async fn a_thrown_error_carries_its_name_and_message() {
    let output = run_code(UNCHECKED, "null.x;").await;
    assert_eq!(output.outcome, Outcome::Exception);
    let exception = output.exception.expect("exception");
    assert_eq!(exception.r#type, "TypeError");
    assert!(!exception.message.is_empty());
}

#[tokio::test]
async fn a_promise_that_never_settles_is_an_exception_not_a_hang() {
    let output = run_code(UNCHECKED, "await new Promise(() => {});").await;
    assert_eq!(output.outcome, Outcome::Exception);
}

#[tokio::test]
async fn nothing_persists_between_calls() {
    let group = group(UNCHECKED).await;
    run(&group, input("globalThis.kept = 1;")).await;
    let output = run(&group, input("return typeof globalThis.kept;")).await;
    assert_eq!(output.result, json!("undefined"));
}

#[tokio::test]
async fn the_guest_has_no_host_capabilities() {
    let output = run_code(
        UNCHECKED,
        "return [typeof require, typeof fetch, typeof process, typeof Deno, typeof Intl, typeof __sync, typeof __call];",
    )
    .await;
    assert_eq!(output.result, json!(vec!["undefined"; 7]));
}

#[tokio::test]
async fn the_clock_reads_the_start_of_the_call_and_stands_still() {
    let output = run_code(
        UNCHECKED,
        "const start = Date.now();\nfor (let i = 0; i < 100000; i++) {}\nreturn [Date.now() - start, start > 0, new Date(0).getTimezoneOffset()];",
    )
    .await;
    assert_eq!(output.result, json!([0, true, 0]));
}

#[tokio::test]
async fn deep_recursion_is_a_catchable_range_error() {
    let output = run_code(UNCHECKED, "const f = () => f();\nf();").await;
    assert_eq!(output.outcome, Outcome::Exception);
    assert_eq!(output.exception.expect("exception").r#type, "RangeError");
}

#[tokio::test]
async fn memory_exhaustion_is_reported_as_a_limit() {
    let output = run_code(
        UNCHECKED,
        "const kept = [];\nwhile (true) kept.push(new Array(1000000).fill(1));",
    )
    .await;
    assert_eq!(output.outcome, Outcome::Limited);
    assert!(output.memory_exceeded);
}

#[tokio::test]
async fn a_runaway_loop_is_stopped_and_the_group_keeps_serving() {
    let group = group(UNCHECKED).await;
    let looping = CodeInput {
        timeout_sec: Some(1),
        ..input("while (true) {}")
    };
    let stopped = run(&group, looping).await;
    assert_eq!(stopped.outcome, Outcome::Limited);
    assert!(stopped.diagnostic.is_some());
    assert_eq!(run(&group, input("return 1;")).await.result, json!(1));
}

#[tokio::test]
async fn a_cancelled_call_returns_nothing() {
    let group = group(UNCHECKED).await;
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let execution = group
        .execute(input("while (true) {}"), cancellation)
        .await
        .expect("valid input");
    assert!(execution.is_none());
}

#[test_case(String::new(), None ; "empty")]
#[test_case("x".repeat(MAX_CODE_BYTES + 1), None ; "oversized")]
#[test_case("return 1;".to_owned(), Some(0) ; "zero_timeout")]
#[test_case("return 1;".to_owned(), Some(MAX_TIMEOUT_SECS + 1) ; "timeout_past_the_cap")]
#[tokio::test]
async fn preparation_refuses_input_outside_the_contract(code: String, timeout_sec: Option<u64>) {
    let group = group(UNCHECKED).await;
    assert!(group.prepare(CodeInput { code, timeout_sec }).is_err());
}

#[tokio::test]
async fn the_model_text_restates_the_result() {
    let group = group(UNCHECKED).await;
    let execution = group
        .execute(
            input("console.log('hi');\nreturn [1];"),
            CancellationToken::new(),
        )
        .await
        .expect("valid input")
        .expect("not cancelled");
    assert_eq!(execution.model_text, "stdout:\nhi\n\nresult: [1]");
}

#[cfg(feature = "mcp")]
mod mcp {
    use super::*;

    #[tokio::test]
    async fn foreign_tool_names_are_left_for_other_groups() {
        let group = group(UNCHECKED).await;
        let dispatched = group
            .dispatch(
                "shell",
                json!({"code": "return 1;"}),
                CancellationToken::new(),
            )
            .await;
        assert!(dispatched.is_none());
    }

    #[tokio::test]
    async fn arguments_outside_the_schema_are_a_tool_error() {
        let group = group(UNCHECKED).await;
        let result = group
            .dispatch(
                "code",
                json!({"code": "return 1;", "extra": true}),
                CancellationToken::new(),
            )
            .await
            .expect("code is this group's tool")
            .expect("not a protocol fault");
        assert_eq!(result.is_error, Some(true));
        assert!(result.structured_content.is_none());
    }

    #[tokio::test]
    async fn a_completed_call_carries_its_structured_envelope() {
        let group = group(UNCHECKED).await;
        let result = group
            .dispatch(
                "code",
                json!({"code": "return 6 * 7;"}),
                CancellationToken::new(),
            )
            .await
            .expect("code is this group's tool")
            .expect("not a protocol fault");
        assert_eq!(result.is_error, Some(false));
        let structured = result.structured_content.expect("structured content");
        assert_eq!(structured["outcome"], "completed");
        assert_eq!(structured["result"], 42);
    }
}
