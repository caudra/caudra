#![forbid(unsafe_code)]

//! Typed confined or host-managed filesystem tools.

mod catalog;
#[cfg(unix)]
mod descriptor;
mod diff;
mod document;
mod error;
mod gitignore;
mod glob;
#[cfg(test)]
mod glob_tests;
mod group;
#[cfg(feature = "index")]
mod index;
mod model_text;
mod mutation_operations;
mod operations;
mod patch;
mod path_policy;
mod prepared;
mod read_operations;
mod snapshot_tree;
mod text;
mod types;

pub use catalog::specs;
pub use document::{
    CONVERTED_READ_NOTICE, DocumentConverter, DocumentExtractionError, DocumentExtractor,
    DocumentKind, document_kind,
};
pub use error::FilesystemError;
pub use group::FileToolGroup;
#[cfg(feature = "index")]
pub use index::*;
pub use model_text::{ModelText, limit_clamped_notice};
#[cfg(feature = "index")]
pub use prepared::PreparedFileIndex;
pub use prepared::{
    PreparedFileEdit, PreparedFileGlob, PreparedFileGrep, PreparedFilePatch, PreparedFileRead,
    PreparedFileWrite,
};
pub use snapshot_tree::{
    SnapshotTreeContent, SnapshotTreeEntry, SnapshotTreeError, SnapshotTreeExpected,
    SnapshotTreeFile, SnapshotTreeLimit, SnapshotTreeLimits, SnapshotTreeLink, SnapshotTreeNode,
    SnapshotTreeObserved, SnapshotTreeStamp, SnapshotTreeWalk, WorkspaceSnapshotAccess,
};
pub use types::*;
pub use workcell_tool_contract::{ToolAnnotations, ToolSpec};
