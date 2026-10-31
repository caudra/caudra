//! Protocol-neutral contract metadata and optional MCP conversion for the code executor.
//!
//! The JSON schema is an admission contract, not a security boundary; dispatch validates again.

#[cfg(feature = "mcp")]
use std::sync::Arc;

#[cfg(feature = "mcp")]
use rmcp::model::{MetaObject, Tool, ToolAnnotations};
use schemars::{JsonSchema, SchemaGenerator, generate::SchemaSettings};
use serde_json::{Map, Value, json};
use workcell_tool_contract::{ToolAnnotations as NeutralAnnotations, ToolContract, ToolSpec};

use crate::types::{CodeOutput, DEFAULT_TIMEOUT_SECS, MAX_CODE_BYTES, MAX_TIMEOUT_SECS};

pub(crate) const TOOL_NAME: &str = "code";
const DESCRIPTION: &str = r#"Run a short JavaScript or TypeScript snippet in an isolated interpreter and return its value and printed output.

Use this for computation: arithmetic, date arithmetic, string and text processing, JSON reshaping, regex extraction, sorting and aggregation. Prefer this over the shell tool for anything that is pure computation, because this tool cannot reach the host.

Isolation:
- No filesystem, no network, no environment variables, and no subprocesses. Use the file tools, webfetch, or shell when the task needs any of those.
- Each call runs in a fresh QuickJS interpreter under fixed compute, memory, and stack limits. Nothing persists between calls.
- Date.now() returns the time the call started and does not advance during the run. The timezone is UTC.

Language:
- ES2022 with the standard built-ins such as JSON, Math, Date, RegExp, Map, and Set. There is no Intl, no DOM, Node.js, or Deno API, no require, no import, and no fetch.
- The snippet is the body of an async function: `return` gives the result and `await` works at the top level.
- console.log, console.info, and console.debug write to stdout; console.warn and console.error write to stderr.

Usage notes:
- The code parameter is required and is bounded to 65536 UTF-8 bytes.
- The returned value comes back as JSON. A snippet that returns nothing, or returns undefined, gives null.
- timeoutSec is optional, in seconds from 1 to 30. Omit it unless the snippet is expected to outlast the 5 second default. A value outside that range is rejected rather than clamped.
- Snippets are type checked as strict TypeScript before running unless the operator turns checking off, so most mistakes fail before any output is produced. Type annotations are optional. With checking off, snippets must be plain JavaScript.
- A thrown error is a result with outcome exception that carries the error's name and message, so the caller can correct the snippet and retry."#;

#[must_use]
#[cfg(feature = "mcp")]
pub fn catalog() -> Vec<Tool> {
    specs().iter().map(to_mcp_tool).collect()
}

#[must_use]
pub fn specs() -> Vec<ToolSpec> {
    // Reject unknown fields to keep client mistakes from silently changing execution semantics.
    let schema = json!({"type":"object","additionalProperties":false,"properties":{"code":{"type":"string","minLength":1,"maxLength":MAX_CODE_BYTES,"description":"JavaScript or TypeScript to run as the body of an async function. Its return value is the result."},"timeoutSec":{"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_SECS,"default":DEFAULT_TIMEOUT_SECS,"description":"Optional timeout in seconds, from 1 to 30. Omit it for the 5 second default unless the snippet needs longer; a value outside that range is rejected."}},"required":["code"],"$schema":"http://json-schema.org/draft-07/schema#"});
    // The read-only and closed-world annotations are the inverse of the shell tool's and are
    // accurate: the interpreter has no host function that reaches a file, socket, or environment
    // value. They are still presentation hints; the isolation is the guest's lack of imports.
    vec![
        ToolSpec::new(
            TOOL_NAME,
            Some("Run JavaScript code"),
            DESCRIPTION,
            schema.as_object().expect("schema object").clone(),
            NeutralAnnotations {
                read_only_hint: Some(true),
                destructive_hint: Some(false),
                idempotent_hint: Some(false),
                open_world_hint: Some(false),
            },
            "javascript.result.v1",
            ToolContract::new("javascript.execution.v1", "v1", "v1"),
        )
        .with_output_schema(output_schema::<CodeOutput>()),
    ]
}

#[cfg(feature = "mcp")]
fn to_mcp_tool(spec: &ToolSpec) -> Tool {
    let tool = Tool::new(
        spec.name,
        spec.description.clone(),
        Arc::new(spec.input_schema.clone()),
    );
    let tool = match spec.title {
        Some(title) => tool.with_title(title),
        None => tool,
    };
    let tool = tool.with_raw_output_schema(Arc::new(
        spec.output_schema.clone().expect("code output schema"),
    ));
    tool.with_annotations(ToolAnnotations::from_raw(
        None,
        spec.annotations.read_only_hint,
        spec.annotations.destructive_hint,
        spec.annotations.idempotent_hint,
        spec.annotations.open_world_hint,
    ))
    .with_meta(MetaObject(spec.extension_metadata()))
}

fn output_schema<T: JsonSchema>() -> Map<String, Value> {
    Value::from(SchemaGenerator::new(SchemaSettings::draft07()).into_root_schema_for::<T>())
        .as_object()
        .expect("output schema is an object")
        .clone()
}

#[cfg(all(test, feature = "mcp"))]
mod tests {
    use super::*;

    #[test]
    fn advertises_read_only_closed_world_execution() {
        let tools = catalog();
        let annotations = tools[0].annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(false));
    }
}
