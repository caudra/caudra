//! What the built-in browser tells sites it is. Headless Chromium names itself `HeadlessChrome` in
//! its user agent, and the headless shell in its client hints too, which sites take for a bot.
//! `[browser] user_agent = "auto"` sends what Chromium sends with a window instead, and any other
//! value as written.

#[cfg(windows)]
use std::fs;
use std::path::Path;
#[cfg(not(windows))]
use std::process::Stdio;
#[cfg(not(windows))]
use std::time::Duration;

use caudra_config::WebUserAgent;
use serde_json::{Value, json};
#[cfg(not(windows))]
use tokio::process::Command;
#[cfg(not(windows))]
use tokio::time;

#[cfg(windows)]
use crate::discover::version_key;

const USER_AGENT_FLAG: &str = "--user-agent=";
const HEADLESS_PRODUCT: &str = "HeadlessChrome/";
const PRODUCT: &str = "Chrome/";
const CHROMIUM_BRAND: &str = "Chromium";
/// The characters and versions Chromium builds its made-up brand from, so sites never match the
/// brand list exactly.
const GREASE_CHARS: [char; 11] = [' ', '(', ':', '-', '.', '/', ')', ';', '=', '?', '_'];
const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];
const FULL_VERSION_SUFFIX: &str = ".0.0.0";
const VERSION_PARTS: usize = 4;
const DESKTOP: &str = "Desktop";
#[cfg(not(windows))]
const VERSION_QUERY: &str = "--version";
#[cfg(not(windows))]
const VERSION_WAIT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const MANIFEST_SUFFIX: &str = ".manifest";

#[cfg(target_os = "macos")]
const UNIFIED_PLATFORM: &str = "Macintosh; Intel Mac OS X 10_15_7";
#[cfg(target_os = "macos")]
const PLATFORM: &str = "macOS";
#[cfg(windows)]
const UNIFIED_PLATFORM: &str = "Windows NT 10.0; Win64; x64";
#[cfg(windows)]
const PLATFORM: &str = "Windows";
#[cfg(not(any(target_os = "macos", windows)))]
const UNIFIED_PLATFORM: &str = "X11; Linux x86_64";
#[cfg(not(any(target_os = "macos", windows)))]
const PLATFORM: &str = "Linux";

const ARCHITECTURE: &str = if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
    "x86"
} else if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
    "arm"
} else {
    ""
};
const BITNESS: &str = if cfg!(target_pointer_width = "64") {
    "64"
} else {
    "32"
};

/// The flag Chromium starts with, so that service workers, which no tab's override reaches, send
/// the user agent too. `auto` needs the version `executable` reports, and starts without the flag
/// when it reports none.
pub(crate) async fn launch_flag(setting: &WebUserAgent, executable: &Path) -> Option<String> {
    let user_agent = match setting {
        WebUserAgent::Custom(custom) => custom.clone(),
        WebUserAgent::Auto => windowed(&installed_version(executable).await?),
    };
    Some(format!("{USER_AGENT_FLAG}{user_agent}"))
}

/// `Emulation.setUserAgentOverride`'s parameters for every page of a browser whose
/// `Browser.getVersion` answered `version`. A custom user agent comes without client hints, as
/// Chromium sends its own `--user-agent`.
pub(crate) fn page_override(setting: &WebUserAgent, version: &Value) -> Value {
    match setting {
        WebUserAgent::Custom(custom) => json!({ "userAgent": custom }),
        WebUserAgent::Auto => {
            let full_version = version["product"]
                .as_str()
                .and_then(|product| product.rsplit_once('/'))
                .map(|(_, full_version)| full_version)
                .unwrap_or_default();
            json!({
                "userAgent": version["userAgent"]
                    .as_str()
                    .unwrap_or_default()
                    .replace(HEADLESS_PRODUCT, PRODUCT),
                "userAgentMetadata": metadata(full_version),
            })
        }
    }
}

/// The user agent Chromium `version` sends with a window, which names only its major version.
fn windowed(version: &str) -> String {
    format!(
        "Mozilla/5.0 ({UNIFIED_PLATFORM}) AppleWebKit/537.36 (KHTML, like Gecko) {PRODUCT}{}{FULL_VERSION_SUFFIX} Safari/537.36",
        major(version)
    )
}

/// The client hints of Chromium `full_version` with a window, on this machine.
fn metadata(full_version: &str) -> Value {
    let major = major(full_version);
    let seed = major.parse().unwrap_or_default();
    json!({
        "brands": brands(seed, major, false),
        "fullVersionList": brands(seed, full_version, true),
        "fullVersion": full_version,
        "platform": PLATFORM,
        "platformVersion": "",
        "architecture": ARCHITECTURE,
        "model": "",
        "mobile": false,
        "bitness": BITNESS,
        "wow64": false,
        "formFactors": [DESKTOP],
    })
}

/// Chromium's brands, a made-up one and `Chromium`, in the order its major version `seed` puts
/// them in.
fn brands(seed: usize, version: &str, full: bool) -> [Value; 2] {
    let grease_version = GREASE_VERSIONS[seed % GREASE_VERSIONS.len()];
    let grease = json!({
        "brand": format!(
            "Not{}A{}Brand",
            GREASE_CHARS[seed % GREASE_CHARS.len()],
            GREASE_CHARS[(seed + 1) % GREASE_CHARS.len()]
        ),
        "version": match full {
            true => format!("{grease_version}{FULL_VERSION_SUFFIX}"),
            false => grease_version.to_owned(),
        },
    });
    let chromium = json!({ "brand": CHROMIUM_BRAND, "version": version });
    match seed % 2 {
        0 => [grease, chromium],
        _ => [chromium, grease],
    }
}

fn major(version: &str) -> &str {
    version.split('.').next().unwrap_or_default()
}

fn is_version(word: &str) -> bool {
    let parts: Vec<&str> = word.split('.').collect();
    parts.len() == VERSION_PARTS
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The version `executable --version` prints last, such as `156.0.8078.4` of
/// `Google Chrome for Testing 156.0.8078.4`.
#[cfg(not(windows))]
async fn installed_version(executable: &Path) -> Option<String> {
    let output = time::timeout(
        VERSION_WAIT,
        Command::new(executable)
            .arg(VERSION_QUERY)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let printed = String::from_utf8_lossy(&output.stdout);
    printed
        .split_whitespace()
        .rev()
        .find(|word| is_version(word))
        .map(str::to_owned)
}

/// `chrome.exe --version` prints nothing, but an installed Chrome keeps a directory named after
/// its version beside the executable, and Chrome for Testing a `<version>.manifest`.
#[cfg(windows)]
async fn installed_version(executable: &Path) -> Option<String> {
    fs::read_dir(executable.parent()?)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name.strip_suffix(MANIFEST_SUFFIX).unwrap_or(&name);
            is_version(version).then(|| version.to_owned())
        })
        .max_by_key(|version| version_key(version))
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::fs;
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use caudra_config::WebUserAgent;
    use serde_json::{Value, json};
    #[cfg(target_os = "linux")]
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{PLATFORM, USER_AGENT_FLAG, brands, is_version, launch_flag, page_override};

    #[cfg(target_os = "linux")]
    const EXECUTABLE_MODE: u32 = 0o755;
    const NOWHERE: &str = "/nowhere/chrome";
    const CUSTOM: &str = "Agent/1.0";
    const FULL_VERSION: &str = "156.0.8078.4";
    const HEADLESS_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/156.0.0.0 Safari/537.36";
    const WINDOWED_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";

    fn version(product: &str) -> Value {
        json!({ "product": format!("{product}/{FULL_VERSION}"), "userAgent": HEADLESS_AGENT })
    }

    fn named(brands: &Value) -> Vec<(&str, &str)> {
        brands
            .as_array()
            .unwrap()
            .iter()
            .map(|brand| {
                (
                    brand["brand"].as_str().unwrap(),
                    brand["version"].as_str().unwrap(),
                )
            })
            .collect()
    }

    #[test_case("HeadlessChrome" ; "headless_shell")]
    #[test_case("Chrome" ; "full_build")]
    fn auto_drops_headless_from_the_agent_and_sends_chromiums_hints(product: &str) {
        let sent = page_override(&WebUserAgent::Auto, &version(product));
        let metadata = &sent["userAgentMetadata"];

        assert_eq!(sent["userAgent"], WINDOWED_AGENT);
        assert_eq!(
            named(&metadata["brands"]),
            [("Not:A-Brand", "8"), ("Chromium", "156")]
        );
        assert_eq!(
            named(&metadata["fullVersionList"]),
            [("Not:A-Brand", "8.0.0.0"), ("Chromium", FULL_VERSION)]
        );
        assert_eq!(metadata["fullVersion"], FULL_VERSION);
        assert_eq!(metadata["platform"], PLATFORM);
        assert_eq!(metadata["mobile"], false);
    }

    #[test_case(156, "Not:A-Brand", "8", 0 ; "even_major_puts_the_made_up_brand_first")]
    #[test_case(157, "Not-A.Brand", "99", 1 ; "odd_major_puts_it_last")]
    fn the_made_up_brand_follows_chromiums_recipe(
        major: usize,
        brand: &str,
        version: &str,
        position: usize,
    ) {
        let listed = brands(major, &major.to_string(), false);

        assert_eq!(listed[position]["brand"], brand);
        assert_eq!(listed[position]["version"], version);
        assert_eq!(listed[1 - position]["brand"], "Chromium");
    }

    #[test]
    fn a_custom_agent_goes_as_written_without_hints() {
        let sent = page_override(&WebUserAgent::Custom(CUSTOM.to_owned()), &version("Chrome"));

        assert_eq!(sent, json!({ "userAgent": CUSTOM }));
    }

    #[test_case("156.0.8078.4", true ; "four_numbers")]
    #[test_case("156.0.8078", false ; "three_numbers")]
    #[test_case("156.0.x.4", false ; "a_word")]
    #[test_case("Chromium", false ; "a_name")]
    fn a_version_is_four_numbers(word: &str, expected: bool) {
        assert_eq!(is_version(word), expected);
    }

    #[tokio::test]
    async fn a_custom_agent_is_the_launch_flag_whatever_the_executable() {
        let flag = launch_flag(&WebUserAgent::Custom(CUSTOM.to_owned()), Path::new(NOWHERE)).await;

        assert_eq!(flag, Some(format!("{USER_AGENT_FLAG}{CUSTOM}")));
    }

    #[tokio::test]
    async fn auto_starts_without_the_flag_when_the_executable_names_no_version() {
        let flag = launch_flag(&WebUserAgent::Auto, Path::new(NOWHERE)).await;

        assert_eq!(flag, None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn auto_launches_with_the_windowed_agent_of_the_version_the_executable_prints() {
        let directory = TempDir::new().unwrap();
        let executable = directory.path().join("chrome");
        fs::write(
            &executable,
            format!("#!/bin/sh\necho 'Google Chrome for Testing {FULL_VERSION} '\n"),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(EXECUTABLE_MODE)).unwrap();

        let flag = launch_flag(&WebUserAgent::Auto, &executable).await;

        assert_eq!(flag, Some(format!("{USER_AGENT_FLAG}{WINDOWED_AGENT}")));
    }
}
