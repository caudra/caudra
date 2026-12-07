use caudra_storage::private_file::PrivateFileError;
use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;

const LINK_DISABLED_REASON: &str = "linking turned off in the TUI";
const REVOKED_REASON: &str = "this hub revoked the machine";
const REMOVED_REASON: &str = "this hub removed the machine";
const POLICY_DENIED_REASON: &str = "the link policy refused this connection";

pub type Result<T> = std::result::Result<T, LinkError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseCode {
    Normal,
    LinkLost,
    LinkDisabled,
    Revoked,
    /// The hub took the node off until a new invitation pairs it again.
    Removed,
    PolicyDenied,
    VersionMismatch,
    Oversized,
    ProtocolError,
    SlowConsumer,
    Superseded,
}

impl CloseCode {
    pub fn websocket_code(&self) -> u16 {
        match self {
            Self::Normal => 1000,
            Self::LinkDisabled => 1008,
            Self::LinkLost | Self::SlowConsumer | Self::Superseded => 4001,
            Self::Revoked | Self::PolicyDenied => 4003,
            Self::VersionMismatch => 4006,
            Self::Removed => 4007,
            Self::Oversized => 1009,
            Self::ProtocolError => 1002,
        }
    }

    pub fn websocket_reason(&self) -> &'static str {
        match self {
            Self::LinkDisabled => LINK_DISABLED_REASON,
            Self::Revoked => REVOKED_REASON,
            Self::Removed => REMOVED_REASON,
            Self::PolicyDenied => POLICY_DENIED_REASON,
            _ => "",
        }
    }
}

#[derive(Debug, Error)]
pub enum LinkError {
    #[error("link transport failed: {0}")]
    Io(#[from] io::Error),
    #[error("link closed ({0:?})")]
    Closed(CloseCode),
    #[error("invalid link protocol: {0}")]
    Protocol(&'static str),
    #[error("link message exceeds its size limit")]
    Oversized,
    #[error("link authentication failed")]
    Authentication,
    #[error("link handshake or channel open timed out")]
    Timeout,
    #[error("invalid link JSON at line {line}, column {column}")]
    Json { line: usize, column: usize },
    #[error("private link storage failed: {0}")]
    Storage(#[source] PrivateFileError),
    #[error("private link storage is not supported on {0}")]
    UnsupportedStoragePlatform(&'static str),
    #[error("{file} has version {version}, which this build cannot read. Update Caudra")]
    StoreVersion { file: &'static str, version: u32 },
    #[error("invalid {0}; restore this file from a trusted backup")]
    CorruptStore(&'static str),
    #[error("invalid pairing invitation")]
    Invitation,
    /// The hub closed the link before it answered the invitation, as it
    /// does, untold, for one it does not hold.
    #[error("the hub refused the invitation because it expired or another node used it")]
    InvitationRefused,
    /// The hub answered the dial over HTTP instead of switching to a link.
    #[error("the hub answered HTTP {status} instead of linking: {said}")]
    Refused { status: u16, said: String },
}

impl LinkError {
    pub fn close_code(&self) -> CloseCode {
        match self {
            Self::Closed(code) => code.clone(),
            Self::Io(_) | Self::Timeout | Self::Refused { .. } => CloseCode::LinkLost,
            Self::Oversized => CloseCode::Oversized,
            Self::Authentication
            | Self::Invitation
            | Self::InvitationRefused
            | Self::Storage(_)
            | Self::UnsupportedStoragePlatform(_) => CloseCode::PolicyDenied,
            _ => CloseCode::ProtocolError,
        }
    }

    /// Whether this machine's own link storage refused the key or the
    /// trusted hubs, for a reason that waiting does not clear, such as a
    /// directory other users may write. Another writer holding the file's
    /// lock is not one, and neither is anything the network or a hub did.
    pub fn is_storage_refusal(&self) -> bool {
        match self {
            Self::Storage(
                PrivateFileError::Busy
                | PrivateFileError::LockUnavailable(_)
                | PrivateFileError::Conflict
                | PrivateFileError::Io(_)
                | PrivateFileError::DurabilityUnknown,
            ) => false,
            Self::Storage(_)
            | Self::UnsupportedStoragePlatform(_)
            | Self::CorruptStore(_)
            | Self::StoreVersion { .. } => true,
            _ => false,
        }
    }
}

impl From<serde_json::Error> for LinkError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json {
            line: error.line(),
            column: error.column(),
        }
    }
}

impl From<snow::Error> for LinkError {
    fn from(_: snow::Error) -> Self {
        Self::Authentication
    }
}

impl From<PrivateFileError> for LinkError {
    fn from(error: PrivateFileError) -> Self {
        match error {
            PrivateFileError::UnsupportedPlatform => {
                Self::UnsupportedStoragePlatform(std::env::consts::OS)
            }
            error => Self::Storage(error),
        }
    }
}
