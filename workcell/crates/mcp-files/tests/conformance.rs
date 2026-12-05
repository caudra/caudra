//! Recorded calls against each filesystem tool: the model text, the structured record, and the
//! files left behind.
#![cfg(all(unix, feature = "index"))]

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use workcell_mcp_files::{FileToolGroup, FilesystemError, FilesystemLimits, ModelText, specs};

const CASES: &[&str] = &[
    "read-file.json",
    "read-directory.json",
    "glob.json",
    // The same case with `path` spelled as the empty string, which had drifted from the tool
    // description once.
    "glob-empty-path.json",
    "grep.json",
    "glob-truncated.json",
    "grep-truncated.json",
    "write.json",
    "write-creates-parent-directories.json",
    "write-without-write-access.json",
    "edit.json",
    "apply-patch.json",
    "index.json",
];

const ROOT_PLACEHOLDER: &str = "{{ROOT}}";

#[tokio::test]
async fn every_tool_matches_its_recorded_call() {
    for case in CASES {
        run_case(case).await;
    }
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
        json!([{
            "placeholder": ROOT_PLACEHOLDER,
            "source": "configured canonical filesystem root"
        }]),
        "{case} introduced an unreviewed normalization"
    );

    let temporary = TempDir::new().expect("temporary fixture root");
    populate_root(temporary.path(), &fixture_root, &fixture["setup"]["files"]);
    let allow_write = fixture["configuration"]["allowWrite"]
        .as_bool()
        .unwrap_or(false);
    // Truncation cases tighten a single bound so the case stays small. Limits are host
    // configuration, never tool input.
    let limits = case_limits(&fixture["configuration"]["limits"], case);
    let group = FileToolGroup::new(temporary.path(), allow_write, limits)
        .await
        .unwrap_or_else(|error| panic!("initialize {case}: {error}"));
    let input = resolve_assets(fixture["input"].clone(), &fixture_root);
    let tool = fixture["tool"].as_str().expect("fixture tool");

    if fixture["expected"]["toolAvailable"] == json!(false) {
        assert!(
            !specs(group.allow_write())
                .iter()
                .any(|listed| listed.name == tool),
            "{case}: {tool} must not be advertised"
        );
    } else {
        let (text, structured) = call(&group, tool, input)
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_result(
            case,
            &text,
            structured,
            &fixture["expected"],
            temporary.path(),
        );
    }
    assert_post_filesystem(case, temporary.path(), &fixture_root, &fixture["expected"]);
}

async fn call(group: &FileToolGroup, tool: &str, input: Value) -> Result<(String, Value), String> {
    let token = CancellationToken::new();
    match tool {
        "file_read" => record(group.file_read(parse(input), &token).await),
        "file_glob" => record(group.file_glob(parse(input), &token).await),
        "file_grep" => record(group.file_grep(parse(input), &token).await),
        "file_write" => record(group.file_write(parse(input), &token).await),
        "file_edit" => record(group.file_edit(parse(input), &token).await),
        "file_apply_patch" => record(group.file_apply_patch(parse(input), &token).await),
        "file_index" => {
            let output = group
                .index(parse(input), &token)
                .await
                .map_err(|error| error.to_string())?;
            let structured = serde_json::to_value(&output).expect("structured output");
            Ok((output.model_text().to_owned(), structured))
        }
        other => panic!("not a filesystem tool: {other}"),
    }
}

fn parse<T: DeserializeOwned>(input: Value) -> T {
    serde_json::from_value(input).expect("fixture input")
}

fn record<T: Serialize + ModelText>(
    result: Result<T, FilesystemError>,
) -> Result<(String, Value), String> {
    let output = result.map_err(|error| error.to_string())?;
    let structured = serde_json::to_value(&output).expect("structured output");
    Ok((output.model_text().into_owned(), structured))
}

fn case_limits(configured: &Value, case: &str) -> Option<FilesystemLimits> {
    let overrides = configured.as_object()?;
    let mut limits = FilesystemLimits::default();
    for (key, value) in overrides {
        let value = value
            .as_u64()
            .unwrap_or_else(|| panic!("{case}: limit {key} must be a positive integer"))
            as usize;
        match key.as_str() {
            "maxSearchResults" => limits.max_search_results = value,
            "maxTraversalEntries" => limits.max_traversal_entries = value,
            "maxGlobMatchSteps" => limits.max_glob_match_steps = value,
            other => panic!("{case}: unsupported fixture limit {other}"),
        }
    }
    Some(limits)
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

fn resolve_assets(value: Value, fixture_root: &Path) -> Value {
    match value {
        Value::Object(mut object) if object.contains_key("$asset") => {
            assert_eq!(object.remove("encoding"), Some(json!("utf8")));
            let asset = object
                .remove("$asset")
                .and_then(|value| value.as_str().map(str::to_owned))
                .expect("input asset");
            assert!(object.is_empty(), "unsupported input asset fields");
            Value::String(
                fs::read_to_string(fixture_root.join(asset)).expect("read UTF-8 input asset"),
            )
        }
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, resolve_assets(value, fixture_root)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|value| resolve_assets(value, fixture_root))
                .collect(),
        ),
        other => other,
    }
}

fn assert_result(case: &str, text: &str, structured: Value, expected: &Value, root: &Path) {
    let root = root.to_string_lossy();
    // The root is the sole normalization. Replacing the exact canonical root in strings leaves
    // every semantic field and the text intact.
    assert_eq!(
        text.replace(root.as_ref(), ROOT_PLACEHOLDER),
        expected["contentText"].as_str().expect("expected text"),
        "{case}: model text"
    );
    assert_eq!(
        normalize_root(structured, root.as_ref()),
        expected["structuredContent"],
        "{case}: structured record"
    );
}

fn normalize_root(value: Value, root: &str) -> Value {
    match value {
        Value::String(value) => Value::String(value.replace(root, ROOT_PLACEHOLDER)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|value| normalize_root(value, root))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, normalize_root(value, root)))
                .collect(),
        ),
        other => other,
    }
}

fn assert_post_filesystem(case: &str, root: &Path, fixture_root: &Path, expected: &Value) {
    let expected_files = expected["postFilesystem"]
        .as_array()
        .expect("expected post-filesystem");
    let expected_paths = expected_files
        .iter()
        .map(|file| file["path"].as_str().expect("post path").to_owned())
        .collect::<Vec<_>>();
    let mut actual_paths = Vec::new();
    collect_files(root, root, &mut actual_paths);
    actual_paths.sort();
    assert_eq!(actual_paths, expected_paths, "{case}: complete file state");

    for file in expected_files {
        let relative = file["path"].as_str().expect("post path");
        let expected_content =
            fs::read(fixture_root.join(file["asset"].as_str().expect("post asset")))
                .expect("read expected post asset");
        assert_eq!(
            fs::read(root.join(relative)).expect("read actual post file"),
            expected_content,
            "{case}: post-state content for {relative}"
        );
    }
}

fn collect_files(root: &Path, directory: &Path, output: &mut Vec<String>) {
    for entry in fs::read_dir(directory).expect("read post-state directory") {
        let entry = entry.expect("post-state entry");
        let path = entry.path();
        if entry.file_type().expect("post-state file type").is_dir() {
            collect_files(root, &path, output);
        } else {
            output.push(
                path.strip_prefix(root)
                    .expect("post-state relative path")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
}
