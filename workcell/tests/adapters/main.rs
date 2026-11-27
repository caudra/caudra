//! The MCP adapters over each tool group: catalogs against the committed conformance fixtures,
//! and dispatch from a tool call to a complete result.

mod code;
mod files;
#[cfg(unix)]
mod files_conformance;
mod shell;
#[cfg(unix)]
mod shell_conformance;
mod source_code_graph;
mod web;
#[path = "../../crates/mcp-web/tests/support/mod.rs"]
mod web_support;
