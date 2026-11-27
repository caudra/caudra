//! The execution-environment disclosure as an MCP tool.

use rmcp::model::{CallToolResult, Tool};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use workcell_environment::{ExecutionEnvironmentDisclosure, ToolGroupDisclosure, spec};

use super::{success_result, tool_error};

const INVALID_ARGUMENTS: &str =
    "Invalid arguments for tool execution_environment: expected an empty object";

#[must_use]
pub fn tool() -> Tool {
    super::tool(&spec())
}

pub async fn call_tool(
    disclosure: &ExecutionEnvironmentDisclosure,
    arguments: Value,
    groups: ToolGroupDisclosure,
    cancellation: CancellationToken,
) -> CallToolResult {
    if !matches!(&arguments, Value::Object(values) if values.is_empty()) {
        return tool_error(INVALID_ARGUMENTS);
    }
    match disclosure.inspect(groups, cancellation).await {
        Ok(result) => success_result(result.model_text, &result.output),
        Err(error) => tool_error(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolResult, ContentBlock};
    use serde_json::{Value, json};
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;
    use workcell_environment::{
        ExecutionEnvironmentDisclosure, ExecutionEnvironmentError, ToolGroupDisclosure, spec,
    };

    use super::{INVALID_ARGUMENTS, call_tool, tool};

    const FIXTURE: &str =
        include_str!("../../fixtures/mcp-conformance/catalog/v1/execution-environment-tool.json");

    fn text(result: &CallToolResult) -> &str {
        let ContentBlock::Text(text) = &result.content[0] else {
            panic!("expected text content");
        };
        &text.text
    }

    #[test]
    fn tool_catalog_matches_conformance_fixture() {
        let fixture: Value = serde_json::from_str(FIXTURE).expect("execution-environment fixture");
        assert_eq!(
            serde_json::to_value(tool()).unwrap(),
            fixture["expected"]["tools"][0]
        );
        let neutral = spec();
        let mcp = tool();
        assert_eq!(neutral.name, mcp.name);
        assert_eq!(neutral.input_schema, *mcp.input_schema);
        assert_eq!(neutral.contract_id, "execution-environment.snapshot.v1");
    }

    #[tokio::test]
    async fn tool_collects_fresh_workspace_state_and_changes_revision() {
        let root = tempdir().unwrap();
        let disclosure = ExecutionEnvironmentDisclosure::collect(Some(root.path())).await;
        let groups = ToolGroupDisclosure {
            files: true,
            web: false,
            shell: true,
            code: false,
            source_code: true,
        };
        let first = call_tool(&disclosure, json!({}), groups, CancellationToken::new()).await;
        let first = first.structured_content.unwrap();
        assert_eq!(
            first["workspace"]["packageManager"],
            json!({"lockfiles": []})
        );

        tokio::fs::write(
            root.path().join("package.json"),
            br#"{"packageManager":"pnpm@10.1.0","name":"must-not-leak"}"#,
        )
        .await
        .unwrap();
        tokio::fs::write(root.path().join("pnpm-lock.yaml"), b"must-not-leak")
            .await
            .unwrap();

        let second = call_tool(&disclosure, json!({}), groups, CancellationToken::new()).await;
        let text = text(&second).to_owned();
        let second = second.structured_content.unwrap();
        assert_ne!(first["snapshotRevision"], second["snapshotRevision"]);
        assert_eq!(
            second["workspace"]["packageManager"],
            json!({
                "declared": {"name": "pnpm", "version": "10.1.0"},
                "inferred": "pnpm",
                "lockfiles": ["pnpm-lock.yaml"]
            })
        );
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), second);
        assert!(!text.contains("must-not-leak"));
        assert!(!text.contains(root.path().to_string_lossy().as_ref()));
    }

    /// The inspection runs to its end once admitted, so a call cancelled before it starts answers
    /// with the cancellation however the race resolves.
    #[tokio::test]
    async fn tool_rejects_arguments_and_reports_cancellation_as_a_tool_error() {
        let disclosure = ExecutionEnvironmentDisclosure::new(None).await;
        let invalid = call_tool(
            &disclosure,
            json!({"refresh": true}),
            ToolGroupDisclosure::default(),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(invalid.is_error, Some(true));
        assert_eq!(text(&invalid), INVALID_ARGUMENTS);

        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let cancelled = call_tool(
            &disclosure,
            json!({}),
            ToolGroupDisclosure::default(),
            cancellation,
        )
        .await;
        assert_eq!(cancelled.is_error, Some(true));
        assert_eq!(
            text(&cancelled),
            ExecutionEnvironmentError::Cancelled.to_string()
        );
    }
}
