use rmcp::model::ContentBlock;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;
use workcell_mcp::adapters::files::{catalog, dispatch};
use workcell_mcp_files::{FileToolGroup, specs};

const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";
const FIRST_LINE_OF_TWO: &str =
    "1: visible\n[truncated: showing lines up to 1 of 2; continue with offset=2]";

fn expected_tools(fixture: &str) -> Value {
    let fixture: Value = serde_json::from_str(fixture).expect("filesystem catalog fixture");
    fixture["expected"]["tools"].clone()
}

#[test]
fn exposes_exact_order_titles_schemas_annotations_and_presentations() {
    let expected = expected_tools(include_str!(
        "../../fixtures/mcp-conformance/catalog/v1/filesystem-tools.json"
    ));
    let actual = serde_json::to_value(catalog(true)).expect("serialize filesystem catalog");
    assert_eq!(actual, expected);
}

#[test]
fn read_only_catalog_omits_the_mutation_tools() {
    let expected = expected_tools(include_str!(
        "../../fixtures/mcp-conformance/catalog/v1/filesystem-tools-read-only.json"
    ));
    let actual = serde_json::to_value(catalog(false)).expect("serialize read-only catalog");
    assert_eq!(actual, expected);
}

/// Enumeration and resolution must agree: a name the catalog does not advertise
/// is not owned by this group and must fall through to the composing server.
#[tokio::test]
async fn read_only_dispatch_does_not_own_mutation_names() {
    let root = tempdir().expect("root");
    std::fs::write(root.path().join("present.txt"), "present\n").expect("file");
    let group = FileToolGroup::new(root.path(), false, None)
        .await
        .expect("group");
    for (name, arguments) in [
        (
            "file_write",
            json!({"filePath": "new.txt", "content": "written"}),
        ),
        (
            "file_edit",
            json!({"filePath": "present.txt", "oldString": "present", "newString": "changed"}),
        ),
        (
            "file_apply_patch",
            json!({"patchText": "*** Begin Patch\n*** Add File: added.txt\n+added\n*** End Patch\n"}),
        ),
    ] {
        assert!(
            dispatch(&group, name, arguments, CancellationToken::new())
                .await
                .is_none(),
            "{name} must not be dispatchable without write access"
        );
    }
    assert!(!root.path().join("new.txt").exists());
    assert!(!root.path().join("added.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.path().join("present.txt")).expect("read"),
        "present\n"
    );
}

/// A stale `dryRun` argument must fail loudly instead of being dropped into an
/// unintended write.
#[tokio::test]
async fn mutation_dispatch_rejects_unknown_arguments() {
    let root = tempdir().expect("root");
    let group = FileToolGroup::new(root.path(), true, None)
        .await
        .expect("group");
    let rejected = dispatch(
        &group,
        "file_write",
        json!({"filePath": "new.txt", "content": "written", "dryRun": true}),
        CancellationToken::new(),
    )
    .await
    .expect("known tool")
    .expect("tool error, not protocol error");
    assert_eq!(rejected.is_error, Some(true));
    assert!(!root.path().join("new.txt").exists());
}

#[tokio::test]
async fn dispatch_routes_known_names_and_separates_rendering_from_record() {
    let root = tempdir().expect("root");
    std::fs::write(root.path().join("visible.txt"), "visible\n").expect("file");
    let group = FileToolGroup::new(root.path(), false, None)
        .await
        .expect("group");
    let result = dispatch(
        &group,
        "file_read",
        json!({"filePath": "visible.txt", "limit": 1}),
        CancellationToken::new(),
    )
    .await
    .expect("known tool")
    .expect("protocol success");
    assert_eq!(result.is_error, None);
    let structured = result.structured_content.expect("structured content");
    let ContentBlock::Text(content) = &result.content[0] else {
        panic!("expected text content");
    };
    // The content block is the model-facing rendering and the structured
    // content is the canonical record, so neither restates the other.
    assert_eq!(content.text, FIRST_LINE_OF_TWO);
    assert_eq!(structured["text"], json!("visible"));
    assert_eq!(structured["lineStart"], json!(1));
    assert_eq!(structured.get("numberedText"), None);

    let invalid = dispatch(
        &group,
        "file_read",
        json!({"filePath": "visible.txt", "limit": -1}),
        CancellationToken::new(),
    )
    .await
    .expect("known tool")
    .expect("tool error, not protocol error");
    assert_eq!(invalid.is_error, Some(true));

    assert!(
        dispatch(
            &group,
            "not_a_file_tool",
            json!({}),
            CancellationToken::new()
        )
        .await
        .is_none()
    );
}

#[tokio::test]
async fn index_dispatch_returns_bare_model_text_and_complete_structured_content() {
    let root = tempdir().expect("root");
    std::fs::write(root.path().join("source.rs"), "pub fn run() {}\n").expect("file");
    let group = FileToolGroup::new(root.path(), false, None)
        .await
        .expect("group");
    let result = dispatch(
        &group,
        "file_index",
        json!({"path": "source.rs"}),
        CancellationToken::new(),
    )
    .await
    .expect("known")
    .expect("result");
    let ContentBlock::Text(content) = &result.content[0] else {
        panic!("expected text")
    };
    assert_eq!(content.text, "fns:\n  pub run() [1]");
    // The outline is the content block. The record carries `lines`, which the
    // outline is joined from, so it is not repeated in structured output.
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured.get("skeleton"), None);
    assert_eq!(
        structured["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n"),
        content.text
    );

    let directory = dispatch(
        &group,
        "file_index",
        json!({"path": "."}),
        CancellationToken::new(),
    )
    .await
    .expect("known")
    .expect("result");
    let ContentBlock::Text(directory_text) = &directory.content[0] else {
        panic!("expected text")
    };
    assert_eq!(directory_text.text, "source.rs");
    assert_eq!(
        directory.structured_content.as_ref().unwrap()["kind"],
        "directory"
    );

    for arguments in [
        json!({"path": ""}),
        json!({"path": "source.rs", "extra": true}),
    ] {
        let invalid = dispatch(&group, "file_index", arguments, CancellationToken::new())
            .await
            .expect("known")
            .expect("tool error");
        assert_eq!(invalid.is_error, Some(true));
    }
}

#[tokio::test]
async fn index_dispatch_fits_escape_heavy_source_into_a_successful_result() {
    let root = tempdir().expect("root");
    let escaped = "\\".repeat(900);
    let source = (0..60)
        .map(|index| format!("<div id=\"item-{index}-{escaped}\"></div>\n"))
        .collect::<String>();
    std::fs::write(root.path().join("escaped.html"), source).expect("file");
    let group = FileToolGroup::new(root.path(), false, None)
        .await
        .expect("group");

    let result = dispatch(
        &group,
        "file_index",
        json!({"path": "escaped.html"}),
        CancellationToken::new(),
    )
    .await
    .expect("known")
    .expect("successful bounded result");
    assert_ne!(result.is_error, Some(true));
    let ContentBlock::Text(content) = &result.content[0] else {
        panic!("expected text")
    };
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["truncated"], true);
    assert_eq!(structured.get("skeleton"), None);
    assert_eq!(
        structured["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n"),
        content.text
    );
    assert_eq!(
        structured["lines"].as_array().unwrap().last().unwrap()["text"],
        "[truncated]"
    );
}

#[tokio::test]
async fn dispatch_surfaces_cancellation_as_a_tool_error() {
    let root = tempdir().expect("root");
    let group = FileToolGroup::new(root.path(), false, None)
        .await
        .expect("group");
    let token = CancellationToken::new();
    token.cancel();
    let result = dispatch(&group, "file_glob", json!({"pattern": "*"}), token)
        .await
        .expect("known")
        .expect("tool result");
    assert_eq!(result.is_error, Some(true));
    let ContentBlock::Text(content) = &result.content[0] else {
        panic!("expected text");
    };
    assert_eq!(content.text, "Operation aborted");
}

#[test]
fn catalog_has_compatible_order_annotations_and_metadata() {
    let tools = catalog(true);
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        [
            "file_read",
            "file_glob",
            "file_grep",
            "file_write",
            "file_edit",
            "file_apply_patch",
            "file_index",
        ]
    );
    assert_eq!(
        tools[0].annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    assert_eq!(
        tools[3].annotations.as_ref().unwrap().idempotent_hint,
        Some(true)
    );
    assert_eq!(
        tools[0].meta.as_ref().unwrap().0[workcell_tool_contract::PRESENTATION_METADATA_KEY],
        json!("file.read.v1")
    );
    assert_eq!(tools[0].input_schema["$schema"], json!(DRAFT_07));

    for (spec, tool) in specs(true).iter().zip(&tools) {
        assert_eq!(spec.name, tool.name);
        assert_eq!(spec.description, tool.description.as_deref().unwrap());
        assert_eq!(&spec.input_schema, tool.input_schema.as_ref());
        assert_eq!(
            spec.presentation,
            tool.meta.as_ref().unwrap().0[workcell_tool_contract::PRESENTATION_METADATA_KEY]
        );
    }
}

#[test]
fn read_only_catalog_omits_every_mutation_tool_and_keeps_order() {
    let names = catalog(false)
        .iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    assert_eq!(names, ["file_read", "file_glob", "file_grep", "file_index"]);
    assert_eq!(specs(false).len(), names.len());
}
