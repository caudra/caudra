//! What a file is: its [`Version`], read from the metadata every write and
//! every replacement changes, and its SHA-256, read in chunks that a caller
//! can stop between.

use std::fmt::Write;
use std::fs::Metadata;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::time::Instant;
#[cfg(not(unix))]
use std::time::UNIX_EPOCH;

use serde::Serialize;
use sha2::{Digest, Sha256};

/// How many bytes of the SHA-256 of a file's metadata a [`Version`] keeps.
const VERSION_BYTES: usize = 16;
const CHUNK_BYTES: usize = 1 << 20;

/// A file's revision as an opaque token: the start of the SHA-256 of its
/// device, inode, length, and modification and change times, the fields a save
/// compares before it replaces a file. Off Unix, its length and modification
/// time. It is never read from the content, so a rewrite that keeps the length
/// within one timestamp tick keeps the version too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Version(String);

/// A file's length and the SHA-256 of its content, in lowercase hex.
#[derive(Debug, PartialEq, Eq)]
pub struct Hashed {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum HashError {
    #[error("The file holds more than {0} bytes")]
    TooLarge(u64),
    #[error("Hashing the file took too long")]
    TimedOut,
    #[error("Hashing the file was stopped")]
    Stopped,
    #[error("{0}")]
    Io(#[from] io::Error),
}

impl Version {
    pub fn of(metadata: &Metadata) -> Self {
        let mut hasher = Sha256::new();
        for field in revision(metadata) {
            hasher.update(field.to_le_bytes());
        }
        Self(hex(&hasher.finalize()[..VERSION_BYTES]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(unix)]
fn revision(metadata: &Metadata) -> [i128; 7] {
    [
        metadata.dev().into(),
        metadata.ino().into(),
        metadata.len().into(),
        metadata.mtime().into(),
        metadata.mtime_nsec().into(),
        metadata.ctime().into(),
        metadata.ctime_nsec().into(),
    ]
}

#[cfg(not(unix))]
fn revision(metadata: &Metadata) -> [u128; 2] {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    [metadata.len().into(), modified]
}

/// The SHA-256 of what `reader` holds, read a chunk at a time. Between chunks
/// it gives up once it has read more than `max_bytes`, once `deadline` has
/// passed, or once `stopped` answers true.
pub fn sha256(
    mut reader: impl Read,
    max_bytes: u64,
    deadline: Instant,
    stopped: impl Fn() -> bool,
) -> Result<Hashed, HashError> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0; CHUNK_BYTES];
    let mut bytes: u64 = 0;
    loop {
        if stopped() {
            return Err(HashError::Stopped);
        }
        if Instant::now() >= deadline {
            return Err(HashError::TimedOut);
        }
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        bytes += read as u64;
        if bytes > max_bytes {
            return Err(HashError::TooLarge(max_bytes));
        }
        hasher.update(&chunk[..read]);
    }
    Ok(Hashed {
        bytes,
        sha256: hex(&hasher.finalize()),
    })
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, File};
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime};

    use caudra_diff::wire::content_hash;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{CHUNK_BYTES, HashError, Hashed, Version, sha256};

    const FILE: &str = "clip.wav";
    const ORIGINAL: &str = "original";
    const LONGER: &str = "original and more";
    const DEADLINE: Duration = Duration::from_secs(60);
    /// A prime, so no two chunks of the test content are alike.
    const PATTERN: usize = 251;

    fn content(bytes: usize) -> Vec<u8> {
        (0..bytes).map(|index| (index % PATTERN) as u8).collect()
    }

    fn hash(content: &[u8], max_bytes: u64) -> Result<Hashed, HashError> {
        sha256(content, max_bytes, Instant::now() + DEADLINE, || false)
    }

    fn version(path: &Path) -> Version {
        Version::of(&fs::metadata(path).unwrap())
    }

    fn rewritten(path: &Path) {
        fs::write(path, LONGER).unwrap();
    }

    fn touched(path: &Path) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
    }

    #[cfg(unix)]
    fn replaced(path: &Path) {
        let next = path.with_extension("next");
        fs::write(&next, ORIGINAL).unwrap();
        fs::rename(&next, path).unwrap();
    }

    #[test_case(0 ; "empty")]
    #[test_case(1 ; "one_byte")]
    #[test_case(CHUNK_BYTES ; "one_chunk")]
    #[test_case(2 * CHUNK_BYTES + 1 ; "past_two_chunks")]
    fn hashes_as_the_whole_file_hash_does(bytes: usize) {
        let content = content(bytes);
        assert_eq!(
            hash(&content, u64::MAX).unwrap(),
            Hashed {
                bytes: bytes as u64,
                sha256: content_hash(&content),
            }
        );
    }

    #[test]
    fn a_file_past_the_cap_is_refused() {
        let content = content(CHUNK_BYTES + 1);
        let cap = content.len() as u64;
        assert!(hash(&content, cap).is_ok());
        assert!(matches!(
            hash(&content, cap - 1),
            Err(HashError::TooLarge(max)) if max == cap - 1
        ));
    }

    #[test]
    fn a_stop_between_chunks_ends_the_hash() {
        let checks = Cell::new(0);
        let result = sha256(
            &content(2 * CHUNK_BYTES)[..],
            u64::MAX,
            Instant::now() + DEADLINE,
            || {
                checks.set(checks.get() + 1);
                checks.get() > 1
            },
        );
        assert!(matches!(result, Err(HashError::Stopped)));
        assert_eq!(checks.get(), 2);
    }

    #[test]
    fn a_passed_deadline_ends_the_hash() {
        let result = sha256(&content(1)[..], u64::MAX, Instant::now(), || false);
        assert!(matches!(result, Err(HashError::TimedOut)));
    }

    #[test_case(rewritten ; "a_rewrite_to_another_length")]
    #[test_case(touched ; "a_new_modification_time")]
    #[cfg_attr(unix, test_case(replaced ; "a_rename_over_it_with_the_same_content"))]
    fn every_change_gives_a_new_version(change: fn(&Path)) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        fs::write(&path, ORIGINAL).unwrap();
        let before = version(&path);
        assert_eq!(version(&path), before);
        change(&path);
        assert_ne!(version(&path), before);
    }
}
