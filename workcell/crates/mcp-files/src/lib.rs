#![forbid(unsafe_code)]

//! Typed confined or host-managed filesystem tools.

extern crate notify_8 as notify;

#[cfg(unix)]
mod binary;
mod catalog;
mod diff;
#[cfg(unix)]
mod directory_publication;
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
#[cfg(unix)]
mod transfer_inventory;
mod types;
mod workspace;

#[cfg(unix)]
pub use binary::{
    BinaryError, BinaryPublicationContent, PreparedBinaryPublication, VerifiedBinaryFile,
    digest_file,
};
pub use catalog::specs;
#[cfg(unix)]
pub use directory_publication::{DirectoryPublicationStaging, PreparedDirectoryPublication};
pub use document::{
    CONVERTED_READ_NOTICE, DocumentConverter, DocumentExtractionError, DocumentExtractor,
    DocumentKind, document_kind,
};
pub use error::FilesystemError;
pub use group::FileToolGroup;
#[cfg(feature = "index")]
pub use group::fit_index_output;
pub use group::{fit_glob_output, fit_grep_output, mcp_response_size};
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
    SnapshotTreeObserved, SnapshotTreeStamp, SnapshotTreeWalk,
};
pub use types::*;
pub use workcell_tool_contract::{ToolAnnotations, ToolSpec};
pub use workspace::{
    PreparedWorkspaceMutation, RootResourceKind, WorkspaceError, WorkspaceRepositoryResource,
    WorkspaceResolvedPath, WorkspaceSnapshotAccess, WorkspaceSnapshotScope, WorkspaceWatchBatch,
    WorkspaceWatchErrorKind, WorkspaceWatchEvent, WorkspaceWatchFailure, WorkspaceWatchPhase,
    WorkspaceWatcher, root_relative_resource_id, root_relative_resource_scope,
};
