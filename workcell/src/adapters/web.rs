//! The web group as MCP tools.

use rmcp::{
    ErrorData,
    model::{CallToolResult, Tool},
};
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use workcell_mcp_web::{
    WebToolGroup, WebfetchInput, WebsearchExecutionConfiguration, WebsearchInput,
};

use super::{parse_arguments, structured_result, tool_error};

const SERIALIZATION_FAILED: &str = "Failed to serialize web tool result";

/// Fresh tools in compatibility order: `websearch`, then `webfetch`.
#[must_use]
pub fn catalog(current_year: i32, configuration: &WebsearchExecutionConfiguration) -> Vec<Tool> {
    super::catalog(&workcell_mcp_web::specs(current_year, configuration))
}

/// Invalid arguments and operational webfetch failures are tool errors. Websearch provider
/// failures stay successful, error-shaped results.
pub async fn dispatch(
    group: &WebToolGroup,
    name: &str,
    arguments: Value,
    cancellation: CancellationToken,
) -> Option<Result<CallToolResult, ErrorData>> {
    let result = match name {
        "websearch" => match parse_arguments::<WebsearchInput>(name, arguments) {
            Ok(input) => match group.websearch(input, cancellation).await {
                Ok(execution) => success(execution.model_text, execution.output),
                Err(error) => Ok(tool_error(error)),
            },
            Err(error) => Ok(tool_error(error)),
        },
        "webfetch" => match parse_arguments::<WebfetchInput>(name, arguments) {
            Ok(input) => match group.webfetch(input, cancellation).await {
                Ok(execution) => success(execution.model_text, execution.output),
                Err(error) => Ok(tool_error(error.to_string())),
            },
            Err(error) => Ok(tool_error(error)),
        },
        _ => return None,
    };
    Some(result)
}

fn success(model_text: String, output: impl Serialize) -> Result<CallToolResult, ErrorData> {
    let structured = serde_json::to_value(output).map_err(|error| {
        ErrorData::internal_error(SERIALIZATION_FAILED, Some(Value::String(error.to_string())))
    })?;
    Ok(structured_result(model_text, structured))
}
