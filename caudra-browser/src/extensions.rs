//! The unpacked extensions a profile's browser loads: each directory's manifest, checked before
//! Chromium starts, and how they get in. On Unix the browser loads them over the CDP pipe with
//! `Extensions.loadUnpacked` on every launch, since Chromium keeps none it loaded that way. Windows
//! has no pipe, so they go in with `--load-extension`, which branded Chrome, Edge and Brave ignore.
//! Incognito contexts run none of them.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::BrowserError;
use crate::discover::{Flavor, Found};

const MANIFEST: &str = "manifest.json";
const SUPPORTED_MANIFEST: u32 = 3;
#[cfg(unix)]
const LOAD_UNPACKED: &str = "Extensions.loadUnpacked";
pub const NEEDS_FULL_BUILD: &str = "Extensions need Chrome for Testing or Chromium. Install Chrome for Testing from the Browser panel of the web UI, or set [browser] executable";
pub const HEADLESS_SHELL: &str = "chrome-headless-shell runs no extensions";
#[cfg(any(windows, test))]
const BRANDED: &[(&str, &str)] = &[
    ("google/chrome/application/", "Google Chrome"),
    ("/msedge", "Microsoft Edge"),
    ("/brave", "Brave"),
];

/// Why a directory is no extension the browser can load.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtensionError {
    #[error("extension path {} is not absolute", .0.display())]
    NotAbsolute(PathBuf),
    #[error("no extension directory {}", .0.display())]
    Missing(PathBuf),
    #[error("{} holds no {MANIFEST}", .0.display())]
    NoManifest(PathBuf),
    #[error("{MANIFEST} in {} is not valid: {reason}", .path.display())]
    BadManifest { path: PathBuf, reason: String },
    #[error("{} is a Manifest V{version} extension; the browser runs only Manifest V{SUPPORTED_MANIFEST}", .path.display())]
    Unsupported { path: PathBuf, version: u32 },
    /// `--load-extension` takes a comma-separated list, so a comma would split the path.
    #[cfg(any(windows, test))]
    #[error("extension path {} holds a comma, which Chromium on Windows cannot load", .0.display())]
    Comma(PathBuf),
}

/// The fields of `manifest.json` shown for an extension.
#[derive(Deserialize)]
struct Manifest {
    manifest_version: u32,
    name: String,
    version: String,
}

/// One unpacked extension of a profile, as its manifest names it. `error` says why it cannot load
/// once its directory changed since it was added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    pub path: PathBuf,
    pub name: Option<String>,
    pub version: Option<String>,
    pub error: Option<String>,
}

impl Extension {
    /// The extension in `path`, read off the disk now.
    pub fn read(path: &Path) -> Self {
        match manifest(path) {
            Ok(manifest) => Self {
                path: path.to_owned(),
                name: Some(manifest.name),
                version: Some(manifest.version),
                error: None,
            },
            Err(error) => Self {
                path: path.to_owned(),
                name: None,
                version: None,
                error: Some(error.to_string()),
            },
        }
    }
}

/// Checks that `path` is an absolute directory holding a Manifest V3 `manifest.json`.
pub fn check(path: &Path) -> Result<(), ExtensionError> {
    manifest(path).map(drop)
}

fn manifest(path: &Path) -> Result<Manifest, ExtensionError> {
    if !path.is_absolute() {
        return Err(ExtensionError::NotAbsolute(path.to_owned()));
    }
    #[cfg(windows)]
    comma_free(path)?;
    if !path.is_dir() {
        return Err(ExtensionError::Missing(path.to_owned()));
    }
    let bad = |reason: String| ExtensionError::BadManifest {
        path: path.to_owned(),
        reason,
    };
    let text = match fs::read_to_string(path.join(MANIFEST)) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ExtensionError::NoManifest(path.to_owned()));
        }
        Err(error) => return Err(bad(error.to_string())),
    };
    let manifest: Manifest = serde_json::from_str(&text).map_err(|error| bad(error.to_string()))?;
    match manifest.manifest_version {
        SUPPORTED_MANIFEST => Ok(manifest),
        version => Err(ExtensionError::Unsupported {
            path: path.to_owned(),
            version,
        }),
    }
}

/// Refuses `path` when it holds a comma, which `--load-extension` would split it at.
#[cfg(any(windows, test))]
fn comma_free(path: &Path) -> Result<(), ExtensionError> {
    match path.as_os_str().to_string_lossy().contains(',') {
        true => Err(ExtensionError::Comma(path.to_owned())),
        false => Ok(()),
    }
}

/// Why `executable` cannot load extensions, `None` when it can or may.
pub fn unsupported(executable: &Found) -> Option<String> {
    if executable.flavor == Flavor::HeadlessShell {
        return Some(format!("{HEADLESS_SHELL}. {NEEDS_FULL_BUILD}"));
    }
    #[cfg(windows)]
    if let Some(product) = branded(&executable.path) {
        return Some(format!(
            "{product} ignores --load-extension. {NEEDS_FULL_BUILD}"
        ));
    }
    None
}

/// The branded product `path` runs, judged by where it is installed.
#[cfg(any(windows, test))]
fn branded(path: &Path) -> Option<&'static str> {
    let path = path.to_string_lossy().to_lowercase().replace('\\', "/");
    BRANDED
        .iter()
        .find(|(marker, _)| path.contains(marker))
        .map(|(_, product)| *product)
}

/// The `extensions` the browser starts with, refused when `executable` loads none. A directory
/// that no longer holds a manifest it runs is left out, and the profile's list shows why.
pub(crate) fn usable(
    executable: &Found,
    extensions: Vec<PathBuf>,
) -> Result<Vec<PathBuf>, BrowserError> {
    if extensions.is_empty() {
        return Ok(extensions);
    }
    if let Some(reason) = unsupported(executable) {
        return Err(BrowserError::Refused(reason));
    }
    Ok(extensions
        .into_iter()
        .filter(|path| match check(path) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "the browser starts without an extension");
                false
            }
        })
        .collect())
}

/// The flags Chromium starts with to load `extensions`.
pub(crate) fn flags(extensions: &[PathBuf]) -> Vec<OsString> {
    if extensions.is_empty() {
        return Vec::new();
    }
    platform_flags(extensions)
}

#[cfg(unix)]
fn platform_flags(_extensions: &[PathBuf]) -> Vec<OsString> {
    vec![OsString::from("--enable-unsafe-extension-debugging")]
}

#[cfg(windows)]
fn platform_flags(extensions: &[PathBuf]) -> Vec<OsString> {
    let mut joined = OsString::new();
    for (index, path) in extensions.iter().enumerate() {
        if index > 0 {
            joined.push(",");
        }
        joined.push(path);
    }
    ["--load-extension=", "--disable-extensions-except="]
        .into_iter()
        .map(|flag| {
            let mut flag = OsString::from(flag);
            flag.push(&joined);
            flag
        })
        .collect()
}

/// Loads `extensions` into the browser `cdp` speaks to, refusing the launch at the first that
/// does not load.
#[cfg(unix)]
pub(crate) async fn load(
    cdp: &crate::cdp::Cdp,
    extensions: &[PathBuf],
) -> Result<(), BrowserError> {
    for path in extensions {
        cdp.call(LOAD_UNPACKED, serde_json::json!({ "path": path }), None)
            .await
            .map_err(|error| {
                BrowserError::Refused(format!(
                    "extension {} did not load: {error}. {NEEDS_FULL_BUILD}",
                    path.display()
                ))
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        BrowserError, Extension, ExtensionError, HEADLESS_SHELL, MANIFEST, branded, check,
        comma_free, unsupported, usable,
    };
    use crate::discover::{Flavor, Found, Source};

    const VALID: &str = r#"{ "manifest_version": 3, "name": "Marker", "version": "1.2" }"#;
    const OLD: &str = r#"{ "manifest_version": 2, "name": "Old", "version": "1" }"#;
    const TRUNCATED: &str = r#"{ "manifest_version": 3, "name": "#;
    const NAMELESS: &str = r#"{ "manifest_version": 3, "version": "1" }"#;

    fn extension(manifest: Option<&str>) -> TempDir {
        let directory = TempDir::new().unwrap();
        if let Some(manifest) = manifest {
            fs::write(directory.path().join(MANIFEST), manifest).unwrap();
        }
        directory
    }

    fn found(path: &str, flavor: Flavor) -> Found {
        Found {
            path: PathBuf::from(path),
            source: Source::Config,
            flavor,
        }
    }

    #[test]
    fn a_manifest_v3_directory_reads_its_name_and_version() {
        let directory = extension(Some(VALID));

        let read = Extension::read(directory.path());

        assert_eq!(
            (read.name.as_deref(), read.version.as_deref(), read.error),
            (Some("Marker"), Some("1.2"), None)
        );
    }

    #[test_case(Some(OLD), "Manifest V2" ; "manifest_v2")]
    #[test_case(Some(TRUNCATED), "is not valid" ; "bad_json")]
    #[test_case(Some(NAMELESS), "missing field `name`" ; "no_name")]
    #[test_case(None, "holds no manifest.json" ; "no_manifest")]
    fn a_directory_without_a_usable_manifest_is_refused(manifest: Option<&str>, why: &str) {
        let directory = extension(manifest);

        let refused = check(directory.path()).unwrap_err().to_string();

        assert!(refused.contains(why), "{refused}");
    }

    #[test]
    fn a_missing_or_relative_directory_is_refused() {
        let directory = TempDir::new().unwrap();
        let gone = directory.path().join("gone");

        assert_eq!(check(&gone), Err(ExtensionError::Missing(gone.clone())));
        assert_eq!(
            check(Path::new("extension")),
            Err(ExtensionError::NotAbsolute(PathBuf::from("extension")))
        );
        assert!(Extension::read(&gone).error.is_some());
    }

    #[test]
    fn the_headless_shell_is_refused_before_any_manifest_is_read() {
        let shell = found("/cache/chrome-headless-shell", Flavor::HeadlessShell);

        let refused = usable(&shell, vec![PathBuf::from("/nowhere")]).unwrap_err();

        assert!(
            matches!(&refused, BrowserError::Refused(reason) if reason.starts_with(HEADLESS_SHELL)),
            "{refused}"
        );
        assert_eq!(
            unsupported(&found("/cache/chrome-linux64/chrome", Flavor::Full)),
            None
        );
        assert_eq!(usable(&shell, Vec::new()), Ok(Vec::new()));
    }

    #[test]
    fn a_directory_that_went_bad_is_left_out_of_the_launch() {
        let good = extension(Some(VALID));
        let old = extension(Some(OLD));
        let full = found("/cache/chrome-linux64/chrome", Flavor::Full);

        let loaded = usable(&full, vec![old.path().to_owned(), good.path().to_owned()]);

        assert_eq!(loaded, Ok(vec![good.path().to_owned()]));
    }

    #[test_case(r"C:\Program Files\Google\Chrome\Application\chrome.exe", Some("Google Chrome") ; "branded_chrome")]
    #[test_case(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe", Some("Microsoft Edge") ; "edge")]
    #[test_case(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe", Some("Brave") ; "brave")]
    #[test_case(r"C:\Users\ada\AppData\Local\Chromium\Application\chrome.exe", None ; "chromium")]
    #[test_case(r"C:\caudra\chrome-156\chrome-win64\chrome.exe", None ; "chrome_for_testing")]
    fn a_branded_windows_install_is_told_by_its_path(path: &str, expected: Option<&str>) {
        assert_eq!(branded(Path::new(path)), expected);
    }

    #[test_case("/ext/plain", true ; "a_plain_path")]
    #[test_case("/ext/a,b", false ; "a_path_with_a_comma")]
    fn a_path_with_a_comma_is_refused(path: &str, loads: bool) {
        let path = Path::new(path);

        assert_eq!(comma_free(path).is_ok(), loads);
    }
}
