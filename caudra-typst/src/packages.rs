//! Typst packages: the directories a compilation reads them from, and [`download`], which fetches
//! one from Typst Universe into Caudra's cache. A compilation never downloads; it names what it
//! missed in [`crate::Compiled::missing_packages`].

use std::fmt::{self, Display, Formatter};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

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
/// The most bytes a package archive may unpack to.
pub const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
/// How long one download may take, from the request to the archive's last byte.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const UNPACKED_TOO_LARGE: &str = "the archive unpacks past its limit";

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

    /// Where `package`'s files are, if a directory holds it: the data directory first.
    pub fn find(&self, package: &PackageSpec) -> Option<PathBuf> {
        self.data
            .iter()
            .chain([&self.cache])
            .find_map(|directory| FsPackages::new(directory).obtain(package))
            .map(|root| root.path().to_owned())
    }
}

/// Downloads `package` from Typst Universe into `dirs`' cache, held to [`MAX_ARCHIVE_BYTES`],
/// [`MAX_UNPACKED_BYTES`] and [`DOWNLOAD_TIMEOUT`]. A package already there is kept. Blocks, so
/// async callers run it off their runtime.
pub fn download(package: &PackageId, dirs: &PackageDirs) -> Result<(), DownloadError> {
    let spec = &package.0;
    if spec.namespace != UNIVERSE_NAMESPACE {
        return Err(DownloadError::NotUniverse(package.clone()));
    }
    let archive = fetch(package)?;
    let stored = FsPackages::new(&dirs.cache).store(spec, |directory| {
        let unpacked = Bounded {
            inner: GzDecoder::new(Cursor::new(archive)),
            left: MAX_UNPACKED_BYTES,
        };
        Archive::new(unpacked)
            .unpack(directory)
            .map_err(|error| PackageError::MalformedArchive(Some(error.to_string().into())))
    });
    stored.map_err(|error| DownloadError::Store {
        package: package.clone(),
        why: error.to_string(),
    })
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
