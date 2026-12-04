#[cfg(unix)]
use std::fs::Permissions;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use caudra_workspace::{
    TransferContent, TransferDigest, TransferLimits, TransferMode, WorkspaceError,
};
use futures_lite::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use sha2::{Digest, Sha256};
use smol::Unblock;
use workcell::host_contract as contract;

pub(crate) const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RESERVED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_STAGES: u32 = 32;
const MAX_IO: u32 = 4;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;
// Copy/hash, async file bridge, HTTP upload/download bridge, and transport buffering.
const IO_BUFFER_RESERVATION: u64 = 4 * STREAM_BUFFER_BYTES as u64;
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Usage {
    stages: u32,
    bytes: u64,
    io: u32,
}

#[derive(Clone)]
pub(crate) struct PrivateStaging {
    usage: Arc<Mutex<Usage>>,
    limits: TransferLimits,
}

impl Default for PrivateStaging {
    fn default() -> Self {
        Self::new(Self::limits())
    }
}

pub(crate) struct Reservation {
    usage: Arc<Mutex<Usage>>,
    bytes: u64,
    io: bool,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut usage) = self.usage.lock() {
            usage.bytes -= self.bytes;
            if self.io {
                usage.io -= 1;
            } else {
                usage.stages -= 1;
            }
        }
    }
}

pub(crate) struct StagedFile {
    pub file: File,
    pub _lease: Reservation,
}

impl Read for StagedFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Write for StagedFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.file.write(buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl PrivateStaging {
    pub fn new(limits: TransferLimits) -> Self {
        Self {
            usage: Arc::new(Mutex::new(Usage::default())),
            limits,
        }
    }

    pub fn limits() -> TransferLimits {
        TransferLimits {
            max_file_bytes: MAX_FILE_BYTES - IO_BUFFER_RESERVATION - STREAM_BUFFER_BYTES as u64,
            max_stages: MAX_STAGES,
            max_reserved_bytes: MAX_RESERVED_BYTES,
            max_concurrent_io: MAX_IO,
            stream_buffer_bytes: STREAM_BUFFER_BYTES as u32,
            atomic_replace_against_external_writers: false,
        }
    }

    fn reserve(&self, bytes: u64, io: bool) -> Result<Reservation, WorkspaceError> {
        let mut usage = self.usage.lock().map_err(|_| WorkspaceError::Unavailable)?;
        if usage.bytes.saturating_add(bytes) > self.limits.max_reserved_bytes
            || (io && usage.io >= self.limits.max_concurrent_io)
            || (!io && usage.stages >= self.limits.max_stages)
        {
            return Err(WorkspaceError::TransferQuota);
        }
        usage.bytes += bytes;
        if io {
            usage.io += 1;
        } else {
            usage.stages += 1;
        }
        Ok(Reservation {
            usage: self.usage.clone(),
            bytes,
            io,
        })
    }

    pub fn io(&self) -> Result<Reservation, WorkspaceError> {
        self.reserve(IO_BUFFER_RESERVATION, true)
    }

    pub async fn receive(
        &self,
        reader: &mut (impl AsyncRead + Unpin + Send + ?Sized),
        size: u64,
        expected_digest: Option<&TransferDigest>,
    ) -> Result<(StagedFile, TransferDigest), WorkspaceError> {
        if size > self.limits.max_file_bytes {
            return Err(WorkspaceError::TransferQuota);
        }
        let lease = self.reserve(
            size.checked_add(STREAM_BUFFER_BYTES as u64)
                .ok_or(WorkspaceError::TransferQuota)?,
            false,
        )?;
        let file = smol::unblock(|| {
            let file = tempfile::tempfile()?;
            #[cfg(unix)]
            file.set_permissions(Permissions::from_mode(PRIVATE_FILE_MODE))?;
            Ok::<_, io::Error>(file)
        })
        .await
        .map_err(|_| WorkspaceError::Unavailable)?;
        let mut writer = Unblock::with_capacity(
            STREAM_BUFFER_BYTES,
            StagedFile {
                file,
                _lease: lease,
            },
        );
        let mut buffer = vec![0; STREAM_BUFFER_BYTES].into_boxed_slice();
        let mut digest = Sha256::new();
        let mut received = 0u64;
        loop {
            let count = reader
                .read(&mut buffer)
                .await
                .map_err(|_| WorkspaceError::Unavailable)?;
            if count == 0 {
                break;
            }
            let Some(total) = received
                .checked_add(count as u64)
                .filter(|value| *value <= size)
            else {
                drop(writer.into_inner().await);
                return Err(WorkspaceError::TransferIntegrity);
            };
            received = total;
            digest.update(&buffer[..count]);
            writer
                .write_all(&buffer[..count])
                .await
                .map_err(|_| WorkspaceError::Unavailable)?;
        }
        let digest = encode_digest(digest.finalize())?;
        if received != size || expected_digest.is_some_and(|expected| expected != &digest) {
            drop(writer.into_inner().await);
            return Err(WorkspaceError::TransferIntegrity);
        }
        writer
            .flush()
            .await
            .map_err(|_| WorkspaceError::Unavailable)?;
        let mut staged = writer.into_inner().await;
        let staged = smol::unblock(move || {
            staged.file.sync_all()?;
            staged.file.seek(SeekFrom::Start(0))?;
            Ok::<_, io::Error>(staged)
        })
        .await
        .map_err(|_| WorkspaceError::Unavailable)?;
        Ok((staged, digest))
    }
}

pub(crate) fn encode_digest(
    bytes: impl IntoIterator<Item = u8>,
) -> Result<TransferDigest, WorkspaceError> {
    let mut value = String::from("sha256:");
    for byte in bytes {
        write!(value, "{byte:02x}").map_err(|_| WorkspaceError::Unavailable)?;
    }
    TransferDigest::new(value)
}

pub(crate) fn content(file: &contract::TransferFile) -> Result<TransferContent, WorkspaceError> {
    Ok(TransferContent {
        digest: TransferDigest::new(file.digest.as_str())?,
        size_bytes: file.size_bytes,
        mode: match file.mode {
            contract::TransferMode::Regular => TransferMode::Regular,
            contract::TransferMode::Executable => TransferMode::Executable,
        },
    })
}

pub(crate) fn mode(mode: &TransferMode) -> contract::TransferMode {
    match mode {
        TransferMode::Regular => contract::TransferMode::Regular,
        TransferMode::Executable => contract::TransferMode::Executable,
    }
}

#[cfg(test)]
mod tests {
    use super::{IO_BUFFER_RESERVATION, PrivateStaging, STREAM_BUFFER_BYTES, encode_digest};
    use caudra_workspace::{TransferContent, TransferMode, WorkspaceError};
    use futures_lite::io::Cursor;
    use sha2::{Digest, Sha256};
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use test_case::test_case;

    const BYTES: &[u8] = b"\xff\x00private binary content";
    const CANARY: &[u8] = b"local canary must not change";

    fn expected() -> TransferContent {
        TransferContent {
            digest: encode_digest(Sha256::digest(BYTES)).unwrap(),
            size_bytes: BYTES.len() as u64,
            mode: TransferMode::Regular,
        }
    }

    #[test_case(false; "digest_mismatch")]
    #[test_case(true; "size_mismatch")]
    fn private_staging_is_bounded_and_cleans_failed_integrity(size_mismatch: bool) {
        smol::block_on(async {
            let staging = PrivateStaging::default();
            let _io = staging.io().unwrap();
            let mut expected = expected();
            if size_mismatch {
                expected.size_bytes -= 1;
            } else {
                expected.digest = encode_digest(Sha256::digest(CANARY)).unwrap();
            }
            let result = staging
                .receive(
                    &mut Cursor::new(BYTES),
                    expected.size_bytes,
                    Some(&expected.digest),
                )
                .await;
            assert!(matches!(result, Err(WorkspaceError::TransferIntegrity)));
            let usage = staging.usage.lock().unwrap();
            assert_eq!(usage.stages, 0);
            assert_eq!(usage.bytes, IO_BUFFER_RESERVATION);
        });
    }

    #[test_case(1; "one_io")]
    #[test_case(2; "two_io")]
    fn private_stages_and_io_buffers_share_quota_and_release_on_drop(io_limit: u32) {
        smol::block_on(async {
            let mut limits = PrivateStaging::limits();
            limits.max_concurrent_io = io_limit;
            limits.max_reserved_bytes = IO_BUFFER_RESERVATION * u64::from(io_limit)
                + STREAM_BUFFER_BYTES as u64
                + BYTES.len() as u64;
            let staging = PrivateStaging::new(limits);
            let permits = (0..io_limit)
                .map(|_| staging.io().unwrap())
                .collect::<Vec<_>>();
            assert!(matches!(staging.io(), Err(WorkspaceError::TransferQuota)));
            let (file, _) = staging
                .receive(
                    &mut Cursor::new(BYTES),
                    BYTES.len() as u64,
                    Some(&expected().digest),
                )
                .await
                .unwrap();
            #[cfg(unix)]
            {
                let metadata = file.file.metadata().unwrap();
                assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
                assert_eq!(metadata.nlink(), 0);
            }
            assert!(matches!(
                staging
                    .receive(&mut Cursor::new(BYTES), BYTES.len() as u64, None)
                    .await,
                Err(WorkspaceError::TransferQuota)
            ));
            drop(file);
            drop(permits);
            assert_eq!(staging.usage.lock().unwrap().bytes, 0);
        });
    }
}
