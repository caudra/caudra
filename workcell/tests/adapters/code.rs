//! Public catalog contract and dispatch of the code tool.
//!
//! The committed fixture is the compatibility contract for the tool name, title, description,
//! schema, annotations, and presentation metadata. Regenerate it deliberately when the contract
//! changes; do not relax this assertion to make a diff pass.

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use workcell_mcp::adapters::code::{catalog, dispatch};
use workcell_mcp_code::{CodeConfiguration, CodeToolGroup, TOOL_NAME, specs};

const FIXTURE: &str = include_str!("../../fixtures/mcp-conformance/catalog/v1/code-tools.json");
const UNCHECKED: CodeConfiguration = CodeConfiguration { type_check: false };

async fn group() -> CodeToolGroup {
    CodeToolGroup::new(UNCHECKED)
        .await
        .expect("code tool group")
}

#[test]
fn matches_the_committed_catalog_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("code catalog fixture");
    let actual = serde_json::to_value(catalog()).expect("serialize code catalog");
    assert_eq!(actual, fixture["expected"]["tools"]);
}

#[test]
fn the_neutral_spec_and_the_mcp_tool_agree() {
    let (tool, spec) = (&catalog()[0], &specs()[0]);
    assert_eq!(tool.name, spec.name);
    assert_eq!(*tool.input_schema, spec.input_schema);
    assert_eq!(spec.contract_id, "javascript.execution.v1");
}

#[test]
fn advertises_read_only_closed_world_execution() {
    let tools = catalog();
    let annotations = tools[0].annotations.as_ref().expect("annotations");
    assert_eq!(annotations.read_only_hint, Some(true));
    assert_eq!(annotations.destructive_hint, Some(false));
    assert_eq!(annotations.open_world_hint, Some(false));
}

#[tokio::test]
async fn foreign_tool_names_are_left_for_other_groups() {
    let group = group().await;
    let dispatched = dispatch(
        &group,
        "shell",
        json!({"code": "return 1;"}),
        CancellationToken::new(),
    )
    .await;
    assert!(dispatched.is_none());
}

#[tokio::test]
async fn arguments_outside_the_schema_are_a_tool_error() {
    let group = group().await;
    let result = dispatch(
        &group,
        TOOL_NAME,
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
    let group = group().await;
    let result = dispatch(
        &group,
        TOOL_NAME,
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
