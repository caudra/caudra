use std::fmt::Write;

use sha2::{Digest, Sha256};

use crate::StorageError;
use crate::private_file::PrivateFileError;

pub(crate) const MEMORIES_DIR: &str = "memories";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentRevision(String);

impl DocumentRevision {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a note's directory entry tells without reading the note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryFileStat {
    pub name: String,
    pub size: u64,
    pub modified_ms: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum LocalDocumentError {
    #[error("local document is too large")]
    TooLarge,
    #[error("local document changed since revision {expected}")]
    StaleRevision { expected: String },
    #[error("local document storage failed: {0}")]
    Storage(#[from] StorageError),
    #[error("local document I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    PrivateFile(#[from] PrivateFileError),
}

pub(crate) fn revision(content: &str) -> DocumentRevision {
    let digest = Sha256::digest(content.as_bytes());
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut output, "{byte:02x}").expect("writing to String cannot fail");
    }
    DocumentRevision(output)
}
