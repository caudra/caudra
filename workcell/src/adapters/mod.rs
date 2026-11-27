//! MCP projections of the protocol-neutral tool groups.
//!
//! Each catalog is derived from the group's `ToolSpec`s, and each dispatcher parses a tool call
//! and runs the group's native methods. A dispatcher returns `None` for a name its group does not
//! own, so the server can compose groups without a second routing table.

pub mod code;
pub mod environment;
pub mod files;
pub mod shell;
pub mod source_code_graph;
pub mod web;

use std::sync::Arc;

use rmcp::model::{CallToolResult, ContentBlock, MetaObject, Tool, ToolAnnotations};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use workcell_tool_contract::ToolSpec;

fn tool(spec: &ToolSpec) -> Tool {
    let tool = Tool::new(
        spec.name,
        spec.description.clone(),
        Arc::new(spec.input_schema.clone()),
    );
    let tool = match spec.title {
        Some(title) => tool.with_title(title),
        None => tool,
    };
    tool.with_raw_output_schema(Arc::new(
        spec.output_schema
            .clone()
            .expect("every Workcell tool declares an output schema"),
    ))
    .with_annotations(ToolAnnotations::from_raw(
        None,
        spec.annotations.read_only_hint,
        spec.annotations.destructive_hint,
        spec.annotations.idempotent_hint,
        spec.annotations.open_world_hint,
    ))
    .with_meta(MetaObject(spec.extension_metadata()))
}

fn catalog(specs: &[ToolSpec]) -> Vec<Tool> {
    specs.iter().map(tool).collect()
}

fn parse_arguments<T: DeserializeOwned>(name: &str, arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments)
        .map_err(|error| format!("Invalid arguments for tool {name}: {error}"))
}

/// A result whose text block is the model rendering and whose structured content is the record.
fn structured_result(model_text: String, structured: Value) -> CallToolResult {
    let mut result = CallToolResult::default();
    result.content = vec![ContentBlock::text(model_text)];
    result.structured_content = Some(structured);
    result
}

/// A result marked successful, for a record that always serializes.
fn success_result(model_text: String, output: &impl Serialize) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(model_text)]);
    result.structured_content = Some(serde_json::to_value(output).expect("tool output serializes"));
    result
}

fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}
