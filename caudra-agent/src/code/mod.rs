//! The `code` tool's runtime: JavaScript a snippet runs in an isolated runtime, and the host
//! modules it reaches beyond the language.
//!
//! The gateway answers the snippet's calls and the runner executes the snippet. A [`module::HostModule`] describes
//! the calls it offers; only the gateway authorizes, records and runs them.

pub mod app_tabs;
pub mod apps;
pub mod args;
pub mod board;
pub mod decide;
pub mod declarations;
pub mod drawing;
pub mod editors;
pub mod embed;
pub mod gateway;
pub mod graph;
pub mod history;
pub mod hooks;
pub mod hosted;
pub mod integrations;
pub mod js;
pub mod messaging;
pub mod models;
pub mod module;
pub mod names;
pub mod office;
pub mod output;
pub mod pdf;
pub mod pstack;
pub mod render;
pub mod repeats;
pub mod resume;
pub mod runner;
pub mod sheet;
pub mod tool_module;
pub mod types;
pub mod typst;
pub mod versions;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_providers::{ContentBlock, Message};

use self::module::ModuleDoc;
use self::runner::{ReplSlot, SharedRepl};
use self::versions::{SeenFiles, SeenVersions};
use crate::tools::CODE_TOOL_NAME;

/// The language a `code` card highlights a snippet as: TypeScript, which plain JavaScript also is.
pub const CODE_LANGUAGE: &str = "typescript";

/// Every host module, in the order the `code` tool's description and `help()` list them. The
/// list is the same for every session; what a session can reach shows in `help()`.
pub static MODULE_DOCS: &[&ModuleDoc] = &[
    &history::DOC,
    &board::DOC,
    &messaging::DOC,
    &crate::mcp::code::module::DOC,
    &decide::DOC,
    &models::DOC,
    &embed::DOC,
    &tool_module::IMAGE_DOC,
    &tool_module::RENDER_DOC,
    &tool_module::SHEET_DOC,
    &tool_module::DRAWING_DOC,
    &tool_module::GRAPH_DOC,
    &tool_module::TYPST_DOC,
    &tool_module::PDF_DOC,
    &tool_module::DOCS_DOC,
    &tool_module::HOST_DOC,
    &hooks::DOC,
    &tool_module::BROWSER_DOC,
    &tool_module::COMPUTER_DOC,
    &integrations::DOC,
    &apps::DOC,
];

/// One agent's `code` state, so a subagent's variables never mix with its parent's. A module that
/// keeps per-agent state beyond what [`crate::tools::ToolContext`] already carries holds it here.
#[derive(Clone)]
pub struct CodeSession {
    /// Held for the whole of a run, so one agent's runs never interleave.
    repl: SharedRepl,
    /// The read-first calls, as `image.generate`, whose reference this agent has been shown since
    /// its context last lost it.
    references: Arc<Mutex<HashSet<String>>>,
    /// The ids of the `code` calls in this agent's conversation, oldest first.
    calls: Arc<Mutex<Vec<String>>>,
    /// The workbook and drawing versions this agent's `sheet` and `drawing` calls last saw.
    seen: SeenFiles,
    /// The SHA-256 of every graph file version this agent's `graph` calls returned, which a
    /// graph diff may compare with.
    graph_versions: Arc<Mutex<HashSet<String>>>,
}

impl CodeSession {
    /// `history` says whether the conversation ran `code` before: if it did, the variables those
    /// runs kept died with the agent that ran them, and the next run says so.
    pub fn new(history: &[Message]) -> Self {
        let calls: Vec<String> = history
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } if name == CODE_TOOL_NAME => {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect();
        Self {
            repl: ReplSlot::shared(!calls.is_empty()),
            references: Arc::default(),
            calls: Arc::new(Mutex::new(calls)),
            seen: SeenFiles::default(),
            graph_versions: Arc::default(),
        }
    }

    /// Works with `seen`, the versions a session's record keeps, in place of its own.
    pub fn with_seen(mut self, seen: SeenFiles) -> Self {
        self.seen = seen;
        self
    }

    pub fn repl(&self) -> &SharedRepl {
        &self.repl
    }

    /// Adds the `code` call `id` to the conversation and returns every one in it.
    pub fn conversation_with(&self, id: &str) -> Vec<String> {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        if !calls.iter().any(|call| call == id) {
            calls.push(id.to_owned());
        }
        calls.clone()
    }

    pub fn seen(&self) -> &SeenFiles {
        &self.seen
    }

    pub fn sheets(&self) -> &SeenVersions {
        &self.seen.sheets
    }

    pub fn drawings(&self) -> &SeenVersions {
        &self.seen.drawings
    }

    pub fn keep_graph_version(&self, sha256: &str) {
        self.graph_versions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(sha256.to_owned());
    }

    pub fn has_graph_version(&self, sha256: &str) -> bool {
        self.graph_versions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(sha256)
    }

    pub fn has_read(&self, call: &str) -> bool {
        self.read().contains(call)
    }

    /// Every reference read, sorted.
    pub fn read_references(&self) -> Vec<String> {
        let mut read: Vec<String> = self.read().iter().cloned().collect();
        read.sort();
        read
    }

    pub fn mark_read(&self, calls: impl IntoIterator<Item = String>) {
        self.read().extend(calls);
    }

    /// After the context dropped the references it was shown, as a compaction does.
    pub fn forget_references(&self) {
        self.read().clear();
    }

    fn read(&self) -> MutexGuard<'_, HashSet<String>> {
        self.references
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for CodeSession {
    fn default() -> Self {
        Self::new(&[])
    }
}
