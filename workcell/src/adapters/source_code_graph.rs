//! The source-code graph group as MCP tools.
//!
//! This adds no behaviour, no policy, and no second source of truth: a native host calling
//! `source_code_refs` and an MCP client calling it run the same code and receive the same record.

use rmcp::{
    ErrorData,
    model::{CallToolResult, Tool},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use workcell_mcp_source_code_graph::{
    ModelText, SelectorRefusal, Shrinkable, SourceCodeContextInput, SourceCodeGraphError,
    SourceCodeGraphToolGroup, SourceCodeRefsInput, fit,
};

use super::{structured_result, tool_error};

const SERIALIZATION_FAILED: &str = "Failed to serialize source-code-graph result";

/// Fresh values, so a composing server may augment its own copy.
#[must_use]
pub fn catalog() -> Vec<Tool> {
    super::catalog(&workcell_mcp_source_code_graph::specs())
}

pub async fn dispatch(
    group: &SourceCodeGraphToolGroup,
    name: &str,
    arguments: Value,
    token: CancellationToken,
) -> Option<Result<CallToolResult, ErrorData>> {
    Some(match name {
        "source_code_context" => match parse::<SourceCodeContextInput>(name, arguments) {
            Ok(input) => complete(group.source_code_context(input, None, &token).await),
            Err(message) => Ok(tool_error(message)),
        },
        "source_code_refs" => match parse::<SourceCodeRefsInput>(name, arguments) {
            Ok(input) => selectable(group.source_code_refs(input, None, &token).await),
            Err(message) => Ok(tool_error(message)),
        },
        _ => return None,
    })
}

/// Absent arguments read as an empty object, so the error names the missing field.
fn parse<T: DeserializeOwned>(name: &str, arguments: Value) -> Result<T, String> {
    let arguments = if arguments.is_null() {
        Value::Object(Map::new())
    } else {
        arguments
    };
    serde_json::from_value(arguments).map_err(|error| format!("Invalid {name} arguments: {error}"))
}

fn complete<T>(result: Result<T, SourceCodeGraphError>) -> Result<CallToolResult, ErrorData>
where
    T: Serialize + ModelText + Clone + Shrinkable,
{
    match result {
        Ok(output) => emit(fit(output)),
        Err(error) => Ok(tool_error(error.to_string())),
    }
}

/// A refusal is a successful call carrying a refusal record, not a protocol error. The caller
/// asked a well-formed question about a symbol that does not exist, and the useful answer is the
/// did-you-mean list, which an error envelope has nowhere to put.
fn selectable<T>(
    result: Result<Result<T, SelectorRefusal>, SourceCodeGraphError>,
) -> Result<CallToolResult, ErrorData>
where
    T: Serialize + ModelText + Clone + Shrinkable,
{
    match result {
        Ok(Ok(output)) => emit(fit(output)),
        Ok(Err(refusal)) => emit(refusal),
        Err(error) => Ok(tool_error(error.to_string())),
    }
}

fn emit(output: impl Serialize + ModelText) -> Result<CallToolResult, ErrorData> {
    let structured = serde_json::to_value(&output)
        .map_err(|_| ErrorData::internal_error(SERIALIZATION_FAILED, None))?;
    Ok(structured_result(
        output.model_text().into_owned(),
        structured,
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;
    use workcell_mcp_source_code_graph::SourceCodeGraphToolGroup;

    use super::dispatch;

    const MISSING_TASK: &str = "missing field `task`";

    async fn group(directory: &TempDir) -> SourceCodeGraphToolGroup {
        SourceCodeGraphToolGroup::new(directory.path(), None)
            .await
            .expect("group")
    }

    #[tokio::test]
    async fn an_unknown_tool_name_is_not_claimed() {
        let directory = TempDir::new().expect("temp dir");
        let group = group(&directory).await;
        assert!(
            dispatch(&group, "file_read", Value::Null, CancellationToken::new())
                .await
                .is_none(),
            "a composing server must be able to offer other groups"
        );
    }

    #[tokio::test]
    async fn malformed_arguments_are_rejected_without_running_a_crawl() {
        let directory = TempDir::new().expect("temp dir");
        let group = group(&directory).await;
        let result = dispatch(
            &group,
            "source_code_refs",
            json!({ "symbol": "alpha", "unknownField": 1 }),
            CancellationToken::new(),
        )
        .await
        .expect("claimed")
        .expect("returns a result");
        assert_eq!(result.is_error, Some(true));
    }

    #[tokio::test]
    async fn absent_arguments_are_treated_as_an_empty_object() {
        let directory = TempDir::new().expect("temp dir");
        let group = group(&directory).await;
        let result = dispatch(
            &group,
            "source_code_context",
            Value::Null,
            CancellationToken::new(),
        )
        .await
        .expect("claimed")
        .expect("returns a result");
        assert_eq!(result.is_error, Some(true));
        let text = serde_json::to_string(&result.content).expect("serialize");
        assert!(
            text.contains(MISSING_TASK),
            "null must parse as an empty object, so the error names the missing field: {text}"
        );
    }
}
