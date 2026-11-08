//! Reads `serve.json`, where a running `caudra serve` says how this user's
//! programs reach it. The record holds the server's secret, so a record
//! another user owns or may read is refused.

use std::fs::{Metadata, OpenOptions};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use rustix::process::geteuid;
use serde::de::DeserializeOwned;

use crate::StateDir;

pub const SERVE_RECORD_FILE: &str = "serve.json";
pub const MAX_SERVE_RECORD_BYTES: u64 = 4096;
#[cfg(unix)]
const OTHERS_ACCESS: u32 = 0o077;
#[cfg(unix)]
const MODE_BITS: u32 = 0o777;

#[derive(Debug, thiserror::Error)]
pub enum ServeRecordError {
    #[error("serve record {}: {source}", .path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("serve record {} is owned by uid {uid}, not this user", .path.display())]
    NotYours { path: PathBuf, uid: u32 },
    #[error("serve record {} has mode {mode:o}; it must not be readable by other users", .path.display())]
    NotPrivate { path: PathBuf, mode: u32 },
    #[error("serve record {} is not a regular file", .path.display())]
    NotFile { path: PathBuf },
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub fn serve_record_path(state_dir: &StateDir) -> PathBuf {
    state_dir.persistent_path().join(SERVE_RECORD_FILE)
}

/// The record at `path`, or `None` when no server published one. Checks the
/// file it opened rather than the path, so nothing can be swapped in between.
/// `O_NONBLOCK` keeps the open of a FIFO from waiting for a writer.
pub fn read_serve_record<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, ServeRecordError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ServeRecordError::NotFile {
            path: path.to_owned(),
        });
    }
    ensure_private(&metadata, path)?;
    let mut bytes = Vec::new();
    file.take(MAX_SERVE_RECORD_BYTES).read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| ServeRecordError::Json {
            path: path.to_owned(),
            source,
        })
}

#[cfg(unix)]
fn ensure_private(metadata: &Metadata, path: &Path) -> Result<(), ServeRecordError> {
    let uid = metadata.uid();
    if uid != geteuid().as_raw() {
        return Err(ServeRecordError::NotYours {
            path: path.to_owned(),
            uid,
        });
    }
    let mode = metadata.mode() & MODE_BITS;
    if mode & OTHERS_ACCESS != 0 {
        return Err(ServeRecordError::NotPrivate {
            path: path.to_owned(),
            mode,
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private(_: &Metadata, _: &Path) -> Result<(), ServeRecordError> {
    Ok(())
}
