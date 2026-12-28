//! The guest kernel, libkrunfw, which the VMM opens at run time. It is GPL-2.0, so Caudra never
//! links it: the user agrees to a download of microsandbox's pinned build into the private home,
//! checked against the digest the release published.

use std::env::consts::{ARCH, OS};
use std::fmt::Write as _;
#[cfg(debug_assertions)]
use std::fs::File;
#[cfg(debug_assertions)]
use std::io::Read as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use caudra_config::client::{ClientError, builder, describe};
use caudra_config::https_proxy_route;
use microsandbox::config::set_sdk_libkrunfw_path;
use microsandbox_utils::{
    LIB_SUBDIR, PREBUILT_VERSION, libkrunfw_download_url, libkrunfw_filename,
};
use reqwest::redirect::{Attempt, Policy};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::progress::{Meter, Moved, Phase, Report};

const HTTPS_SCHEME: &str = "https";
/// GitHub answers a release asset with a redirect to its download host.
const MAX_REDIRECTS: usize = 5;
/// The pinned builds are about 22 MB; anything far larger is not one of them.
const MAX_KERNEL_BYTES: usize = 64 * 1024 * 1024;
/// `static_kernel` holds the load and entry addresses of the Linux builds: check them when a
/// digest changes.
const KERNEL_SHA256: [((&str, &str), &str); 3] = [
    (
        ("linux", "x86_64"),
        "2b7ac057570c7b83ea418ddb88e5b6f1767427c3bf341837cc47123fdc83e161",
    ),
    (
        ("linux", "aarch64"),
        "ac2410a99957b2737cc96600cb78e265e98c5cbad454313d2832db0970111b4b",
    ),
    (
        ("macos", "aarch64"),
        "0577bf422af7c3d080b52ae25dce0d0f2a365139af34fd0870e4632f60d93384",
    ),
];
/// The last x86-64 build that boots without the x86-64-v3 instructions. Drop it once the pinned
/// release boots on every x86-64 processor again:
/// <https://github.com/superradcompany/microsandbox/issues/2127>.
const BASELINE_VERSION: &str = "0.7.14";
const BASELINE_SHA256: &str = "e5480f2feb911c5d9a508559cc13e35983c9811acc2f136e24bb8040461a7a52";
const BASELINE_FILENAME: &str = "libkrunfw-x86-64-baseline.so";

#[derive(Debug, Error)]
pub enum KernelError {
    #[error("computers have no guest kernel for {0} processors")]
    UnsupportedArch(&'static str),
    #[error("cannot set up the kernel download: {0}")]
    Client(#[from] ClientError),
    #[error("the kernel download failed: {0}")]
    Download(String),
    #[error("the kernel download is larger than {MAX_KERNEL_BYTES} bytes")]
    TooLarge,
    #[error(
        "the downloaded kernel has SHA-256 {actual}, but microsandbox {version} published {expected}"
    )]
    Digest {
        version: &'static str,
        expected: &'static str,
        actual: String,
    },
    #[error("cannot install the kernel at {}: {source}", path.display())]
    Install {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the kernel install stopped: {0}")]
    Interrupted(String),
}

pub enum KernelStatus {
    Installed(PathBuf),
    Missing(KernelOffer),
}

/// A download the user has not agreed to yet. Show [`KernelOffer::url`], and call
/// [`KernelOffer::accept`] only once they agree.
#[derive(Debug)]
pub struct KernelOffer {
    url: String,
    destination: PathBuf,
    build: Build,
}

/// A libkrunfw build that a microsandbox release published.
#[derive(Debug)]
struct Build {
    version: &'static str,
    sha256: &'static str,
    filename: String,
}

/// Where the VMM looks for the kernel in `home`, and whether it is there. An installed kernel
/// becomes the SDK's libkrunfw, the half of the runtime pair that this executable is not.
pub fn status(home: &Path) -> Result<KernelStatus, KernelError> {
    let build = Build::for_host()?;
    let destination = home.join(LIB_SUBDIR).join(&build.filename);
    if destination.is_file() {
        return Ok(KernelStatus::Installed(pair(destination)));
    }
    Ok(KernelStatus::Missing(KernelOffer {
        url: build.url(),
        destination,
        build,
    }))
}

/// Where the kernel for this machine's processors downloads from.
pub fn download_url() -> Result<String, KernelError> {
    Ok(Build::for_host()?.url())
}

impl Build {
    fn for_host() -> Result<Self, KernelError> {
        if runs_pinned_kernel() {
            Self::pinned()
        } else {
            Ok(Self::baseline())
        }
    }

    fn pinned() -> Result<Self, KernelError> {
        let sha256 = KERNEL_SHA256
            .iter()
            .find_map(|(known, digest)| (*known == (OS, ARCH)).then_some(*digest))
            .ok_or(KernelError::UnsupportedArch(ARCH))?;
        Ok(Self {
            version: PREBUILT_VERSION,
            sha256,
            filename: libkrunfw_filename(OS),
        })
    }

    fn baseline() -> Self {
        Self {
            version: BASELINE_VERSION,
            sha256: BASELINE_SHA256,
            filename: BASELINE_FILENAME.to_owned(),
        }
    }

    fn url(&self) -> String {
        libkrunfw_download_url(self.version, ARCH, OS)
    }
}

/// Whether this processor has the x86-64-v3 instructions the pinned x86-64 build uses. Without
/// them the guest stops before its first message, and the start only times out.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn runs_pinned_kernel() -> bool {
    is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("lzcnt")
        && is_x86_feature_detected!("movbe")
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn runs_pinned_kernel() -> bool {
    true
}

impl KernelOffer {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Downloads the kernel, telling `report` how the download goes, checks its digest, and
    /// moves it into place in one rename.
    pub async fn accept(self, report: Report<'_>) -> Result<PathBuf, KernelError> {
        let client = builder(&https_proxy_route())?
            .redirect(Policy::custom(follow_https))
            .build()
            .map_err(|error| KernelError::Download(describe(error)))?;
        let mut response = client
            .get(&self.url)
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|error| KernelError::Download(describe(error)))?;
        let total = response.content_length();
        let mut meter = Meter::default();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| KernelError::Download(describe(error)))?
        {
            if bytes.len() + chunk.len() > MAX_KERNEL_BYTES {
                return Err(KernelError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
            let done = bytes.len() as u64;
            let moved = Moved {
                done,
                fresh: done,
                total,
                ..Moved::of(Phase::Downloading)
            };
            report(meter.measure(moved, Instant::now()));
        }
        tokio::task::spawn_blocking(move || self.install_verified(&bytes))
            .await
            .map_err(|error| KernelError::Interrupted(error.to_string()))?
    }

    #[cfg(debug_assertions)]
    pub fn install_test_kernel(self, path: &Path) -> Result<PathBuf, KernelError> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| {
                file.take(MAX_KERNEL_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
            })
            .map_err(|source| KernelError::Install {
                path: path.to_owned(),
                source,
            })?;
        if bytes.len() > MAX_KERNEL_BYTES {
            return Err(KernelError::TooLarge);
        }
        self.install_verified(&bytes)
    }

    fn install_verified(self, bytes: &[u8]) -> Result<PathBuf, KernelError> {
        verify(bytes, &self.build)?;
        install(bytes, self.destination)
    }
}

fn follow_https(attempt: Attempt) -> reqwest::redirect::Action {
    if attempt.previous().len() >= MAX_REDIRECTS || attempt.url().scheme() != HTTPS_SCHEME {
        attempt.stop()
    } else {
        attempt.follow()
    }
}

fn verify(bytes: &[u8], build: &Build) -> Result<(), KernelError> {
    let actual = Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    if actual != build.sha256 {
        return Err(KernelError::Digest {
            version: build.version,
            expected: build.sha256,
            actual,
        });
    }
    Ok(())
}

fn pair(kernel: PathBuf) -> PathBuf {
    set_sdk_libkrunfw_path(&kernel);
    kernel
}

fn install(bytes: &[u8], destination: PathBuf) -> Result<PathBuf, KernelError> {
    let staged = destination
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
        .and_then(|directory| {
            std::fs::create_dir_all(directory)?;
            NamedTempFile::new_in(directory)
        })
        .and_then(|mut staged| {
            staged.write_all(bytes)?;
            staged.as_file().sync_all()?;
            Ok(staged)
        });
    match staged.and_then(|staged| staged.persist(&destination).map_err(|error| error.error)) {
        Ok(_) => Ok(pair(destination)),
        Err(source) => Err(KernelError::Install {
            path: destination,
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{ARCH, Build, KernelError, KernelStatus, download_url, install, status, verify};

    const KERNEL: &[u8] = b"not really a kernel";
    const KERNEL_SHA256: &str = "100d125cca4dd28597fbbbac418ec0091d3f121443803dc19156c766c432161e";
    const OTHER_SHA256: &str = "2b7ac057570c7b83ea418ddb88e5b6f1767427c3bf341837cc47123fdc83e161";

    #[test_case(KERNEL_SHA256, true; "matching digest")]
    #[test_case(OTHER_SHA256, false; "another build")]
    fn verify_accepts_only_the_pinned_digest(sha256: &'static str, accepted: bool) {
        let build = Build {
            sha256,
            ..Build::baseline()
        };
        match verify(KERNEL, &build) {
            Ok(()) => assert!(accepted),
            Err(KernelError::Digest { actual, .. }) => {
                assert!(!accepted);
                assert_eq!(actual, KERNEL_SHA256);
            }
            Err(error) => panic!("unexpected error: {error}"),
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    fn a_local_test_kernel_must_match_the_release() {
        let home = TempDir::new().unwrap();
        let path = home.path().join("kernel");
        std::fs::write(&path, KERNEL).unwrap();
        let KernelStatus::Missing(offer) = status(home.path()).unwrap() else {
            panic!("an empty home has no kernel");
        };
        assert!(matches!(
            offer.install_test_kernel(&path),
            Err(KernelError::Digest { .. })
        ));
        assert!(matches!(status(home.path()), Ok(KernelStatus::Missing(_))));
    }

    #[test]
    fn status_offers_the_kernel_until_it_is_installed() {
        let home = TempDir::new().unwrap();
        let KernelStatus::Missing(offer) = status(home.path()).unwrap() else {
            panic!("an empty home has no kernel");
        };
        assert!(offer.url().contains(ARCH));
        assert_eq!(download_url().unwrap(), offer.url());
        let installed = install(KERNEL, offer.destination).unwrap();
        assert_eq!(std::fs::read(&installed).unwrap(), KERNEL);
        let KernelStatus::Installed(path) = status(home.path()).unwrap() else {
            panic!("the kernel was installed");
        };
        assert_eq!(path, installed);
    }

    #[test]
    fn the_baseline_kernel_never_passes_for_the_pinned_one() {
        let (pinned, baseline) = (Build::pinned().unwrap(), Build::baseline());
        assert_ne!(baseline.filename, pinned.filename);
        assert_ne!(baseline.url(), pinned.url());
    }
}
