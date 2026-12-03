//! Finds a Chromium-family browser: the configured path, then the environment, then `PATH`, then
//! well-known install paths, then Caudra's own Chrome for Testing installs, then Playwright's.

use std::cmp::Reverse;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const ENV_KEYS: &[&str] = &["CAUDRA_BROWSER", "CHROME_PATH", "BROWSER_EXECUTABLE"];
#[cfg(not(windows))]
const PATH_NAMES: &[&str] = &[
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "microsoft-edge-stable",
    "microsoft-edge",
    "brave-browser",
    "chrome-headless-shell",
];
#[cfg(windows)]
const PATH_NAMES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "brave.exe",
    "chrome-headless-shell.exe",
];
#[cfg(not(windows))]
const WELL_KNOWN: &[&str] = &[
    "/opt/google/chrome/chrome",
    "/usr/lib/chromium/chromium",
    "/snap/bin/chromium",
    "/opt/microsoft/msedge/msedge",
    "/opt/brave.com/brave/brave",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
];
/// Relative to `%ProgramFiles%`, `%ProgramFiles(x86)%` and `%LOCALAPPDATA%`.
#[cfg(windows)]
const WELL_KNOWN: &[&str] = &[
    r"Google\Chrome\Application\chrome.exe",
    r"Microsoft\Edge\Application\msedge.exe",
    r"BraveSoftware\Brave-Browser\Application\brave.exe",
    r"Chromium\Application\chrome.exe",
];
#[cfg(windows)]
const WINDOWS_ROOTS: &[&str] = &["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
/// Where the executable sits inside an unpacked Chrome for Testing or Playwright download, by the
/// directory prefix the download is unpacked under.
const FULL_LAYOUTS: &[&str] = &[
    "chrome-linux64/chrome",
    "chrome-linux/chrome",
    "chrome-win64/chrome.exe",
    "chrome-win/chrome.exe",
    "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
];
const SHELL_LAYOUTS: &[&str] = &[
    "chrome-headless-shell-linux64/chrome-headless-shell",
    "chrome-headless-shell-win64/chrome-headless-shell.exe",
    "chrome-headless-shell-mac-arm64/chrome-headless-shell",
    "chrome-headless-shell-mac-x64/chrome-headless-shell",
    "chrome-linux/headless_shell",
];
const PLAYWRIGHT_CACHE: &str = ".cache/ms-playwright";
pub(crate) const HEADLESS_SHELL_PREFIXES: &[&str] =
    &["chrome-headless-shell", "chromium_headless_shell"];
pub(crate) const FULL_PREFIXES: &[&str] = &["chrome-", "chromium-"];
pub const NOT_FOUND: &str = "No Chrome, Chromium, Edge or Brave was found. Install Chrome for Testing from the Browser panel of the web UI, or set `[browser] executable` in caudra.toml.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Flavor {
    /// `chrome-headless-shell`: light, but ships no DevTools frontend.
    HeadlessShell,
    /// A full Chrome or Chromium, DevTools included.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    Config,
    Environment,
    Path,
    WellKnown,
    CaudraCache,
    PlaywrightCache,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub path: PathBuf,
    pub source: Source,
    pub flavor: Flavor,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotFound {
    #[error("[browser] executable {} is not an executable file", .0.display())]
    Configured(PathBuf),
    #[error("{NOT_FOUND}")]
    Nowhere,
}

/// Everything discovery reads, so a test can stand in for this machine.
pub struct Places {
    pub configured: Option<PathBuf>,
    pub environment: Vec<(&'static str, OsString)>,
    pub search_path: OsString,
    pub well_known: Vec<PathBuf>,
    pub caudra_cache: PathBuf,
    pub playwright_cache: Option<PathBuf>,
}

impl Places {
    pub fn of_this_machine(configured: Option<PathBuf>, caudra_cache: PathBuf) -> Self {
        Self {
            configured,
            environment: ENV_KEYS
                .iter()
                .filter_map(|key| env::var_os(key).map(|value| (*key, value)))
                .collect(),
            search_path: env::var_os("PATH").unwrap_or_default(),
            well_known: well_known(),
            caudra_cache,
            playwright_cache: env::home_dir().map(|home| home.join(PLAYWRIGHT_CACHE)),
        }
    }
}

#[cfg(not(windows))]
fn well_known() -> Vec<PathBuf> {
    WELL_KNOWN.iter().map(PathBuf::from).collect()
}

#[cfg(windows)]
fn well_known() -> Vec<PathBuf> {
    WINDOWS_ROOTS
        .iter()
        .filter_map(|root| env::var_os(root).map(PathBuf::from))
        .flat_map(|root| WELL_KNOWN.iter().map(move |path| root.join(path)))
        .collect()
}

pub fn discover(places: &Places) -> Result<Found, NotFound> {
    let found = |path: PathBuf, source| Found {
        flavor: flavor_of(&path),
        path,
        source,
    };
    if let Some(path) = &places.configured {
        return match is_executable(path) {
            true => Ok(found(path.clone(), Source::Config)),
            false => Err(NotFound::Configured(path.clone())),
        };
    }
    let from_environment = places
        .environment
        .iter()
        .map(|(_, value)| PathBuf::from(value))
        .find(|path| is_executable(path));
    let on_path = || {
        PATH_NAMES.iter().find_map(|name| {
            env::split_paths(&places.search_path)
                .map(|directory| directory.join(name))
                .find(|path| is_executable(path))
        })
    };
    let well_known = || {
        places
            .well_known
            .iter()
            .find(|path| is_executable(path))
            .cloned()
    };
    from_environment
        .map(|path| found(path, Source::Environment))
        .or_else(|| on_path().map(|path| found(path, Source::Path)))
        .or_else(|| well_known().map(|path| found(path, Source::WellKnown)))
        .or_else(|| newest_in(&places.caudra_cache).map(|path| found(path, Source::CaudraCache)))
        .or_else(|| {
            places
                .playwright_cache
                .as_deref()
                .and_then(newest_in)
                .map(|path| found(path, Source::PlaywrightCache))
        })
        .ok_or(NotFound::Nowhere)
}

/// The newest download under `root`, full builds before headless shells, so DevTools works
/// whenever one is there.
fn newest_in(root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<(Flavor, String, PathBuf)> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = executable_in(&entry.path(), download_flavor(&name)?)?;
            Some((flavor_of(&path), name, path))
        })
        .collect();
    candidates.sort_by_key(|(flavor, name, _)| {
        (*flavor == Flavor::HeadlessShell, Reverse(version_key(name)))
    });
    candidates.into_iter().next().map(|(_, _, path)| path)
}

/// The executable inside one unpacked Chrome for Testing or Playwright download.
pub(crate) fn executable_in(download: &Path, flavor: Flavor) -> Option<PathBuf> {
    let layouts = match flavor {
        Flavor::HeadlessShell => SHELL_LAYOUTS,
        Flavor::Full => FULL_LAYOUTS,
    };
    layouts
        .iter()
        .map(|layout| download.join(layout))
        .find(|path| is_executable(path))
}

pub(crate) fn download_flavor(name: &str) -> Option<Flavor> {
    if HEADLESS_SHELL_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        Some(Flavor::HeadlessShell)
    } else if FULL_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
        Some(Flavor::Full)
    } else {
        None
    }
}

/// `chrome-156.0.8078.80` sorts by its numbers, so 156.0.10 comes after 156.0.9.
pub(crate) fn version_key(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

fn flavor_of(path: &Path) -> Flavor {
    let headless = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains("headless"));
    match headless {
        true => Flavor::HeadlessShell,
        false => Flavor::Full,
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    const ANY_EXECUTE: u32 = 0o111;
    fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.permissions().mode() & ANY_EXECUTE != 0
    })
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const EXECUTABLE: u32 = 0o755;
    const PLAIN: u32 = 0o644;
    const NEWER_FULL: &str = "chrome-156.0.10.1";
    const OLDER_FULL: &str = "chrome-156.0.9.1";
    const SHELL: &str = "chrome-headless-shell-157.0.0.1";

    fn executable(path: &Path, mode: u32) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        path.to_owned()
    }

    fn nowhere(cache: &Path) -> Places {
        Places {
            configured: None,
            environment: Vec::new(),
            search_path: OsString::new(),
            well_known: Vec::new(),
            caudra_cache: cache.to_owned(),
            playwright_cache: None,
        }
    }

    #[test]
    fn a_configured_path_wins_or_fails_alone() {
        let temp = TempDir::new().unwrap();
        let configured = executable(&temp.path().join("chrome"), PLAIN);
        let mut places = nowhere(temp.path());
        places.environment = vec![(
            ENV_KEYS[0],
            executable(&temp.path().join("env/chrome"), EXECUTABLE).into(),
        )];
        places.configured = Some(configured.clone());
        assert_eq!(discover(&places), Err(NotFound::Configured(configured)));
    }

    #[test]
    fn the_environment_comes_before_path() {
        let temp = TempDir::new().unwrap();
        let mut places = nowhere(temp.path());
        let from_env = executable(&temp.path().join("env/chrome"), EXECUTABLE);
        executable(&temp.path().join("bin").join(PATH_NAMES[0]), EXECUTABLE);
        places.environment = vec![(ENV_KEYS[1], from_env.clone().into())];
        places.search_path = temp.path().join("bin").into();
        let found = discover(&places).unwrap();
        assert_eq!((found.path, found.source), (from_env, Source::Environment));
    }

    #[test]
    fn a_cache_offers_its_newest_full_build_first() {
        let temp = TempDir::new().unwrap();
        for name in [OLDER_FULL, NEWER_FULL] {
            executable(&temp.path().join(name).join(FULL_LAYOUTS[0]), EXECUTABLE);
        }
        executable(&temp.path().join(SHELL).join(SHELL_LAYOUTS[0]), EXECUTABLE);
        let found = discover(&nowhere(temp.path())).unwrap();
        assert_eq!(
            found,
            Found {
                path: temp.path().join(NEWER_FULL).join(FULL_LAYOUTS[0]),
                source: Source::CaudraCache,
                flavor: Flavor::Full,
            }
        );
    }

    #[test_case(SHELL, SHELL_LAYOUTS[0], Flavor::HeadlessShell ; "headless_shell")]
    #[test_case("chromium-1243", FULL_LAYOUTS[0], Flavor::Full ; "playwright_chromium")]
    fn a_download_is_found_by_its_layout(directory: &str, layout: &str, flavor: Flavor) {
        let temp = TempDir::new().unwrap();
        executable(&temp.path().join(directory).join(layout), EXECUTABLE);
        assert_eq!(discover(&nowhere(temp.path())).unwrap().flavor, flavor);
    }

    #[test]
    fn nothing_found_says_how_to_install() {
        let temp = TempDir::new().unwrap();
        let error = discover(&nowhere(temp.path())).unwrap_err();
        assert_eq!(error.to_string(), NOT_FOUND);
    }
}
