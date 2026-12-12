//! The writer a capture's recorder fills its file through, counting each byte against the
//! browser's capture quota.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{CaptureError, Captures, ENDED, remove_file};

/// The file of a capture while it records, under a name nothing else reads. Its capture fails,
/// and the file goes, once it is dropped without being published.
pub struct Spool {
    captures: Arc<Captures>,
    id: String,
    /// Closed before the file is renamed or deleted, which Windows needs.
    file: Option<File>,
    ended: CancellationToken,
    stopped: CancellationToken,
}

impl Spool {
    pub(super) fn new(
        captures: Arc<Captures>,
        id: String,
        file: File,
        ended: CancellationToken,
        stopped: CancellationToken,
    ) -> Self {
        Self {
            captures,
            id,
            file: Some(file),
            ended,
            stopped,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Where the file is written, which its recorder may read back before publishing it.
    pub fn path(&self) -> PathBuf {
        self.captures.part(&self.id)
    }

    /// Fired once anything but the recorder ends the capture, such as a cancel or a takeover,
    /// which tells the recorder to stop.
    pub fn ended(&self) -> &CancellationToken {
        &self.ended
    }

    /// Fired once the agent stops the capture, which tells the recorder to write the file.
    pub fn stopped(&self) -> &CancellationToken {
        &self.stopped
    }

    /// The recording stopped, and the file is still being written.
    pub fn finishing(&self) -> Result<(), CaptureError> {
        self.captures.finish(&self.id)
    }

    /// Appends `bytes` to the file. Past the quota, or once the capture ended, the file is
    /// deleted and nothing more is written.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), CaptureError> {
        let written = self
            .captures
            .reserve(&self.id, bytes.len() as u64)
            .and_then(|()| match &mut self.file {
                Some(file) => Ok(file.write_all(bytes)?),
                None => Err(CaptureError::Ended(self.id.clone())),
            });
        if let Err(error) = &written {
            self.captures.fail(&self.id, &error.to_string());
            self.discard();
        }
        written
    }

    /// Makes the capture ready with `summary`, under its final name.
    pub fn publish(mut self, summary: Option<Value>) -> Result<(), CaptureError> {
        self.file = None;
        let published = self.captures.publish(&self.id, summary);
        if let Err(error) = &published {
            self.captures.fail(&self.id, &error.to_string());
        }
        published
    }

    /// Fails the capture for `reason`, such as a call the recorder made that Chromium refused.
    pub fn fail(self, reason: &str) {
        self.captures.fail(&self.id, reason);
    }

    fn discard(&mut self) {
        self.file = None;
        if let Err(error) = remove_file(&self.captures.part(&self.id)) {
            tracing::warn!(%error, capture = self.id, "could not delete a capture's unfinished file");
        }
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        self.captures.fail(&self.id, ENDED);
        self.discard();
    }
}
