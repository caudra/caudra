use std::{fs::Metadata, path::Path, time::UNIX_EPOCH};
#[cfg(windows)]
use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};

#[cfg(test)]
use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use file_format::FileFormat;
use sha2::{Digest, Sha256};
use tokio::{fs, io::AsyncReadExt};
use tokio_util::sync::CancellationToken;
#[cfg(windows)]
use winapi_util::file::information;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};

use crate::FilesystemError;

#[cfg(test)]
type SnapshotReadHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static SNAPSHOT_READ_HOOK: OnceLock<Mutex<Option<(PathBuf, SnapshotReadHook)>>> = OnceLock::new();

#[derive(Clone)]
pub(crate) struct FileSnapshot {
    pub(crate) content: String,
    pub(crate) version: FileVersion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    first: u64,
    second: u64,
    size: u64,
    modified_nanos: u128,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileVersion {
    identity: FileIdentity,
    digest: [u8; 32],
}

impl FileVersion {
    pub(crate) fn revision(&self) -> String {
        let mut revision = String::from("sha256:");
        for byte in self.digest {
            use std::fmt::Write as _;
            let _ = write!(revision, "{byte:02x}");
        }
        revision
    }
}

pub(crate) fn check_cancelled(token: &CancellationToken) -> Result<(), FilesystemError> {
    if token.is_cancelled() {
        Err(FilesystemError::Aborted)
    } else {
        Ok(())
    }
}

pub(crate) async fn read_bounded(
    path: &Path,
    maximum: usize,
    token: &CancellationToken,
) -> Result<Vec<u8>, FilesystemError> {
    check_cancelled(token)?;
    let file = fs::File::open(path)
        .await
        .map_err(|error| FilesystemError::io_path("Cannot read", path, error))?;
    let length = file
        .metadata()
        .await
        .map_err(|error| FilesystemError::io_path("Cannot inspect", path, error))?
        .len();
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    if length > maximum {
        return Err(exceeds_maximum(path, maximum));
    }
    let mut bytes = Vec::with_capacity(length.saturating_add(1));
    file.take(u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| FilesystemError::io_path("Cannot read", path, error))?;
    check_cancelled(token)?;
    if bytes.len() > maximum {
        return Err(exceeds_maximum(path, maximum));
    }
    Ok(bytes)
}

pub(crate) fn exceeds_maximum(path: &Path, maximum: usize) -> FilesystemError {
    FilesystemError::invalid(format!(
        "File exceeds maximum size of {maximum} bytes: {}",
        path.to_string_lossy()
    ))
}

pub(crate) fn reject_binary(path: &Path, bytes: &[u8]) -> Result<(), FilesystemError> {
    if is_binary_content(bytes) {
        return Err(FilesystemError::invalid(format!(
            "Cannot operate on binary file: {}",
            path.to_string_lossy()
        )));
    }
    Ok(())
}

pub(crate) fn is_binary_content(bytes: &[u8]) -> bool {
    let format = FileFormat::from_bytes(bytes);
    let recognized_binary = !matches!(format, FileFormat::Empty | FileFormat::ArbitraryBinaryData)
        && !is_textual_format(format, bytes);

    recognized_binary || has_binary_sample(&bytes[..bytes.len().min(4_096)])
}

fn is_textual_format(format: FileFormat, bytes: &[u8]) -> bool {
    // `file-format` groups by purpose, so text-backed images, documents, and
    // models need an explicit editability policy rather than a `Kind` check.
    let media_type = format.media_type();
    if media_type.starts_with("text/")
        || media_type == "application/xml"
        || media_type.ends_with("+xml")
        || media_type.ends_with("+json")
    {
        return true;
    }

    match format {
        FileFormat::BmfontAscii
        | FileFormat::DrawingExchangeFormatAscii
        | FileFormat::Glyphs
        | FileFormat::InitialGraphicsExchangeSpecification
        | FileFormat::InterQuakeExport
        | FileFormat::Latex
        | FileFormat::MayaAscii
        | FileFormat::Model3dAscii
        | FileFormat::PemCertificate
        | FileFormat::PemCertificateSigningRequest
        | FileFormat::PemPrivateKey
        | FileFormat::PemPublicKey
        | FileFormat::PgpMessage
        | FileFormat::PgpPrivateKeyBlock
        | FileFormat::PgpPublicKeyBlock
        | FileFormat::PgpSignature
        | FileFormat::PgpSignedMessage
        | FileFormat::PolygonAscii
        | FileFormat::RichTextFormat
        | FileFormat::StandardForTheExchangeOfProductModelData
        | FileFormat::StereolithographyAscii
        | FileFormat::UniversalSceneDescriptionAscii
        | FileFormat::VirtualRealityModelingLanguage
        | FileFormat::WebassemblyText
        | FileFormat::XPixmap => true,
        FileFormat::EncapsulatedPostscript | FileFormat::Postscript => bytes.starts_with(b"%!"),
        _ => false,
    }
}

fn has_binary_sample(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut controls = 0usize;
    for byte in bytes {
        if *byte == 0 {
            return true;
        }
        if *byte < 9 || (*byte > 13 && *byte < 32) {
            controls += 1;
        }
    }
    controls as f64 / bytes.len() as f64 > 0.3
}

/// Node decodes malformed UTF-8 with replacement characters. Matching that is
/// important for previews: Rust's strict `String::from_utf8` would reject files
/// that the TypeScript implementation reads and subsequently rewrites.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn split_text_lines(text: &str) -> Vec<String> {
    text_lines(text).map(str::to_owned).collect()
}

/// The lines of `text`, each without its line ending, one at a time.
pub(crate) fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

pub(crate) fn text_line_count(bytes: &[u8]) -> usize {
    text_lines(&decode_text(bytes)).count()
}

/// JavaScript's `String.length` and `slice` count UTF-16 code units, not Rust
/// scalar values. Encoding first preserves the boundary; if it cuts a surrogate
/// pair, U+FFFD is the closest value representable by Rust's UTF-8 `String`.
pub(crate) fn truncate_line(line: &str, maximum: usize) -> String {
    let utf16 = line.encode_utf16().collect::<Vec<_>>();
    if utf16.len() <= maximum {
        return line.to_owned();
    }
    format!(
        "{}... (line truncated)",
        String::from_utf16_lossy(&utf16[..maximum])
    )
}

pub(crate) fn enforce_bytes(
    label: &str,
    value: &str,
    maximum: usize,
) -> Result<(), FilesystemError> {
    if value.len() > maximum {
        return Err(FilesystemError::invalid(format!(
            "{label} exceeds maximum size of {maximum} bytes"
        )));
    }
    Ok(())
}

pub(crate) async fn read_text_snapshot_required(
    path: &Path,
    maximum: usize,
    token: &CancellationToken,
) -> Result<FileSnapshot, FilesystemError> {
    let (bytes, version) = read_file_snapshot_required(path, maximum, token).await?;
    reject_binary(path, &bytes)?;
    Ok(FileSnapshot {
        content: decode_text(&bytes),
        version,
    })
}

pub(crate) async fn read_file_version_required(
    path: &Path,
    maximum: usize,
    token: &CancellationToken,
) -> Result<FileVersion, FilesystemError> {
    read_file_snapshot_required(path, maximum, token)
        .await
        .map(|(_, version)| version)
}

async fn read_file_snapshot_required(
    path: &Path,
    maximum: usize,
    token: &CancellationToken,
) -> Result<(Vec<u8>, FileVersion), FilesystemError> {
    check_cancelled(token)?;
    let (metadata, identity) = read_file_identity(path).await?;
    let before = file_identity(&metadata, identity);
    let bytes = read_bounded(path, maximum, token).await?;
    #[cfg(test)]
    run_snapshot_read_hook(path);
    let (metadata, identity) = read_file_identity(path).await?;
    let after = file_identity(&metadata, identity);
    if before != after {
        return Err(FilesystemError::message(format!(
            "File changed while it was being read: {}",
            path.to_string_lossy()
        )));
    }
    let version = FileVersion {
        identity: after,
        digest: Sha256::digest(&bytes).into(),
    };
    Ok((bytes, version))
}

#[cfg(test)]
pub(crate) fn install_snapshot_read_hook(path: PathBuf, hook: impl FnOnce() + Send + 'static) {
    *SNAPSHOT_READ_HOOK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((path, Box::new(hook)));
}

#[cfg(test)]
fn run_snapshot_read_hook(path: &Path) {
    let hook = {
        let mut hook = SNAPSHOT_READ_HOOK
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if hook.as_ref().is_some_and(|(target, _)| target == path) {
            hook.take().map(|(_, hook)| hook)
        } else {
            None
        }
    };
    if let Some(hook) = hook {
        hook();
    }
}

pub(crate) async fn validate_snapshot(
    path: &Path,
    expected: &FileVersion,
    maximum: usize,
    token: &CancellationToken,
) -> Result<(), FilesystemError> {
    match read_file_version_required(path, maximum, token).await {
        Err(FilesystemError::Aborted) => Err(FilesystemError::Aborted),
        Ok(current) if current == *expected => Ok(()),
        _ => Err(FilesystemError::Stale(format!(
            "File changed before publication: {}",
            path.to_string_lossy()
        ))),
    }
}

pub(crate) async fn exists(path: &Path) -> bool {
    fs::metadata(path).await.is_ok()
}

pub(crate) fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}

fn file_identity(metadata: &Metadata, (first, second): (u64, u64)) -> FileIdentity {
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |value| value.as_nanos());
    FileIdentity {
        first,
        second,
        size: metadata.len(),
        modified_nanos,
    }
}

#[cfg(not(windows))]
async fn read_file_identity(path: &Path) -> Result<(Metadata, (u64, u64)), FilesystemError> {
    let metadata = fs::metadata(path)
        .await
        .map_err(|error| FilesystemError::io_path("Cannot inspect", path, error))?;
    let identity = platform_file_identity(&metadata);
    Ok((metadata, identity))
}

#[cfg(windows)]
pub(crate) async fn read_file_identity(
    path: &Path,
) -> Result<(Metadata, (u64, u64)), FilesystemError> {
    let owned_path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(owned_path)?;
        let metadata = file.metadata()?;
        let info = information(&file)?;
        Ok((metadata, (info.volume_serial_number(), info.file_index())))
    })
    .await
    .map_err(|_| FilesystemError::message("Cannot inspect file identity: worker failed"))?
    .map_err(|error| FilesystemError::io_path("Cannot inspect", path, error))
}

#[cfg(unix)]
fn platform_file_identity(metadata: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;

    (metadata.dev(), metadata.ino())
}

#[cfg(not(any(unix, windows)))]
fn platform_file_identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.len(), 0)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, FileTimes};

    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    use super::{
        is_binary_content, read_bounded, read_file_version_required, text_lines, validate_snapshot,
    };
    use crate::FilesystemError;

    #[tokio::test]
    async fn snapshot_identity_rejects_identical_replacements_but_accepts_hard_links() {
        const CONTENT: &str = "unchanged content";
        let root = tempdir().unwrap();
        let path = root.path().join("file.txt");
        let alias = root.path().join("alias.txt");
        let token = CancellationToken::new();
        fs::write(&path, CONTENT).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let version = read_file_version_required(&path, CONTENT.len(), &token)
            .await
            .unwrap();
        fs::hard_link(&path, &alias).unwrap();
        validate_snapshot(&alias, &version, CONTENT.len(), &token)
            .await
            .unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, CONTENT).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        let replacement = read_file_version_required(&path, CONTENT.len(), &token)
            .await
            .unwrap();
        assert_eq!(version.revision(), replacement.revision());
        assert_eq!(
            version.identity.modified_nanos,
            replacement.identity.modified_nanos
        );
        assert!(matches!(
            validate_snapshot(&path, &version, CONTENT.len(), &token).await,
            Err(FilesystemError::Stale(_))
        ));
    }

    /// A read reserves what the file holds, not its bound: a bound no allocation could meet still
    /// reads a small file.
    #[tokio::test]
    async fn a_read_reserves_the_files_length_not_its_bound() {
        const CONTENT: &str = "small";
        let root = tempdir().unwrap();
        let path = root.path().join("small.txt");
        fs::write(&path, CONTENT).unwrap();
        let bytes = read_bounded(&path, usize::MAX / 2, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(bytes, CONTENT.as_bytes());
    }

    #[test]
    fn text_lines_drop_line_endings() {
        assert_eq!(
            text_lines("one\r\ntwo\n\nthree").collect::<Vec<_>>(),
            ["one", "two", "", "three"]
        );
    }

    #[test]
    fn detects_known_binary_signatures_and_unknown_binary_samples() {
        for bytes in [
            b"%PDF-1.7\n1 0 obj\n".as_slice(),
            b"PK\x03\x04archive".as_slice(),
            b"\x89PNG\r\n\x1a\n".as_slice(),
            b"\x7fELF\x02\x01\x01\0".as_slice(),
            b"unknown\0binary".as_slice(),
            b"\xC5\xD0\xD3\xC6binary eps".as_slice(),
        ] {
            assert!(
                is_binary_content(bytes),
                "expected binary content: {bytes:?}"
            );
        }
    }

    #[test]
    fn keeps_reviewed_textual_formats_editable() {
        for bytes in [
            b"plain text\n".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".as_slice(),
            b"<?xml version=\"1.0\"?><root/>".as_slice(),
            b"-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----\n".as_slice(),
            b"{\\rtf1 plain rtf}".as_slice(),
            b"%!PS-Adobe-3.0\nshowpage\n".as_slice(),
            b"ply\nformat ascii 1.0\nend_header\n".as_slice(),
            b"hello \xFF world\n".as_slice(),
            b"".as_slice(),
        ] {
            assert!(
                !is_binary_content(bytes),
                "expected text content: {bytes:?}"
            );
        }
    }

    #[test]
    fn detects_signatures_beyond_the_legacy_sample_window() {
        let mut iso = vec![b' '; 32_774];
        iso[32_769..32_774].copy_from_slice(b"CD001");

        assert!(is_binary_content(&iso));
    }
}
