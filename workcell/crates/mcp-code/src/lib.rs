//! Typed isolated JavaScript execution with an optional MCP adapter.
//!
//! Each call runs in a fresh QuickJS guest under wasmtime (`workcell-js-runtime`). The guest has
//! no host functions besides `console`, so a snippet can reach no file, socket, or environment
//! value. That isolation is a property of what the guest imports, not of anything the snippet is
//! asked to respect.

#![forbid(unsafe_code)]

mod catalog;
mod group;
mod types;

#[cfg(feature = "mcp")]
pub use catalog::catalog;
pub use catalog::specs;
pub use group::{CodeBuildError, CodeConfiguration, CodeToolGroup};
// These limits are public because hosts may need to describe the same contract outside MCP.
pub use types::{
    CodeException, CodeExecution, CodeInput, CodeOutput, DEFAULT_TIMEOUT_MS, DEFAULT_TIMEOUT_SECS,
    MAX_CODE_BYTES, MAX_TIMEOUT_MS, MAX_TIMEOUT_SECS, Outcome, PreparedCode,
};
pub use workcell_tool_contract::{ToolAnnotations, ToolSpec};
