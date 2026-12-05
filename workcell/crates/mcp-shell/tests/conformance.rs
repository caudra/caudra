//! Recorded shell calls that pin the model text, which output filtering may shorten, and the
//! structured capture, which it never touches.
//!
//! Cases run a fixture-provided `Makefile` so the command output is fully determined by the
//! fixture rather than by the host. Wall-clock duration and pipe-read chunk count are normalized;
//! progress continuity and the terminal sequence are checked against the delivered chunks.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use workcell_mcp_shell::{
    ShellExecution, ShellPermissionPolicy, ShellProgressChunk, ShellProgressSink, ShellStream,
    ShellToolGroup,
};

const CASES: &[&str] = &[
    "filtered-single-scope.json",
    "filtered-empty-success-summary.json",
    "unfiltered-pipeline.json",
    "filter-disabled.json",
    "failure-suppresses-success-summary.json",
    "redraw-rendered-at-capture.json",
    "progress-lines-collapsed.json",
];

const ROOT_PLACEHOLDER: &str = "{{ROOT}}";
const DURATION_PLACEHOLDER: &str = "{{DURATION_MS}}";
const SEQUENCE_PLACEHOLDER: &str = "{{FINAL_SEQUENCE}}";

#[derive(Default)]
struct RecordingProgress(Mutex<Vec<ShellProgressChunk>>);

#[async_trait]
impl ShellProgressSink for RecordingProgress {
    async fn publish(&self, chunk: ShellProgressChunk) -> Result<(), String> {
        self.0.lock().unwrap().push(chunk);
        Ok(())
    }
}

#[tokio::test]
async fn every_case_matches_its_recorded_result() {
    if !make_available() {
        eprintln!("skipping shell conformance fixtures: `make` is not available");
        return;
    }
    for case in CASES {
        run_case(case).await;
    }
}

fn make_available() -> bool {
    Command::new("make")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

async fn run_case(case: &str) {
    let fixture_root = fixture_root();
    let fixture: Value = serde_json::from_str(
        &fs::read_to_string(fixture_root.join(case))
            .unwrap_or_else(|error| panic!("read fixture {case}: {error}")),
    )
    .unwrap_or_else(|error| panic!("parse fixture {case}: {error}"));
    assert_eq!(fixture["fixtureVersion"], json!(1), "{case}");
    assert_eq!(
        fixture["normalization"]["replacements"],
        json!([
            {
                "placeholder": ROOT_PLACEHOLDER,
                "source": "configured canonical filesystem root"
            },
            {
                "placeholder": DURATION_PLACEHOLDER,
                "source": "measured command wall-clock duration"
            },
            {
                "placeholder": SEQUENCE_PLACEHOLDER,
                "source": "observed progress chunk count, checked for continuity and byte totals"
            }
        ]),
        "{case} introduced an unreviewed normalization"
    );

    let temporary = TempDir::new().expect("temporary fixture root");
    populate_root(temporary.path(), &fixture_root, &fixture["setup"]["files"]);

    let policy = match fixture["configuration"]["shellPolicy"].as_str() {
        Some("yolo") => ShellPermissionPolicy::yolo(),
        Some("restricted") | None => ShellPermissionPolicy::restricted(),
        Some(other) => panic!("{case}: unsupported fixture shell policy {other}"),
    };
    let output_filter = fixture["configuration"]["shellOutputFilter"]
        .as_bool()
        .unwrap_or(true);
    let group = ShellToolGroup::with_policy(temporary.path(), policy)
        .await
        .unwrap_or_else(|error| panic!("initialize {case}: {error}"))
        .with_output_filter(output_filter);

    let input = serde_json::from_value(fixture["input"].clone()).expect("fixture input");
    let prepared = group
        .prepare(input)
        .await
        .unwrap_or_else(|error| panic!("prepare {case}: {error}"));
    group
        .authorize_prepared(&prepared)
        .unwrap_or_else(|error| panic!("authorize {case}: {error}"));
    let progress = Arc::new(RecordingProgress::default());
    let execution = group
        .execute_prepared(prepared, CancellationToken::new(), Some(progress.clone()))
        .await
        .unwrap_or_else(|error| panic!("execute {case}: {error}"))
        .unwrap_or_else(|| panic!("{case} was cancelled"));

    let structured = serde_json::to_value(&execution.output).expect("structured output");
    assert_progress(case, &structured, &progress.0.lock().unwrap());
    assert_result(
        case,
        &execution,
        structured,
        &fixture["expected"],
        temporary.path(),
    );
}

fn assert_progress(case: &str, structured: &Value, chunks: &[ShellProgressChunk]) {
    assert_eq!(
        structured["finalSequence"],
        json!(chunks.len()),
        "{case}: terminal progress sequence"
    );
    let mut stdout_bytes = 0;
    let mut stderr_bytes = 0;
    for (index, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.version, 1, "{case}: progress version");
        assert_eq!(
            chunk.sequence,
            (index + 1) as u64,
            "{case}: progress continuity"
        );
        assert!(!chunk.text.is_empty(), "{case}: empty progress chunk");
        match chunk.stream {
            ShellStream::Stdout => stdout_bytes += chunk.text.len(),
            ShellStream::Stderr => stderr_bytes += chunk.text.len(),
        }
    }
    assert_eq!(
        structured["stdoutUtf8Bytes"],
        json!(stdout_bytes),
        "{case}: stdout progress bytes"
    );
    assert_eq!(
        structured["stderrUtf8Bytes"],
        json!(stderr_bytes),
        "{case}: stderr progress bytes"
    );
}

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/conformance")
        .canonicalize()
        .expect("canonical fixture root")
}

fn populate_root(root: &Path, fixture_root: &Path, files: &Value) {
    for file in files.as_array().expect("setup files") {
        let destination = root.join(file["path"].as_str().expect("setup path"));
        fs::create_dir_all(destination.parent().expect("setup parent")).expect("setup directory");
        fs::copy(
            fixture_root.join(file["asset"].as_str().expect("setup asset")),
            destination,
        )
        .expect("copy setup asset");
    }
}

fn assert_result(
    case: &str,
    execution: &ShellExecution,
    structured: Value,
    expected: &Value,
    root: &Path,
) {
    let root = root.to_string_lossy();
    let text = execution
        .model_text
        .replace(root.as_ref(), ROOT_PLACEHOLDER);
    let structured = normalize(structured, root.as_ref());

    // A failing `make` reports its own diagnostic, whose wording varies by implementation and
    // version, so such a case asserts what the contract guarantees: a failed command is never
    // rendered as a success summary.
    if let Some(invariants) = expected.get("invariants") {
        for needle in strings(&invariants["contentIncludes"]) {
            assert!(text.contains(needle), "{case}: text must include {needle}");
        }
        for needle in strings(&invariants["contentExcludes"]) {
            assert!(
                !text.contains(needle),
                "{case}: text must not include {needle}"
            );
        }
        let stdout = structured["stdout"].as_str().expect("structured stdout");
        for needle in strings(&invariants["structuredStdoutIncludes"]) {
            assert!(
                stdout.contains(needle),
                "{case}: the unfiltered capture must retain {needle}"
            );
        }
        assert_eq!(
            structured["exitCode"] == json!(0),
            invariants["exitCodeZero"].as_bool().expect("exitCodeZero"),
            "{case}: exit-code classification"
        );
        return;
    }

    assert_eq!(
        text,
        expected["contentText"].as_str().expect("expected text"),
        "{case}: model text"
    );
    assert_eq!(
        structured, expected["structuredContent"],
        "{case}: structured capture"
    );
}

fn strings(values: &Value) -> impl Iterator<Item = &str> {
    values
        .as_array()
        .expect("string list")
        .iter()
        .map(|value| value.as_str().expect("string"))
}

/// Chunk boundaries depend on pipe scheduling; their sequence is checked before normalization.
fn normalize(value: Value, root: &str) -> Value {
    match value {
        Value::String(value) => Value::String(value.replace(root, ROOT_PLACEHOLDER)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|value| normalize(value, root))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| match key.as_str() {
                    "durationMs" => (key, Value::String(DURATION_PLACEHOLDER.into())),
                    "finalSequence" => (key, Value::String(SEQUENCE_PLACEHOLDER.into())),
                    _ => (key, normalize(value, root)),
                })
                .collect(),
        ),
        other => other,
    }
}
