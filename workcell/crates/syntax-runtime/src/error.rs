use std::fmt;
use std::sync::Arc;

use wasmtime::Trap;

use crate::abi::{DecodeError, QueryError, Status};

/// Why a call into the syntax guest failed. Every variant leaves the caller's file unparsed; the
/// guest instance a trap or invalid output came from is discarded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SyntaxError {
    #[error("the syntax runtime is unavailable: {0}")]
    Unavailable(Arc<str>),
    #[error("parsing ran past its deadline")]
    Deadline,
    #[error("parsing was cancelled")]
    Cancelled,
    #[error("the syntax guest trapped ({kind})")]
    Trapped { kind: TrapKind },
    /// The same grammar and source trapped the guest before, so it is refused until it changes.
    #[error(
        "this source trapped the syntax guest before ({kind}) and is not parsed again until it changes"
    )]
    Remembered { kind: TrapKind },
    #[error("the syntax guest returned invalid output: {0}")]
    InvalidOutput(#[from] InvalidOutput),
    #[error("the syntax guest refused the call with {0:?}")]
    Refused(Status),
    #[error("the query does not compile at row {}, column {}: {}", .0.row, .0.column, .0.message)]
    Query(QueryError),
    /// The document's guest tree was lost, and reparsing its source gave other nodes than the ones
    /// the caller holds.
    #[error("the document was reparsed from its source and its nodes changed")]
    Reparsed,
}

impl From<DecodeError> for SyntaxError {
    fn from(error: DecodeError) -> Self {
        Self::InvalidOutput(error.into())
    }
}

impl SyntaxError {
    /// Whether the guest misbehaved on this input, which the trap memo remembers. Deadlines and
    /// cancellation depend on the caller, not the source.
    pub(crate) fn memorable(&self) -> Option<TrapKind> {
        match self {
            Self::Trapped { kind } => Some(*kind),
            _ => None,
        }
    }

    /// Whether the instance that returned this error must be discarded.
    pub(crate) fn poisons(&self) -> bool {
        matches!(
            self,
            Self::Deadline
                | Self::Cancelled
                | Self::Trapped { .. }
                | Self::InvalidOutput(_)
                | Self::Refused(Status::TooManyHandles)
        )
    }

    /// Whether the guest itself failed, rather than the caller's deadline or cancellation, so the
    /// same call may succeed on a fresh instance without the state that failed.
    pub(crate) fn faulted_guest(&self) -> bool {
        self.poisons() && !matches!(self, Self::Deadline | Self::Cancelled)
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::Cancelled => "cancelled",
            Self::Trapped { kind } | Self::Remembered { kind } => kind.name(),
            Self::InvalidOutput(_) => "invalid output",
            Self::Refused(_) => "refused",
            Self::Unavailable(_) | Self::Query(_) | Self::Reparsed => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrapKind {
    OutOfMemory,
    StackOverflow,
    OutOfBounds,
    /// A guest panic, which aborts through `unreachable`.
    Unreachable,
    Other,
}

impl TrapKind {
    pub(crate) fn of(trap: Option<Trap>) -> Self {
        match trap {
            Some(Trap::StackOverflow) => Self::StackOverflow,
            Some(Trap::MemoryOutOfBounds | Trap::TableOutOfBounds | Trap::HeapMisaligned) => {
                Self::OutOfBounds
            }
            Some(Trap::UnreachableCodeReached) => Self::Unreachable,
            _ => Self::Other,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::OutOfMemory => "out of memory",
            Self::StackOverflow => "stack overflow",
            Self::OutOfBounds => "out-of-bounds access",
            Self::Unreachable => "unreachable",
            Self::Other => "other trap",
        }
    }
}

impl fmt::Display for TrapKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Guest output the host refused before building anything from it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidOutput {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("the syntax guest pointed outside its memory")]
    OutOfBounds,
    #[error("the syntax guest returned unknown status {0}")]
    Status(u32),
    #[error("the syntax guest speaks ABI version {found}, the runtime {expected}")]
    Version { found: u32, expected: u32 },
    #[error("the syntax guest returned tree handle {0} for a call that keeps no tree")]
    TreeHandle(u32),
}
