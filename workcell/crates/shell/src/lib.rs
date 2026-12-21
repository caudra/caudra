//! Protocol-neutral shell execution.
//!
//! The crate exposes typed prepare/execute APIs. Initial working-directory validation is not a
//! sandbox: commands inherit the host process's authority.

#![forbid(unsafe_code)]

pub mod bash;
// Process and output internals stay private so all callers retain lifecycle cleanup and bounds.
mod capture;
mod catalog;
mod group;
mod output;
mod permission;
mod process;
mod progress;
mod types;
mod workdir;

pub use capture::{CapturedOutput, OutputCapture, OutputFilter};
pub use catalog::{TOOL_NAME, specs};
pub use group::{ShellBuildError, ShellEnvironment, ShellPreparationError, ShellToolGroup};
pub use output::{OUTPUT_LIMIT_BYTES, RenderedStream, STREAM_CAPTURE_BYTES, StreamDecoder};
pub use permission::{ShellPermissionPolicy, analyze_bash_command, analyze_command};
// These limits are public because hosts may need to describe the same contract.
pub use progress::ShellProgressSink;
pub use types::{
    DEFAULT_TIMEOUT_MS, DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_MS, MAX_TIMEOUT_SECS, PreparedShell,
    ShellCommandAnalysis, ShellCommandScope, ShellExecution, ShellFilterInfo, ShellInput,
    ShellOutput, ShellPolicyDecision, ShellProgressChunk, ShellStream, ShellWord,
};
pub use workcell_tool_contract::{ToolAnnotations, ToolSpec};
pub use workdir::STALE_WORKDIR_ERROR;
