//! Typst packages: the directories a compilation reads them from, and [`download`], which fetches
//! one from Typst Universe into Caudra's cache. A compilation never downloads; it names what it
//! missed in [`crate::Compiled::missing_packages`].

use std::fmt::{self, Display, Formatter};
use std::fs;
use std::io::{self, Cursor, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_config::client::{self, ClientError};
use flate2::read::GzDecoder;
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tar::Archive;
use thiserror::Error;
use typst::diag::PackageError;
use typst::syntax::package::PackageSpec;
use typst_kit::packages::FsPackages;
use url::Url;

/// The namespace Typst Universe serves, the only one [`download`] fetches.
pub const UNIVERSE_NAMESPACE: &str = "preview";
const UNIVERSE_URL: &str = "https://packages.typst.org";
/// Where Caudra keeps downloaded packages, below its cache directory.
const CACHE_SUBDIRECTORY: &str = "typst/packages";
/// The largest package archive [`download`] fetches, compressed.
pub const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes a package archive may unpack to: the sizes of its files together, and the
/// decompressed archive with its headers.
pub const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
/// The most files and folders a package archive may hold.
pub const MAX_ARCHIVE_ENTRIES: usize = 20_000;
/// How long one download may take, from the request to the archive's last byte.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const UNPACKED_TOO_LARGE: &str = "the archive unpacks past its limit";
const TOO_MANY_ENTRIES: &str = "the archive holds more entries than its limit";
const UNSUPPORTED_ENTRY: &str = "the archive holds an entry that is neither a file nor a folder";
const ENTRY_OUTSIDE: &str = "the archive holds an entry outside its folder";
const OUTSIDE_CACHE: &str = "the package's folder leads outside Caudra's package cache";
const LINKED_FOLDER: &str = "a folder of Caudra's package cache is a link, and packages are stored only in real folders there";
/// What the name of the folder a package unpacks into before it moves into place starts with.
const STAGING_PREFIX: &str = ".tmp-";

/// A package as `@namespace/name:version`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PackageId(pub PackageSpec);

/// The directories a compilation reads packages from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDirs {
    /// Caudra's cache of downloaded packages, which [`download`] fills.
    pub cache: PathBuf,
    /// Typst's data directory of local packages, read before the cache as Typst reads it.
    pub data: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("only {UNIVERSE_NAMESPACE} packages can be downloaded, not {0}")]
    NotUniverse(PackageId),
    #[error("Typst Universe has no package {0}")]
    NotFound(PackageId),
    #[error("Typst Universe answered {status} for {package}")]
    Status { package: PackageId, status: u16 },
    #[error("downloading {package} failed: {why}")]
    Network { package: PackageId, why: String },
    #[error("the archive of {0} is over the {MAX_ARCHIVE_BYTES}-byte limit")]
    TooLarge(PackageId),
    #[error("the archive of {package} could not be stored: {why}")]
    Store { package: PackageId, why: String },
}

impl PackageDirs {
    /// The cache below Caudra's cache directory `caudra_cache`, and Typst's standard data
    /// directory.
    pub fn standard(caudra_cache: &Path) -> Self {
        Self {
            cache: caudra_cache.join(CACHE_SUBDIRECTORY),
            data: FsPackages::system_data().map(|packages| packages.path().to_owned()),
        }
    }

    /// Where `package`'s files are, if a directory holds it: the data directory first. A folder
    /// in the cache that a link leads outside the cache is refused. The data directory is the
    /// user's own, where `@local` packages are often links to where they are developed.
    pub fn find(&self, package: &PackageSpec) -> Result<Option<PathBuf>, PackageError> {
        let found = |directory: &Path| {
            FsPackages::new(directory)
                .obtain(package)
                .map(|root| root.path().to_owned())
        };
        if let Some(found) = self.data.as_deref().and_then(found) {
            return Ok(Some(found));
        }
        let Some(cached) = found(&self.cache) else {
            return Ok(None);
        };
        let inside = match (cached.canonicalize(), self.cache.canonicalize()) {
            (Ok(cached), Ok(cache)) => cached.starts_with(cache),
            _ => false,
        };
        match inside {
            true => Ok(Some(cached)),
            false => Err(PackageError::Other(Some(OUTSIDE_CACHE.into()))),
        }
    }
}

/// Downloads `package` from Typst Universe into `dirs`' cache, held to [`MAX_ARCHIVE_BYTES`],
/// [`MAX_UNPACKED_BYTES`], [`MAX_ARCHIVE_ENTRIES`] and [`DOWNLOAD_TIMEOUT`]. A package already
/// there is kept. Blocks, so async callers run it off their runtime.
pub fn download(package: &PackageId, dirs: &PackageDirs) -> Result<(), DownloadError> {
    let spec = &package.0;
    if spec.namespace != UNIVERSE_NAMESPACE {
        return Err(DownloadError::NotUniverse(package.clone()));
    }
    let archive = fetch(package)?;
    store(&dirs.cache, spec, &archive).map_err(|error| DownloadError::Store {
        package: package.clone(),
        why: error.to_string(),
    })
}

/// Unpacks `archive` as `spec`'s folder in the cache at `cache`, first into a staging folder
/// beside it, then moved into place. Every folder below the cache on the way is a real folder,
/// created when missing, never a link, so nothing is written outside the cache. A package another
/// process stored first is kept.
fn store(cache: &Path, spec: &PackageSpec, archive: &[u8]) -> io::Result<()> {
    fs::create_dir_all(cache)?;
    let mut folder = cache.canonicalize()?;
    for part in [spec.namespace.as_str(), spec.name.as_str()] {
        folder.push(part);
        match fs::create_dir(&folder) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if !fs::symlink_metadata(&folder)?.is_dir() {
            return Err(io::Error::other(LINKED_FOLDER));
        }
    }
    let staging = Staging::create(&folder, spec)?;
    unpack(Cursor::new(archive), &staging.0)?;
    match fs::rename(&staging.0, folder.join(spec.version.to_string())) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// A folder a package unpacks into, removed with what it holds unless it moved into place.
struct Staging(PathBuf);

impl Staging {
    fn create(folder: &Path, spec: &PackageSpec) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let path = folder.join(format!(
            "{STAGING_PREFIX}{}-{}-{nanos}",
            spec.version,
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Where Typst Universe serves the archive of `package`, which [`download`] fetches.
pub fn archive_url(package: &PackageId) -> String {
    let spec = &package.0;
    format!(
        "{UNIVERSE_URL}/{UNIVERSE_NAMESPACE}/{}-{}.tar.gz",
        spec.name, spec.version
    )
}

/// The compressed archive of `package`.
fn fetch(package: &PackageId) -> Result<Vec<u8>, DownloadError> {
    let network = |why: String| DownloadError::Network {
        package: package.clone(),
        why,
    };
    let url = Url::parse(&archive_url(package)).map_err(|error| network(error.to_string()))?;
    let client = client::builder(&caudra_config::proxy_route(&url))
        .map_err(|error: ClientError| network(error.to_string()))?
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|error| network(client::describe(error)))?;
    client::block_on(async {
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|error| network(client::describe(error)))?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Err(DownloadError::NotFound(package.clone())),
            status => {
                return Err(DownloadError::Status {
                    package: package.clone(),
                    status: status.as_u16(),
                });
            }
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_ARCHIVE_BYTES)
        {
            return Err(DownloadError::TooLarge(package.clone()));
        }
        let mut archive = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| network(client::describe(error)))?
        {
            archive.extend_from_slice(&chunk);
            if archive.len() as u64 > MAX_ARCHIVE_BYTES {
                return Err(DownloadError::TooLarge(package.clone()));
            }
        }
        Ok(archive)
    })
    .map_err(|error| network(error.to_string()))?
}

/// Unpacks the gzipped tar `archive` into `directory`, held to [`MAX_UNPACKED_BYTES`] and
/// [`MAX_ARCHIVE_ENTRIES`]. Only files and folders unpack: a link, a device, a FIFO or a sparse
/// file refuses the archive, and so does a path that leads out of `directory`.
fn unpack(archive: impl Read, directory: &Path) -> io::Result<()> {
    let decompressed = Bounded {
        inner: GzDecoder::new(archive),
        left: MAX_UNPACKED_BYTES,
    };
    let mut archive = Archive::new(decompressed);
    let mut entries = 0;
    let mut bytes: u64 = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        if !kind.is_file() && !kind.is_dir() {
            return Err(io::Error::other(UNSUPPORTED_ENTRY));
        }
        entries += 1;
        if entries > MAX_ARCHIVE_ENTRIES {
            return Err(io::Error::other(TOO_MANY_ENTRIES));
        }
        bytes = bytes.saturating_add(entry.size());
        if bytes > MAX_UNPACKED_BYTES {
            return Err(io::Error::other(UNPACKED_TOO_LARGE));
        }
        if !entry.unpack_in(directory)? {
            return Err(io::Error::other(ENTRY_OUTSIDE));
        }
    }
    Ok(())
}

/// A reader that fails once it read past `left` bytes.
struct Bounded<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.left = self
            .left
            .checked_sub(read as u64)
            .ok_or_else(|| io::Error::other(UNPACKED_TOO_LARGE))?;
        Ok(read)
    }
}

impl Display for PackageId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for PackageId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        PackageSpec::from_str(text)
            .map(Self)
            .map_err(|error| error.to_string())
    }
}

impl Serialize for PackageId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PackageId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, EntryType, Header};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const LIBRARY: &str = "lib.typ";
    const MANIFEST: &str = "typst.toml";
    const FOLDER: &str = "assets/";
    const CONTENTS: &[u8] = b"#let greet() = [Hello]\n";
    const LINK_TARGET: &str = "/etc/passwd";
    const ESCAPING: &[u8] = b"../escaped.typ";
    const FILE_MODE: u32 = 0o644;
    const PACKAGE: &str = "@preview/greeter:0.2.0";

    /// An archive entry as a test builds it: a kind, a path, and the size its header claims.
    struct Entry {
        kind: EntryType,
        path: &'static [u8],
        size: u64,
    }

    impl Entry {
        fn file(path: &'static str) -> Self {
            Self {
                kind: EntryType::Regular,
                path: path.as_bytes(),
                size: CONTENTS.len() as u64,
            }
        }

        fn of(kind: EntryType, path: &'static str) -> Self {
            Self {
                kind,
                path: path.as_bytes(),
                size: 0,
            }
        }
    }

    /// A gzipped tar of `entries`, each header written as given, a file's data its claimed size
    /// of [`CONTENTS`] or nothing.
    fn archive(entries: impl IntoIterator<Item = Entry>) -> Vec<u8> {
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for entry in entries {
            let mut header = Header::new_gnu();
            header.as_gnu_mut().unwrap().name[..entry.path.len()].copy_from_slice(entry.path);
            header.set_entry_type(entry.kind);
            header.set_size(entry.size);
            header.set_mode(FILE_MODE);
            if entry.kind.is_symlink() {
                header.set_link_name(LINK_TARGET).unwrap();
            }
            if entry.kind.is_gnu_sparse() {
                header.as_gnu_mut().unwrap().set_real_size(entry.size);
            }
            header.set_cksum();
            let data: &[u8] = match entry.size == CONTENTS.len() as u64 {
                true => CONTENTS,
                false => &[],
            };
            builder.append(&header, data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn unpacked(entries: impl IntoIterator<Item = Entry>) -> (TempDir, io::Result<()>) {
        let directory = TempDir::new().unwrap();
        let result = unpack(Cursor::new(archive(entries)), directory.path());
        (directory, result)
    }

    fn refusal(result: io::Result<()>) -> String {
        result.unwrap_err().to_string()
    }

    #[test]
    fn files_and_folders_unpack() {
        let (directory, result) = unpacked([
            Entry::file(MANIFEST),
            Entry::of(EntryType::Directory, FOLDER),
            Entry::file(LIBRARY),
        ]);
        result.unwrap();
        assert_eq!(fs::read(directory.path().join(LIBRARY)).unwrap(), CONTENTS);
        assert!(directory.path().join(FOLDER).is_dir());
    }

    #[test_case(EntryType::Symlink ; "a_link")]
    #[test_case(EntryType::Link ; "a_hard_link")]
    #[test_case(EntryType::Char ; "a_character_device")]
    #[test_case(EntryType::Block ; "a_block_device")]
    #[test_case(EntryType::Fifo ; "a_fifo")]
    #[test_case(EntryType::GNUSparse ; "a_sparse_file")]
    fn an_entry_that_is_not_a_file_or_folder_refuses_the_archive(kind: EntryType) {
        let (directory, result) = unpacked([Entry::file(MANIFEST), Entry::of(kind, LIBRARY)]);
        assert_eq!(refusal(result), UNSUPPORTED_ENTRY);
        assert!(!directory.path().join(LIBRARY).exists());
    }

    #[test]
    fn files_past_the_unpacked_limit_refuse_the_archive() {
        let claimed = Entry {
            size: MAX_UNPACKED_BYTES + 1,
            ..Entry::file(LIBRARY)
        };
        let (_directory, result) = unpacked([claimed]);
        assert_eq!(refusal(result), UNPACKED_TOO_LARGE);
    }

    #[test]
    fn more_entries_than_the_limit_refuse_the_archive() {
        let entries = (0..=MAX_ARCHIVE_ENTRIES).map(|_| Entry::of(EntryType::Directory, FOLDER));
        let (_directory, result) = unpacked(entries);
        assert_eq!(refusal(result), TOO_MANY_ENTRIES);
    }

    #[test]
    fn an_entry_outside_the_folder_refuses_the_archive() {
        let escaping = Entry {
            path: ESCAPING,
            ..Entry::file(LIBRARY)
        };
        let (directory, result) = unpacked([escaping]);
        assert_eq!(refusal(result), ENTRY_OUTSIDE);
        assert!(!directory.path().with_file_name("escaped.typ").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_cached_package_a_link_leads_outside_the_cache_is_refused() {
        let directory = TempDir::new().unwrap();
        let outside = directory.path().join("outside");
        fs::create_dir_all(outside.join("0.1.0")).unwrap();
        let dirs = PackageDirs {
            cache: directory.path().join("cache"),
            data: None,
        };
        fs::create_dir_all(dirs.cache.join(UNIVERSE_NAMESPACE)).unwrap();
        std::os::unix::fs::symlink(&outside, dirs.cache.join(UNIVERSE_NAMESPACE).join("linked"))
            .unwrap();
        let spec: PackageSpec = "@preview/linked:0.1.0".parse().unwrap();
        assert!(dirs.find(&spec).is_err());
    }

    #[test]
    fn a_package_is_stored_in_the_cache() {
        let cache = TempDir::new().unwrap();
        let spec: PackageSpec = PACKAGE.parse().unwrap();
        store(cache.path(), &spec, &archive([Entry::file(LIBRARY)])).unwrap();
        let dirs = PackageDirs {
            cache: cache.path().to_path_buf(),
            data: None,
        };
        let found = dirs.find(&spec).unwrap().unwrap();
        assert_eq!(fs::read(found.join(LIBRARY)).unwrap(), CONTENTS);
        let names: Vec<_> = fs::read_dir(found.parent().unwrap()).unwrap().collect();
        assert_eq!(names.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_version_below_a_linked_folder_is_not_stored() {
        let directory = TempDir::new().unwrap();
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let cache = directory.path().join("cache");
        fs::create_dir_all(cache.join(UNIVERSE_NAMESPACE)).unwrap();
        std::os::unix::fs::symlink(&outside, cache.join(UNIVERSE_NAMESPACE).join("greeter"))
            .unwrap();
        let spec: PackageSpec = PACKAGE.parse().unwrap();
        let refused = store(&cache, &spec, &archive([Entry::file(LIBRARY)]));
        assert_eq!(refusal(refused), LINKED_FOLDER);
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
    }
}
