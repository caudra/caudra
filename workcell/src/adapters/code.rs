//! The code group as an MCP tool.

use rmcp::{
    ErrorData,
    model::{CallToolResult, ContentBlock, Tool},
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use workcell_mcp_code::{CodeExecution, CodeInput, CodeToolGroup, Outcome, TOOL_NAME};

use super::{parse_arguments, tool_error};

const CANCELLED: &str = "Code execution cancelled";

#[must_use]
pub fn catalog() -> Vec<Tool> {
    super::catalog(&workcell_mcp_code::specs())
}

pub async fn dispatch(
    group: &CodeToolGroup,
    name: &str,
    arguments: Value,
    cancellation: CancellationToken,
) -> Option<Result<CallToolResult, ErrorData>> {
    if name != TOOL_NAME {
        return None;
    }
    let input = match parse_arguments::<CodeInput>(name, arguments) {
        Ok(input) => input,
        Err(error) => return Some(Ok(tool_error(error))),
    };
    Some(Ok(match group.execute(input, cancellation).await {
        Ok(Some(execution)) => result_content(execution),
        Ok(None) => tool_error(CANCELLED),
        Err(error) => tool_error(error),
    }))
}

/// Only a completed run is a successful result. The envelope rides along either way, so a caller
/// can read why a snippet was rejected, limited, or threw.
fn result_content(execution: CodeExecution) -> CallToolResult {
    let structured = serde_json::to_value(&execution.output).expect("code output serializes");
    let content = vec![ContentBlock::text(execution.model_text)];
    let mut result = match execution.output.outcome {
        Outcome::Completed => CallToolResult::success(content),
        _ => CallToolResult::error(content),
    };
    result.structured_content = Some(structured);
    result
}
