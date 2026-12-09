//! What a host sees when it prepares and executes one shell call: the structured result, the
//! inputs refused before anything runs, and the bounds a completed call keeps.

use std::path::Path;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use workcell_shell::{
    DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_SECS, ShellExecution, ShellInput, ShellPermissionPolicy,
    ShellPreparationError, ShellToolGroup,
};

/// The command bound the tool description states.
const DOCUMENTED_COMMAND_BYTES: usize = 65_536;
/// The combined raw output after which a command is terminated.
#[cfg(unix)]
const DOCUMENTED_COMBINED_OUTPUT_BYTES: usize = 100 * 1024 * 1024;
#[cfg(unix)]
const OUTPUT_PAST_THE_LIMIT_BYTES: usize = 1024 * 1024;
const RAW_RESULT_CEILING_BYTES: usize = 64_000;
const MUST_NOT_RUN: &str = "must-not-run";
const UNKNOWN_TIMEOUT_FIELD: &str = "unknown field `timeout`";
const TIMEOUT_FIELD: &str = "timeoutSec";
#[cfg(unix)]
const AUTHORIZATION_REFUSAL: &str = "tool arguments cannot give";
const COMMAND_TOO_LONG_ADVICE: &str = "Split the operation";

fn input(value: Value) -> Result<ShellInput, serde_json::Error> {
    serde_json::from_value(value)
}

async fn yolo(root: &Path) -> ShellToolGroup {
    ShellToolGroup::with_policy(root, ShellPermissionPolicy::yolo())
        .await
        .unwrap()
}

async fn execute(group: &ShellToolGroup, value: Value) -> Result<ShellExecution, String> {
    group
        .execute(input(value).unwrap(), CancellationToken::new(), None)
        .await
        .map(|execution| execution.expect("not cancelled"))
}

fn structured(execution: &ShellExecution) -> Value {
    serde_json::to_value(&execution.output).unwrap()
}

fn marker_command(root: &Path) -> (std::path::PathBuf, String) {
    let marker = root.join(MUST_NOT_RUN);
    let command = format!("printf ran > '{}'", marker.display());
    (marker, command)
}

#[tokio::test]
async fn a_completed_call_reports_its_strict_result() {
    let root = tempfile::tempdir().unwrap();
    let group = yolo(root.path()).await;

    let output = structured(
        &execute(&group, json!({"command": "printf hello"}))
            .await
            .unwrap(),
    );

    assert_eq!(output["version"], 1);
    assert_eq!(output["kind"], "shell");
    assert_eq!(output["finalSequence"], 1);
    assert_eq!(output["stdoutUtf8Bytes"], 5);
    assert_eq!(output["stderrUtf8Bytes"], 0);
    assert_eq!(output["relativeWorkdir"], ".");
    assert_eq!(output["timeoutMs"], DEFAULT_TIMEOUT_MS);
    let empty_workdir = execute(&group, json!({"command": "pwd", "workdir": ""}))
        .await
        .unwrap();
    assert_eq!(structured(&empty_workdir)["relativeWorkdir"], ".");
    assert!(input(json!({"command": "true", "extra": 1})).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_refused_scope_prevents_every_command_in_the_request() {
    let root = tempfile::tempdir().unwrap();
    let group = ShellToolGroup::new(root.path()).await.unwrap();
    let (marker, command) = marker_command(root.path());

    let error = execute(
        &group,
        json!({"command": format!("{command} && rm -rf ./anything")}),
    )
    .await
    .unwrap_err();

    assert!(error.contains(AUTHORIZATION_REFUSAL), "{error}");
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_command_past_the_documented_bound_is_refused_with_advice() {
    let root = tempfile::tempdir().unwrap();
    let group = yolo(root.path()).await;

    let error = execute(
        &group,
        json!({"command": "x".repeat(DOCUMENTED_COMMAND_BYTES + 1)}),
    )
    .await
    .unwrap_err();

    assert!(error.contains(&format!("{} UTF-8 bytes", DOCUMENTED_COMMAND_BYTES + 1)));
    assert!(error.contains(&format!("maximum is {DOCUMENTED_COMMAND_BYTES}")));
    assert!(error.contains(COMMAND_TOO_LONG_ADVICE));
}

/// The cause is part of the result, so a host can tell a command stopped for its output from one
/// that finished or ran out of time.
#[cfg(unix)]
#[tokio::test]
async fn an_output_limit_stop_is_a_successful_result_that_names_its_cause() {
    let root = tempfile::tempdir().unwrap();
    let group = yolo(root.path()).await;
    let command = format!(
        "yes x | head -c {}",
        DOCUMENTED_COMBINED_OUTPUT_BYTES + OUTPUT_PAST_THE_LIMIT_BYTES
    );

    let output = structured(&execute(&group, json!({"command": command})).await.unwrap());

    assert_eq!(output["outputLimitExceeded"], true);
    assert_eq!(output["timedOut"], false);
    assert!(output["finalSequence"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn a_zero_timeout_is_refused_before_the_command_runs() {
    let root = tempfile::tempdir().unwrap();
    let group = yolo(root.path()).await;
    let (marker, command) = marker_command(root.path());

    assert!(
        execute(&group, json!({"command": command, "timeoutSec": 0}))
            .await
            .is_err()
    );
    assert!(!marker.exists());
}

/// The key names its unit, so a millisecond count sent as `timeout` is refused rather than read as
/// seconds. The count is in range for `timeoutSec`, so only the key can refuse it.
#[test]
fn a_timeout_under_the_millisecond_key_is_refused_before_preparation() {
    let error = input(json!({"command": "true", "timeout": MAX_TIMEOUT_SECS}))
        .unwrap_err()
        .to_string();

    assert!(error.contains(UNKNOWN_TIMEOUT_FIELD), "{error}");
    assert!(error.contains(TIMEOUT_FIELD), "{error}");
}

#[tokio::test]
async fn only_a_confined_group_refuses_a_workdir_outside_its_root() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().join("base");
    let outside = temporary.path().join("outside");
    std::fs::create_dir(&base).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let workdir = json!({"command": "printf hosted", "workdir": outside.to_string_lossy()});

    let confined = yolo(&base).await;
    assert!(matches!(
        confined.prepare(input(workdir.clone()).unwrap()).await,
        Err(ShellPreparationError::OutsideRoot(_))
    ));

    let unconfined = ShellToolGroup::new_unconfined(&base).await.unwrap();
    let prepared = unconfined.prepare(input(workdir).unwrap()).await.unwrap();
    assert!(!prepared.policy_decision().is_allowed());
    let execution = unconfined
        .execute_prepared(prepared, CancellationToken::new(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(structured(&execution)["stdout"], "hosted");
}

#[tokio::test]
async fn a_large_capture_keeps_its_tail_within_the_result_ceiling() {
    let root = tempfile::tempdir().unwrap();
    let group = yolo(root.path()).await;

    let execution = execute(
        &group,
        json!({"command": "printf START; yes x | head -c 1100000; printf END"}),
    )
    .await
    .unwrap();

    let output = structured(&execution);
    assert!(output["stdoutCaptureTruncated"].as_bool().unwrap());
    assert!(output["stdout"].as_str().unwrap().ends_with("END"));
    assert!(!output["stdout"].as_str().unwrap().contains("START"));
    let serialized = serde_json::to_vec(&output).unwrap().len() + execution.model_text.len();
    assert!(serialized < RAW_RESULT_CEILING_BYTES);
}
