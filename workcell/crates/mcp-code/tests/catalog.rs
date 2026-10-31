#![cfg(feature = "mcp")]

//! Public catalog contract.
//!
//! The committed fixture is the compatibility contract for the tool name, title, description,
//! schema, annotations, and presentation metadata. Regenerate it deliberately when the contract
//! changes; do not relax this assertion to make a diff pass.

use serde_json::Value;
use workcell_mcp_code::{catalog, specs};

const FIXTURE: &str = include_str!("../../../fixtures/mcp-conformance/catalog/v1/code-tools.json");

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
