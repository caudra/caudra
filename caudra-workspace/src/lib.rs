//! Validated workspace paths, local project keys, and the change record
//! service of a session directory.

#![forbid(unsafe_code)]

mod changes;
mod error;
mod identity;
mod operation;
mod path;
pub mod path_components;

pub use changes::{
    ChangeOperationPreview, ChangeOperationResult, CleanupPreview, CleanupSummary, HolderPage,
    HolderSummary, OpenRecord, PendingRevert, PreparedChangeOperation, RecordLimits, RecordListing,
    RecordPage, RecordRequest, RecordScope, RecordState, RecordSummary, RecordedPath,
    ReleaseSelection, ReleaseSummary, RevertChangeKind, RevertConflict, RevertConflictKind,
    RevertCounts, RevertDirection, RevertPath, RevertPreview, RevertState, RevertStatus,
    UnrecordedReason, WorkspaceChangeService,
};
pub use error::{InvalidResponseKind, WorkspaceError};
pub use identity::{
    IdentifierError, OperationId, ProjectKey, RecordHolder, RecordTicket, RevertId,
};
pub use operation::{
    CancellationResult, OperationError, OperationHandle, OperationPhase, OperationState,
    OperationStatus, ReleaseResult,
};
pub use path::{WorkspacePath, WorkspacePathError};
