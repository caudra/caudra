//! Public catalog contract and dispatch of the shell tool.
//!
//! The committed fixture is the compatibility contract for the tool name, title, description,
//! schema, annotations, and presentation metadata. Regenerate it deliberately when the contract
//! changes; do not relax this assertion to make a diff pass.

use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use workcell_mcp::adapters::shell::{catalog, dispatch};
use workcell_mcp_shell::{
    DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_SECS, ShellPermissionPolicy, ShellToolGroup, TOOL_NAME, specs,
};

/// The command bound the tool description states.
const DOCUMENTED_COMMAND_BYTES: usize = 65_536;
/// The combined raw output after which the README says a production command is terminated.
const DOCUMENTED_COMBINED_OUTPUT_BYTES: usize = 100 * 1024 * 1024;
const OUTPUT_PAST_THE_LIMIT_BYTES: usize = 1024 * 1024;

#[test]
fn matches_the_committed_catalog_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../fixtures/mcp-conformance/catalog/v1/shell-tools.json"
    ))
    .expect("shell catalog fixture");
    let actual = serde_json::to_value(catalog()).expect("serialize shell catalog");
    assert_eq!(actual, fixture["expected"]["tools"]);
}

#[test]
fn uses_standard_presentation_key() {
    let tools = catalog();
    let specs = specs();
    assert_eq!(tools[0].name, TOOL_NAME);
    let description = tools[0].description.as_deref().expect("tool description");
    assert!(description.contains("Only the initial working directory"));
    assert!(description.contains("unsafe and unsandboxed"));
    // Cross-tool steering only works when both descriptions agree on the preference.
    assert!(description.contains("prefer the code execution tool for pure computation"));
    // Naming the replacement is what displaces the paging shape a model reaches for by
    // habit. "Prefer the dedicated file tools" alone is too abstract to compete with a
    // remembered `sed -n '1,140p'`.
    assert!(description.contains("use file_read with offset and limit"));
    // A caller that truncates before the server sees the output defeats the rule corpus, which
    // applies only to a single-program command, and suppresses live progress. The exemption for
    // rg and grep keeps this consistent with the filesystem catalog's guidance to search command
    // output with a pipeline.
    assert!(description.contains("instead of piping into head or tail"));
    assert!(description.contains("Piping into rg or grep to search output is fine"));
    assert!(description.contains("Prefer separate streams to 2>&1"));
    assert!(description.contains("runs until its execution timeout unless cancelled"));
    assert!(description.contains("Descendants that retain output pipes"));
    assert!(!description.contains("holds the call"));
    assert!(!description.contains("Background execution is unsupported"));
    assert_eq!(
        tools[0].input_schema["properties"]["timeoutSec"]["description"],
        "Optional timeout in seconds, from 1 to 21600. Omit it for the 120 second default unless the command needs longer; a value outside that range is rejected."
    );
    assert_eq!(
        tools[0].meta.as_ref().unwrap().0[workcell_tool_contract::PRESENTATION_METADATA_KEY],
        "shell.result.v1"
    );
    assert_eq!(specs[0].name, tools[0].name);
    assert_eq!(specs[0].input_schema, *tools[0].input_schema);
    assert_eq!(specs[0].contract_id, "shell.execution.v1");
}

#[tokio::test]
async fn filtering_leaves_the_structured_capture_unfiltered() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let result = call(
        &group,
        json!({"command":"printf 'make[1]: Entering directory\\ngcc -O2 foo.c\\n'"}),
    )
    .await;
    let structured = result.structured_content.unwrap();
    // `printf` matches no rule, so this also pins that an unmatched command
    // keeps the unfiltered rendering.
    assert!(
        structured["stdout"]
            .as_str()
            .unwrap()
            .contains("Entering directory")
    );
}

async fn call(group: &ShellToolGroup, args: Value) -> CallToolResult {
    dispatch(group, TOOL_NAME, args, CancellationToken::new(), None)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn strict_result() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let result = call(&group, json!({"command":"printf hello"})).await;
    let output = result.structured_content.unwrap();
    assert_eq!(output["version"], 1);
    assert_eq!(output["kind"], "shell");
    assert_eq!(output["finalSequence"], 1);
    assert_eq!(output["stdoutUtf8Bytes"], 5);
    assert_eq!(output["stderrUtf8Bytes"], 0);
    assert_eq!(output["relativeWorkdir"], ".");
    assert_eq!(output["timeoutMs"], DEFAULT_TIMEOUT_MS);
    assert_eq!(
        call(&group, json!({"command":"pwd","workdir":""}))
            .await
            .structured_content
            .unwrap()["relativeWorkdir"],
        "."
    );
    assert_eq!(
        call(&group, json!({"command":"true","extra":1}))
            .await
            .is_error,
        Some(true)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn denied_scope_prevents_every_command_in_the_request() {
    let root = tempfile::tempdir().unwrap();
    let policy = ShellPermissionPolicy::from_toml(
        "version = 1\nallow = ['printf *']\ndeny = ['rm *']\n",
        false,
    )
    .unwrap();
    let group = ShellToolGroup::with_policy(root.path(), policy)
        .await
        .unwrap();
    let sentinel = root.path().join("must-not-exist");
    let command = format!(
        "printf started > '{}' && rm -rf ./anything",
        sentinel.display()
    );

    let result = call(&group, json!({"command":command})).await;

    assert_eq!(result.is_error, Some(true));
    let error = serde_json::to_string(&result).unwrap();
    assert!(error.contains("Workcell operator"));
    assert!(error.contains("tool arguments cannot override"));
    assert!(!sentinel.exists());
}

#[tokio::test]
async fn admission_errors_are_actionable_tool_results() {
    let root = tempfile::tempdir().unwrap();
    let restricted = ShellToolGroup::new(root.path()).await.unwrap();
    let required = call(&restricted, json!({"command":"printf hello"})).await;
    assert_eq!(required.is_error, Some(true));
    let required = serde_json::to_string(&required).unwrap();
    assert!(required.contains("requires an allow rule"));
    assert!(required.contains("tool arguments cannot approve"));

    let yolo = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let too_long = call(
        &yolo,
        json!({"command":"x".repeat(DOCUMENTED_COMMAND_BYTES + 1)}),
    )
    .await;
    assert_eq!(too_long.is_error, Some(true));
    let too_long = serde_json::to_string(&too_long).unwrap();
    assert!(too_long.contains(&format!("{} UTF-8 bytes", DOCUMENTED_COMMAND_BYTES + 1)));
    assert!(too_long.contains(&format!("maximum is {DOCUMENTED_COMMAND_BYTES}")));
    assert!(too_long.contains("Split the operation"));
}

/// The cause is part of the published record, so a client can tell a command stopped for its
/// output from one that finished or ran out of time.
#[cfg(unix)]
#[tokio::test]
async fn an_output_limit_stop_is_a_successful_result_that_names_its_cause() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let command = format!(
        "yes x | head -c {}",
        DOCUMENTED_COMBINED_OUTPUT_BYTES + OUTPUT_PAST_THE_LIMIT_BYTES
    );
    let result = call(&group, json!({"command":command})).await;

    assert_eq!(result.is_error, Some(false));
    let output = result.structured_content.unwrap();
    assert_eq!(output["outputLimitExceeded"], true);
    assert_eq!(output["timedOut"], false);
    assert!(output["finalSequence"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn a_zero_timeout_is_refused_before_the_command_runs() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let marker = root.path().join("must-not-run");
    let command = format!("printf ran > '{}'", marker.display());

    let result = call(&group, json!({"command":command,"timeoutSec":0})).await;

    assert_eq!(result.is_error, Some(true));
    assert!(!marker.exists());
}

/// The key names its unit, so a millisecond count sent as `timeout` is refused rather than
/// read as seconds. The count is in range for `timeoutSec`, so only the key can refuse it.
#[tokio::test]
async fn a_timeout_under_the_millisecond_key_is_refused_before_the_command_runs() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let marker = root.path().join("must-not-run");
    let command = format!("printf ran > '{}'", marker.display());

    let result = call(
        &group,
        json!({"command":command,"timeout":MAX_TIMEOUT_SECS}),
    )
    .await;

    assert_eq!(result.is_error, Some(true));
    let error = serde_json::to_string(&result).unwrap();
    assert!(error.contains("unknown field `timeout`"), "{error}");
    assert!(error.contains("timeoutSec"), "{error}");
    assert!(!marker.exists());
}

#[tokio::test]
async fn unconfined_workdir_and_permission_policy_are_independent_choices() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().join("base");
    let outside = temporary.path().join("outside");
    std::fs::create_dir(&base).unwrap();
    std::fs::create_dir(&outside).unwrap();

    // Relaxing workdir confinement must not silently relax policy.
    let default = ShellToolGroup::new_unconfined(&base).await.unwrap();
    assert_eq!(default.policy_summary().default_decision, "deny");
    assert!(!default.policy_summary().yolo);

    // ...and a host that owns policy must be able to supply it alongside an outside workdir.
    let hosted = ShellToolGroup::with_policy_unconfined(&base, ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    assert!(hosted.policy_summary().yolo);

    let result = call(
        &hosted,
        json!({"command":"printf hosted","workdir":outside.to_string_lossy()}),
    )
    .await;
    let output = result.structured_content.unwrap();
    assert_eq!(output["stdout"], "hosted");

    let denied = call(
        &default,
        json!({"command":"printf denied","workdir":outside.to_string_lossy()}),
    )
    .await;
    assert_eq!(denied.is_error, Some(true));
}

#[tokio::test]
async fn bounded_tails() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    let result = call(
        &group,
        json!({"command":"printf START; yes x | head -c 1100000; printf END"}),
    )
    .await;
    let serialized = serde_json::to_vec(&result).unwrap();
    let output = result.structured_content.unwrap();
    assert!(output["stdoutCaptureTruncated"].as_bool().unwrap());
    assert!(output["stdout"].as_str().unwrap().ends_with("END"));
    assert!(!output["stdout"].as_str().unwrap().contains("START"));
    assert!(serialized.len() < 64_000);
}

#[tokio::test]
async fn a_workdir_outside_the_root_is_a_tool_error() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
        .await
        .unwrap();
    assert_eq!(
        call(&group, json!({"command":"true","workdir":".."}))
            .await
            .is_error,
        Some(true)
    );
}
