use std::cmp::Ordering;
use std::collections::HashSet;
use std::env::{
    self,
    consts::{ARCH, OS},
};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use caudra_proxy::{ProxyEnv, user_agent};
use isahc::Request;
use isahc::config::{Configurable, VersionNegotiation};
use isahc::http::header::{AUTHORIZATION, USER_AGENT};
use isahc::http::{HeaderValue, StatusCode};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::{StorageError, atomic_write, paths, try_exclusive_state_lock};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const RELEASES_URL: &str = "https://api.github.com/repos/caudra/caudra/releases";
const DOWNLOAD_URL: &str = "https://github.com/caudra/caudra/releases/download";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const FAILURE_COOLDOWN: Duration = Duration::from_secs(60 * 60);
const PAGE_SIZE: usize = 100;
const MAX_PAGES: u32 = 10;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 4096;
const CACHE_SCHEMA: u32 = 2;
const CACHE_DIRECTORY: &str = "release-checks";
const LOCK_MODE: u32 = 0o600;
const CHECKSUM_ASSET: &str = "sha256sums.txt";
const UNIX_INSTALLER: &str = "install.sh";
const WINDOWS_INSTALLER: &str = "install.ps1";
const UPLOADED: &str = "uploaded";
const TOKEN_VARIABLES: [&str; 2] = ["GITHUB_TOKEN", "GH_TOKEN"];
const CURL_HEADERS_FROM_STDIN: &str = "@-";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Auto,
    Stable,
    Preview,
}

impl UpdateChannel {
    pub fn resolve(self) -> Result<Self, VersionError> {
        self.resolve_for(CURRENT)
    }

    fn resolve_for(self, current: &str) -> Result<Self, VersionError> {
        match self {
            Self::Auto => {
                let version = Version::parse(current)?;
                Ok(if version.pre.is_empty() {
                    Self::Stable
                } else {
                    Self::Preview
                })
            }
            channel => Ok(channel),
        }
    }
}

impl fmt::Display for UpdateChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::Stable => "stable",
            Self::Preview => "preview",
        })
    }
}

impl FromStr for UpdateChannel {
    type Err = VersionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "stable" => Ok(Self::Stable),
            "preview" => Ok(Self::Preview),
            _ => Err(VersionError::InvalidChannel(value.to_owned())),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: String,
}

impl Release {
    pub fn installer_url(&self, windows: bool) -> String {
        let installer = installer_name(windows);
        format!("{DOWNLOAD_URL}/{}/{installer}", self.tag)
    }
}

/// Whether a release lookup may answer from the shared cache. A fresh lookup
/// still takes the cache lock and refreshes the entry it bypassed, so later
/// cached lookups see what it found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    Cached,
    Fresh,
}

#[derive(Debug, thiserror::Error)]
pub enum VersionError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] isahc::Error),
    #[error("failed to build request: {0}")]
    Request(#[from] isahc::http::Error),
    #[error("failed to read response: {0}")]
    Io(#[from] io::Error),
    #[error("server returned HTTP {0}")]
    Status(u16),
    #[error(
        "GitHub refused the release check with HTTP {0}; its unauthenticated API quota may be used up. Set GITHUB_TOKEN or GH_TOKEN and retry"
    )]
    RateLimited(u16),
    #[error("{0} is not usable as a GitHub token")]
    InvalidToken(&'static str),
    #[error("invalid response: {0}")]
    InvalidResponse(&'static str),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid semantic version: {0}")]
    Semver(#[from] semver::Error),
    #[error("unknown update channel {0:?}; expected auto, stable, or preview")]
    InvalidChannel(String),
    #[error("updates are not supported for {os}/{arch}")]
    UnsupportedTarget {
        os: &'static str,
        arch: &'static str,
    },
    #[error("no published {channel} release is available for {target}")]
    NoEligibleRelease {
        channel: UpdateChannel,
        target: String,
    },
    #[error(
        "newest release {tag} lacks unique, uploaded, positive-size canonical assets for {target}"
    )]
    IncompleteRelease { tag: String, target: String },
    #[error("release discovery returned duplicate tag {0}; refusing an ambiguous result")]
    DuplicateTag(String),
    #[error("release discovery exceeded its pagination limit; refusing an incomplete result")]
    PaginationLimit,
    #[error("release discovery exceeded its time limit")]
    Deadline,
    #[error("response exceeds the {0}-byte limit")]
    ResponseTooLarge(usize),
    #[error("release cache failed: {0}")]
    Cache(#[from] StorageError),
    #[error("system clock is before the Unix epoch")]
    Clock,
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((Version::parse(latest), Version::parse(current)),
        (Ok(latest), Ok(current)) if latest.cmp_precedence(&current).is_gt())
}

pub fn current_target() -> Result<&'static str, VersionError> {
    target_for(OS, ARCH)
}

fn target_for(os: &'static str, arch: &'static str) -> Result<&'static str, VersionError> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64" | "aarch64") => Ok("x86_64-pc-windows-msvc"),
        _ => Err(VersionError::UnsupportedTarget { os, arch }),
    }
}

fn installer_name(windows: bool) -> &'static str {
    if windows {
        WINDOWS_INSTALLER
    } else {
        UNIX_INSTALLER
    }
}

fn tag_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v')?).ok()
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    state: Option<String>,
    size: Option<u64>,
    browser_download_url: Option<String>,
}

impl ApiRelease {
    fn eligible_version(&self, channel: &UpdateChannel) -> Option<Version> {
        let version = tag_version(&self.tag_name)?;
        if self.draft
            || self
                .published_at
                .as_deref()?
                .parse::<jiff::Timestamp>()
                .is_err()
            || self.prerelease == version.pre.is_empty()
            || (*channel == UpdateChannel::Stable && self.prerelease)
        {
            return None;
        }
        Some(version)
    }

    fn has_required_assets(&self, target: &str) -> bool {
        let windows = target.ends_with("-windows-msvc");
        let extension = if windows { "zip" } else { "tar.gz" };
        let archive = format!("caudra-{}-{target}.{extension}", self.tag_name);
        [archive.as_str(), CHECKSUM_ASSET, installer_name(windows)]
            .iter()
            .all(|name| {
                let mut matching = self.assets.iter().filter(|asset| asset.name == *name);
                let Some(asset) = matching.next() else {
                    return false;
                };
                matching.next().is_none()
                    && asset.state.as_deref() == Some(UPLOADED)
                    && asset.size.is_some_and(|size| size > 0)
                    && asset.browser_download_url.as_deref()
                        == Some(format!("{DOWNLOAD_URL}/{}/{name}", self.tag_name).as_str())
            })
    }
}

fn discover(
    channel: UpdateChannel,
    target: &str,
    mut fetch_page: impl FnMut(u32) -> Result<Vec<u8>, VersionError>,
) -> Result<Release, VersionError> {
    let mut best: Option<(Version, ApiRelease)> = None;
    let mut seen = HashSet::new();
    for page in 1..=MAX_PAGES {
        let bytes = fetch_page(page)?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(VersionError::ResponseTooLarge(MAX_RESPONSE_BYTES));
        }
        let releases: Vec<ApiRelease> = serde_json::from_slice(&bytes)?;
        if releases.len() > PAGE_SIZE {
            return Err(VersionError::InvalidResponse("too many releases in a page"));
        }
        let complete = releases.is_empty();
        for release in releases {
            if !seen.insert(release.tag_name.clone()) {
                return Err(VersionError::DuplicateTag(release.tag_name));
            }
            let Some(version) = release.eligible_version(&channel) else {
                continue;
            };
            if best.as_ref().is_none_or(|(selected, previous)| {
                match version.cmp_precedence(selected) {
                    Ordering::Greater => true,
                    Ordering::Equal => release.tag_name < previous.tag_name,
                    Ordering::Less => false,
                }
            }) {
                best = Some((version, release));
            }
        }
        if complete {
            let (version, release) = best.ok_or_else(|| VersionError::NoEligibleRelease {
                channel,
                target: target.to_owned(),
            })?;
            if !release.has_required_assets(target) {
                return Err(VersionError::IncompleteRelease {
                    tag: release.tag_name,
                    target: target.to_owned(),
                });
            }
            return Ok(Release {
                tag: release.tag_name,
                version: version.to_string(),
            });
        }
    }
    Err(VersionError::PaginationLimit)
}

fn remaining(started: Instant) -> Result<Duration, VersionError> {
    DISCOVERY_TIMEOUT
        .checked_sub(started.elapsed())
        .filter(|duration| !duration.is_zero())
        .ok_or(VersionError::Deadline)
}

fn read_bounded(reader: impl Read, limit: usize) -> Result<Vec<u8>, VersionError> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(VersionError::ResponseTooLarge(limit));
    }
    Ok(bytes)
}

/// The first of `GITHUB_TOKEN` and `GH_TOKEN` that is set and not empty, the
/// order the installers use. A token that cannot be sent fails the check
/// rather than silently going unauthenticated.
fn github_authorization(
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<Option<HeaderValue>, VersionError> {
    let Some((name, token)) = TOKEN_VARIABLES.into_iter().find_map(|name| {
        variable(name)
            .filter(|token| !token.is_empty())
            .map(|token| (name, token))
    }) else {
        return Ok(None);
    };
    let mut header = token
        .to_str()
        .and_then(|token| HeaderValue::from_str(&format!("Bearer {token}")).ok())
        .ok_or(VersionError::InvalidToken(name))?;
    header.set_sensitive(true);
    Ok(Some(header))
}

fn status_error(status: StatusCode, authorized: bool) -> VersionError {
    match status {
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS if !authorized => {
            VersionError::RateLimited(status.as_u16())
        }
        _ => VersionError::Status(status.as_u16()),
    }
}

fn fetch_page(
    client: &isahc::HttpClient,
    url: &str,
    timeout: Duration,
    authorization: Option<&HeaderValue>,
) -> Result<Vec<u8>, VersionError> {
    let mut request = Request::get(url)
        .header("Accept", "application/vnd.github+json")
        .header(USER_AGENT, user_agent())
        .timeout(timeout.min(REQUEST_TIMEOUT));
    if let Some(authorization) = authorization {
        request = request.header(AUTHORIZATION, authorization);
    }
    let response = client.send(request.body(())?)?;
    if !response.status().is_success() {
        return Err(status_error(response.status(), authorization.is_some()));
    }
    read_bounded(response.into_body(), MAX_RESPONSE_BYTES)
}

pub fn fetch_release(channel: UpdateChannel, proxies: &ProxyEnv) -> Result<Release, VersionError> {
    let channel = channel.resolve()?;
    let target = current_target()?;
    let authorization = github_authorization(|name| env::var_os(name))?;
    let started = Instant::now();
    let client = proxies
        .https_route()
        .apply(isahc::HttpClient::builder())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .version_negotiation(VersionNegotiation::http11())
        .build()?;
    let release = discover(channel, target, |page| {
        let url = format!("{RELEASES_URL}?per_page={PAGE_SIZE}&page={page}");
        let authorization = authorization.as_ref();
        fetch_page(&client, &url, remaining(started)?, authorization).or_else(|error| {
            if !matches!(error, VersionError::Http(_)) {
                return Err(error);
            }
            curl_fetch_bounded(
                &url,
                remaining(started)?.min(REQUEST_TIMEOUT),
                authorization,
                proxies,
            )
            .map_err(|_| error)
        })
    })?;
    remaining(started)?;
    Ok(release)
}

pub fn curl_fetch(url: &str, proxies: &ProxyEnv) -> io::Result<Vec<u8>> {
    curl_fetch_bounded(url, REQUEST_TIMEOUT, None, proxies)
}

/// An authorized command reads its header from stdin, so the token never
/// appears in the process list.
fn curl_command(url: &str, timeout: Duration, authorized: bool, proxies: &ProxyEnv) -> Command {
    let mut command = Command::new("curl");
    proxies.configure_command(&mut command);
    command
        .args([
            "--disable",
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
        ])
        .args(["--max-redirs", "3", "-A", user_agent()])
        .args(["-H", "Accept: application/vnd.github+json"])
        .arg("--connect-timeout")
        .arg(CONNECT_TIMEOUT.min(timeout).as_secs_f64().to_string())
        .arg("--max-time")
        .arg(timeout.as_secs_f64().to_string())
        .arg("--max-filesize")
        .arg(MAX_RESPONSE_BYTES.to_string())
        .arg("--url")
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if authorized {
        command
            .args(["-H", CURL_HEADERS_FROM_STDIN])
            .stdin(Stdio::piped());
    }
    command
}

fn send_authorization(stdin: Option<ChildStdin>, authorization: &HeaderValue) -> io::Result<()> {
    let mut stdin = stdin.ok_or_else(|| io::Error::other("curl stdin is unavailable"))?;
    stdin.write_all(format!("{AUTHORIZATION}: ").as_bytes())?;
    stdin.write_all(authorization.as_bytes())?;
    stdin.write_all(b"\n")
}

fn curl_fetch_bounded(
    url: &str,
    timeout: Duration,
    authorization: Option<&HeaderValue>,
    proxies: &ProxyEnv,
) -> io::Result<Vec<u8>> {
    let mut child = curl_command(url, timeout, authorization.is_some(), proxies).spawn()?;
    let result = authorization
        .map_or(Ok(()), |authorization| {
            send_authorization(child.stdin.take(), authorization)
        })
        .and_then(|()| match child.stdout.take() {
            Some(stdout) => read_bounded(stdout, MAX_RESPONSE_BYTES).map_err(io::Error::other),
            None => Err(io::Error::other("curl stdout is unavailable")),
        });
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let bytes = result?;
    if !status.success() {
        return Err(io::Error::other(format!("curl failed with {status}")));
    }
    Ok(bytes)
}

#[derive(Deserialize, Serialize)]
struct CacheEntry {
    schema: u32,
    channel: UpdateChannel,
    target: String,
    checked_at: u64,
    release: Option<Release>,
}

impl CacheEntry {
    fn usable(&self, channel: &UpdateChannel, target: &str, now: u64) -> bool {
        if self.schema != CACHE_SCHEMA || self.channel != *channel || self.target != target {
            return false;
        }
        let Some(age) = now.checked_sub(self.checked_at) else {
            return false;
        };
        let ttl = if let Some(release) = &self.release {
            let Some(version) = tag_version(&release.tag) else {
                return false;
            };
            if version.to_string() != release.version
                || (*channel == UpdateChannel::Stable && !version.pre.is_empty())
            {
                return false;
            }
            CACHE_TTL
        } else {
            FAILURE_COOLDOWN
        };
        age < ttl.as_secs()
    }
}

pub fn fetch_release_cached(
    channel: UpdateChannel,
    lookup: Lookup,
    proxies: &ProxyEnv,
) -> Result<Option<Release>, VersionError> {
    let channel = channel.resolve()?;
    let target = current_target()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| VersionError::Clock)?
        .as_secs();
    cached_at(
        &paths::cache_dir()?.join(CACHE_DIRECTORY),
        channel,
        target,
        now,
        lookup,
        || fetch_release(channel, proxies),
    )
}

/// `Ok(None)` means another process holds the lock and is already looking,
/// never that the installed version is current. A fresh lookup that fails
/// leaves the entry it bypassed in place, so a transient error cannot replace
/// a good answer with an hour of silence.
fn cached_at(
    directory: &Path,
    channel: UpdateChannel,
    target: &str,
    now: u64,
    lookup: Lookup,
    fetch: impl FnOnce() -> Result<Release, VersionError>,
) -> Result<Option<Release>, VersionError> {
    fs::create_dir_all(directory)?;
    let key = format!("{channel}-{target}");
    let path = directory.join(format!("{key}.json"));
    let Some(_lock) = try_exclusive_state_lock(&directory.join(format!("{key}.lock")), LOCK_MODE)?
    else {
        return Ok(None);
    };
    if lookup == Lookup::Cached
        && let Some(entry) = File::open(&path)
            .ok()
            .and_then(|file| read_bounded(file, MAX_CACHE_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice::<CacheEntry>(&bytes).ok())
            .filter(|entry| entry.usable(&channel, target, now))
    {
        return Ok(entry.release);
    }
    let result = fetch();
    if lookup == Lookup::Fresh
        && let Err(error) = result
    {
        return Err(error);
    }
    let entry = CacheEntry {
        schema: CACHE_SCHEMA,
        channel,
        target: target.to_owned(),
        checked_at: now,
        release: result.as_ref().ok().cloned(),
    };
    let write = atomic_write(&path, &serde_json::to_vec(&entry)?);
    match result {
        Ok(release) => {
            write?;
            Ok(Some(release))
        }
        Err(error) => {
            if let Err(cache_error) = write {
                tracing::debug!(error = %cache_error, "could not cache failed release check");
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::thread;
    use std::time::Instant;

    use caudra_proxy::{ProxyEnv, user_agent};
    use isahc::HttpClient;
    use isahc::config::Configurable;
    use isahc::http::HeaderValue;
    use serde_json::{Value, json};
    use tempfile::tempdir;
    use test_case::test_case;

    use super::{
        CACHE_SCHEMA, CACHE_TTL, CHECKSUM_ASSET, CURL_HEADERS_FROM_STDIN, CacheEntry,
        DISCOVERY_TIMEOUT, DOWNLOAD_URL, FAILURE_COOLDOWN, LOCK_MODE, Lookup, MAX_CACHE_BYTES,
        MAX_PAGES, MAX_RESPONSE_BYTES, PAGE_SIZE, RELEASES_URL, REQUEST_TIMEOUT, Release,
        UNIX_INSTALLER, UPLOADED, UpdateChannel, VersionError, WINDOWS_INSTALLER, cached_at,
        curl_command, discover, fetch_page, github_authorization, is_newer, read_bounded,
        remaining, tag_version, target_for,
    };
    use crate::try_exclusive_state_lock;

    const LINUX: &str = "x86_64-unknown-linux-musl";
    const WINDOWS: &str = "x86_64-pc-windows-msvc";
    const TAG: &str = "v1.2.0";
    const VERSION: &str = "1.2.0";
    const NEWER_TAG: &str = "v1.3.0";
    const NEWER_VERSION: &str = "1.3.0";
    const FRESH_READ_CACHE: &str = "a fresh lookup must ask GitHub rather than read the cache";
    const FRESH_NOT_SAVED: &str = "later cached lookups must see what a fresh lookup found";
    const FRESH_FAILURE_CLOBBERED: &str =
        "a failed fresh lookup must leave the cached success in place";
    const NOW: u64 = 1_800_000_000;
    const PUBLISHED: &str = "2026-01-01T00:00:00Z";
    const UNAVAILABLE: u16 = 503;
    const TOKEN: &str = "github-token";
    const FALLBACK_TOKEN: &str = "gh-token";
    const UNSENDABLE_TOKEN: &str = "github\ntoken";
    const FORBIDDEN: u16 = 403;
    const TOO_MANY_REQUESTS: u16 = 429;
    const OK: u16 = 200;
    const EMPTY_PAGE: &[u8] = b"[]";
    const REQUEST_END: &[u8] = b"\r\n\r\n";
    const AUTHORIZATION_HEADER: &str = "\r\nauthorization:";
    const USER_AGENT_HEADER: &str = "\r\nuser-agent:";
    const CURL_USER_AGENT_FLAG: &str = "-A";

    fn environment(variables: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let variables: Vec<(String, OsString)> = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
            .collect();
        move |name| {
            variables
                .iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
        }
    }

    fn bearer(token: &str) -> HeaderValue {
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap()
    }

    /// Serves one request with `status` and an empty release list, returning
    /// the lowercased request head it received.
    fn serve_once(
        status: u16,
        authorization: Option<&HeaderValue>,
    ) -> (Result<Vec<u8>, VersionError>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/releases", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0; 1];
            while !head.ends_with(REQUEST_END) && stream.read(&mut byte).unwrap() == 1 {
                head.push(byte[0]);
            }
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
                    )
                    .as_bytes(),
                )
                .unwrap();
            String::from_utf8(head).unwrap().to_lowercase()
        });
        let client = HttpClient::builder().proxy(None).build().unwrap();
        let result = fetch_page(&client, &url, REQUEST_TIMEOUT, authorization);
        (result, server.join().unwrap())
    }

    fn release() -> Release {
        Release {
            tag: TAG.to_owned(),
            version: VERSION.to_owned(),
        }
    }

    fn newer_release() -> Release {
        Release {
            tag: NEWER_TAG.to_owned(),
            version: NEWER_VERSION.to_owned(),
        }
    }

    fn fixture(tag: &str, target: &str) -> Value {
        let windows = target == WINDOWS;
        let extension = if windows { "zip" } else { "tar.gz" };
        let archive = format!("caudra-{tag}-{target}.{extension}");
        let assets: Vec<_> = [
            archive.as_str(),
            CHECKSUM_ASSET,
            if windows {
                WINDOWS_INSTALLER
            } else {
                UNIX_INSTALLER
            },
        ]
        .iter()
        .map(|name| {
            json!({
                "name": name, "state": UPLOADED, "size": 1,
                "browser_download_url": format!("{DOWNLOAD_URL}/{tag}/{name}"),
            })
        })
        .collect();
        json!({
            "tag_name": tag,
            "draft": false,
            "prerelease": tag_version(tag).is_some_and(|version| !version.pre.is_empty()),
            "published_at": PUBLISHED,
            "assets": assets,
        })
    }

    fn full_page(page: u32) -> Vec<Value> {
        (0..PAGE_SIZE)
            .map(|patch| fixture(&format!("v0.{page}.{patch}"), LINUX))
            .collect()
    }

    fn select(
        channel: UpdateChannel,
        target: &str,
        releases: &[Value],
    ) -> Result<Release, VersionError> {
        discover(channel, target, |page| {
            Ok(serde_json::to_vec(if page == 1 { releases } else { &[] }).unwrap())
        })
    }

    #[test_case("0.2.0", "0.1.0", true; "minor_bump")]
    #[test_case("1.0.0", "0.9.9", true; "major_bump")]
    #[test_case("0.1.1", "0.1.0", true; "patch_bump")]
    #[test_case("0.1.0", "0.1.0", false; "equal")]
    #[test_case("0.0.9", "0.1.0", false; "older")]
    #[test_case("garbage", "0.1.0", false; "invalid_latest")]
    #[test_case("1.0.0", "garbage", false; "invalid_current")]
    #[test_case("1.0.0-rc.2", "1.0.0-rc.1", true; "preview_bump")]
    #[test_case("1.0.0-rc.10", "1.0.0-rc.2", true; "numeric_prerelease")]
    #[test_case("1.0.0", "1.0.0-rc.1", true; "promotion")]
    #[test_case("1.0.0-rc.1", "1.0.0", false; "prerelease_older_than_stable")]
    #[test_case("1.0.0-rc.1", "0.9.0", true; "next_preview")]
    #[test_case("1.0.0+z", "1.0.0+a", false; "build_metadata_not_precedence")]
    #[test_case("1.0.0.1", "1.0.0", false; "extra_component")]
    #[test_case("01.0.0", "0.1.0", false; "leading_zero")]
    fn semantic_precedence(latest: &str, current: &str, expected: bool) {
        assert_eq!(is_newer(latest, current), expected);
    }

    #[test_case("auto", UpdateChannel::Auto)]
    #[test_case("stable", UpdateChannel::Stable)]
    #[test_case("preview", UpdateChannel::Preview)]
    fn channel_roundtrip(text: &str, expected: UpdateChannel) {
        assert_eq!(text.parse::<UpdateChannel>().unwrap(), expected);
        assert_eq!(expected.to_string(), text);
        assert_eq!(serde_json::to_value(expected).unwrap(), json!(text));
        assert_eq!(
            serde_json::from_value::<UpdateChannel>(json!(text)).unwrap(),
            expected
        );
    }

    #[test_case("nightly")]
    #[test_case("Stable")]
    #[test_case(" preview ")]
    fn invalid_channels(text: &str) {
        assert!(text.parse::<UpdateChannel>().is_err());
        assert!(serde_json::from_value::<UpdateChannel>(json!(text)).is_err());
    }

    #[test_case("1.0.0", UpdateChannel::Stable)]
    #[test_case("1.0.0+build", UpdateChannel::Stable)]
    #[test_case("1.0.0-rc.1", UpdateChannel::Preview)]
    fn auto_channel(current: &str, expected: UpdateChannel) {
        assert_eq!(
            UpdateChannel::default().resolve_for(current).unwrap(),
            expected
        );
        assert_eq!(
            UpdateChannel::Stable.resolve_for(current).unwrap(),
            UpdateChannel::Stable
        );
        assert_eq!(
            UpdateChannel::Preview.resolve_for(current).unwrap(),
            UpdateChannel::Preview
        );
    }

    #[test_case(UpdateChannel::Stable, "v1.10.0")]
    #[test_case(UpdateChannel::Preview, "v2.0.0-rc.10")]
    fn unordered_release_selection(channel: UpdateChannel, expected: &str) {
        let mut releases: Vec<_> = ["v1.9.0", "v2.0.0-rc.2", "v1.10.0", "v2.0.0-rc.10"]
            .iter()
            .map(|tag| fixture(tag, LINUX))
            .collect();
        assert_eq!(select(channel, LINUX, &releases).unwrap().tag, expected);
        releases.reverse();
        assert_eq!(select(channel, LINUX, &releases).unwrap().tag, expected);
    }

    #[test_case(UpdateChannel::Stable)]
    #[test_case(UpdateChannel::Preview)]
    fn stable_promotion_and_metadata_ties(channel: UpdateChannel) {
        let mut releases: Vec<_> = ["v1.2.0+z", "v1.2.0-rc.1", TAG, "v1.2.0+a"]
            .iter()
            .map(|tag| fixture(tag, LINUX))
            .collect();
        assert_eq!(select(channel, LINUX, &releases).unwrap(), release());
        releases.reverse();
        assert_eq!(select(channel, LINUX, &releases).unwrap(), release());
    }

    #[test_case("1.2.0")]
    #[test_case("V1.2.0")]
    #[test_case("v01.2.0")]
    #[test_case("v1.2")]
    #[test_case("v1.2.0.0")]
    #[test_case("v1.2.0-01")]
    #[test_case("v1.2.0/evil")]
    #[test_case("v1.2.0\n")]
    fn invalid_tags_are_ineligible(tag: &str) {
        assert!(matches!(
            select(UpdateChannel::Preview, LINUX, &[fixture(tag, LINUX)]),
            Err(VersionError::NoEligibleRelease { .. })
        ));
    }

    #[test_case("draft", json!(true))]
    #[test_case("published_at", Value::Null)]
    #[test_case("published_at", json!("invalid"))]
    #[test_case("prerelease", json!(true))]
    fn invalid_release_metadata(field: &str, value: Value) {
        let mut invalid = fixture(TAG, LINUX);
        invalid[field] = value;
        assert!(matches!(
            select(UpdateChannel::Preview, LINUX, &[invalid]),
            Err(VersionError::NoEligibleRelease { .. })
        ));
    }

    #[test_case(false)]
    #[test_case(true)]
    fn prerelease_marker_must_match_tag(stable_channel: bool) {
        let mut preview = fixture("v2.0.0-rc.1", LINUX);
        preview["prerelease"] = json!(false);
        let channel = if stable_channel {
            UpdateChannel::Stable
        } else {
            UpdateChannel::Preview
        };
        assert!(matches!(
            select(channel, LINUX, &[preview]),
            Err(VersionError::NoEligibleRelease { .. })
        ));
    }

    #[test_case(LINUX, 0; "unix_archive")]
    #[test_case(LINUX, 1; "unix_checksums")]
    #[test_case(LINUX, 2; "unix_installer")]
    #[test_case(WINDOWS, 0; "windows_archive")]
    #[test_case(WINDOWS, 1; "windows_checksums")]
    #[test_case(WINDOWS, 2; "windows_installer")]
    fn each_platform_asset_is_required(target: &str, missing: usize) {
        let mut incomplete = fixture(TAG, target);
        incomplete["assets"].as_array_mut().unwrap().remove(missing);
        assert!(matches!(
            select(UpdateChannel::Stable, target, &[incomplete]),
            Err(VersionError::IncompleteRelease { .. })
        ));
        assert_eq!(
            select(UpdateChannel::Stable, target, &[fixture(TAG, target)]).unwrap(),
            release()
        );
    }

    #[test_case(LINUX, WINDOWS)]
    #[test_case(WINDOWS, LINUX)]
    fn wrong_platform_assets_are_ineligible(target: &str, assets_target: &str) {
        assert!(matches!(
            select(
                UpdateChannel::Stable,
                target,
                &[fixture(TAG, assets_target)]
            ),
            Err(VersionError::IncompleteRelease { .. })
        ));
    }

    #[test_case("state", json!("new"); "upload_incomplete")]
    #[test_case("state", Value::Null; "missing_upload_state")]
    #[test_case("size", json!(0); "empty_asset")]
    #[test_case("size", Value::Null; "missing_size")]
    #[test_case("browser_download_url", Value::Null; "missing_url")]
    #[test_case("browser_download_url", json!("https://example.invalid/install.sh"); "untrusted_url")]
    #[test_case("browser_download_url", json!(format!("{DOWNLOAD_URL}/v0.1.0/install.sh")); "wrong_tag_url")]
    fn required_asset_metadata_is_validated(field: &str, value: Value) {
        for target in [LINUX, WINDOWS] {
            for index in 0..3 {
                let mut invalid = fixture(TAG, target);
                invalid["assets"][index][field] = value.clone();
                assert!(matches!(select(UpdateChannel::Stable, target, &[invalid]),
                    Err(VersionError::IncompleteRelease { tag, .. }) if tag == TAG));
            }
        }
    }

    #[test_case(json!("1"); "string_size")]
    #[test_case(json!(true); "boolean_size")]
    #[test_case(json!(-1); "negative_size")]
    #[test_case(json!(1.5); "fractional_size")]
    fn invalid_asset_size_types_fail_closed(size: Value) {
        let mut invalid = fixture(TAG, LINUX);
        invalid["assets"][0]["size"] = size;
        assert!(matches!(
            select(UpdateChannel::Stable, LINUX, &[invalid]),
            Err(VersionError::Json(_))
        ));
    }

    #[test_case(0; "archive")]
    #[test_case(1; "checksums")]
    #[test_case(2; "installer")]
    fn duplicate_required_assets_fail_closed(index: usize) {
        for target in [LINUX, WINDOWS] {
            let mut invalid = fixture(TAG, target);
            let duplicate = invalid["assets"][index].clone();
            invalid["assets"].as_array_mut().unwrap().push(duplicate);
            assert!(matches!(
                select(UpdateChannel::Stable, target, &[invalid]),
                Err(VersionError::IncompleteRelease { .. })
            ));
        }
    }

    #[test_case(UpdateChannel::Stable, "v2.0.0")]
    #[test_case(UpdateChannel::Preview, "v2.0.0-rc.1")]
    fn newest_incomplete_release_does_not_fall_back(channel: UpdateChannel, tag: &str) {
        let mut incomplete = fixture(tag, LINUX);
        incomplete["assets"] = json!([]);
        let mut releases = [fixture(TAG, LINUX), incomplete];
        for _ in 0..2 {
            let result = discover(channel, LINUX, |page| {
                let release = releases.get(page as usize - 1);
                Ok(serde_json::to_vec(&release.into_iter().collect::<Vec<_>>()).unwrap())
            });
            assert!(
                matches!(result, Err(VersionError::IncompleteRelease { tag: selected, .. }) if selected == tag)
            );
            releases.reverse();
        }
    }

    #[test]
    fn incomplete_older_or_other_channel_release_does_not_block_stable() {
        let mut older = fixture("v1.0.0", LINUX);
        let mut preview = fixture("v2.0.0-rc.1", LINUX);
        older["assets"] = json!([]);
        preview["assets"] = json!([]);
        assert_eq!(
            select(
                UpdateChannel::Stable,
                LINUX,
                &[older, preview, fixture(TAG, LINUX)]
            )
            .unwrap(),
            release()
        );
    }

    #[test_case(false; "same_page")]
    #[test_case(true; "across_short_pages")]
    fn duplicate_release_tags_fail_closed(across_pages: bool) {
        let result = discover(UpdateChannel::Stable, LINUX, |page| {
            let count = match (across_pages, page) {
                (true, 1 | 2) => 1,
                (false, 1) => 2,
                _ => 0,
            };
            Ok(serde_json::to_vec(&vec![fixture(TAG, LINUX); count]).unwrap())
        });
        assert!(matches!(result, Err(VersionError::DuplicateTag(tag)) if tag == TAG));
    }

    #[test]
    fn pagination_searches_every_page() {
        let first = full_page(1);
        let second = vec![fixture("v2.0.0", LINUX)];
        let mut pages = Vec::new();
        let selected = discover(UpdateChannel::Stable, LINUX, |page| {
            pages.push(page);
            Ok(serde_json::to_vec(match page {
                1 => first.as_slice(),
                2 => second.as_slice(),
                _ => &[],
            })
            .unwrap())
        })
        .unwrap();
        assert_eq!(pages, [1, 2, 3]);
        assert_eq!(selected.tag, "v2.0.0");
    }

    #[test]
    fn pagination_exhaustion_discards_partial_result() {
        let mut calls = 0;
        let result = discover(UpdateChannel::Stable, LINUX, |page| {
            calls += 1;
            Ok(serde_json::to_vec(&full_page(page)).unwrap())
        });
        assert!(matches!(result, Err(VersionError::PaginationLimit)));
        assert_eq!(calls, MAX_PAGES);
    }

    #[test_case(false; "transport_failure")]
    #[test_case(true; "invalid_json")]
    fn later_page_failure_discards_partial_result(invalid_json: bool) {
        let result = discover(UpdateChannel::Stable, LINUX, |page| {
            if page == 1 {
                Ok(serde_json::to_vec(&full_page(page)).unwrap())
            } else if invalid_json {
                Ok(b"{".to_vec())
            } else {
                Err(VersionError::Status(UNAVAILABLE))
            }
        });
        if invalid_json {
            assert!(matches!(result, Err(VersionError::Json(_))));
        } else {
            assert!(matches!(result, Err(VersionError::Status(UNAVAILABLE))));
        }
    }

    #[test]
    fn discovery_bounds_and_empty_results() {
        assert!(matches!(
            select(UpdateChannel::Stable, LINUX, &[]),
            Err(VersionError::NoEligibleRelease { .. })
        ));
        assert!(matches!(
            select(
                UpdateChannel::Stable,
                LINUX,
                &vec![fixture(TAG, LINUX); PAGE_SIZE + 1]
            ),
            Err(VersionError::InvalidResponse(_))
        ));
        assert!(matches!(
            discover(UpdateChannel::Stable, LINUX, |_| Ok(vec![
                b' ';
                MAX_RESPONSE_BYTES
                    + 1
            ])),
            Err(VersionError::ResponseTooLarge(MAX_RESPONSE_BYTES))
        ));
        assert!(matches!(
            remaining(Instant::now() - DISCOVERY_TIMEOUT),
            Err(VersionError::Deadline)
        ));
        let data = [b'x'; MAX_CACHE_BYTES + 1];
        assert!(matches!(
            read_bounded(data.as_slice(), MAX_CACHE_BYTES),
            Err(VersionError::ResponseTooLarge(MAX_CACHE_BYTES))
        ));
        assert_eq!(
            read_bounded(&data[..MAX_CACHE_BYTES], MAX_CACHE_BYTES)
                .unwrap()
                .len(),
            MAX_CACHE_BYTES
        );
    }

    #[test_case("linux", "x86_64", LINUX)]
    #[test_case("linux", "aarch64", "aarch64-unknown-linux-musl")]
    #[test_case("macos", "x86_64", "x86_64-apple-darwin")]
    #[test_case("macos", "aarch64", "aarch64-apple-darwin")]
    #[test_case("windows", "x86_64", WINDOWS)]
    #[test_case("windows", "aarch64", WINDOWS)]
    fn supported_targets(os: &'static str, arch: &'static str, expected: &str) {
        assert_eq!(target_for(os, arch).unwrap(), expected);
    }

    #[test_case("windows", "x86")]
    #[test_case("linux", "riscv64")]
    #[test_case("freebsd", "x86_64")]
    fn unsupported_targets(os: &'static str, arch: &'static str) {
        assert!(matches!(
            target_for(os, arch),
            Err(VersionError::UnsupportedTarget { .. })
        ));
    }

    #[test_case(false, UNIX_INSTALLER)]
    #[test_case(true, WINDOWS_INSTALLER)]
    fn pinned_installer_url(windows: bool, installer: &str) {
        assert_eq!(
            release().installer_url(windows),
            format!("{DOWNLOAD_URL}/{TAG}/{installer}")
        );
    }

    #[test]
    fn successful_cache_expires_without_sliding_ttl() {
        let directory = tempdir().unwrap();
        let calls = Cell::new(0);
        let fetch = || {
            calls.set(calls.get() + 1);
            Ok(release())
        };
        for now in [NOW, NOW + CACHE_TTL.as_secs() - 1] {
            assert_eq!(
                cached_at(
                    directory.path(),
                    UpdateChannel::Stable,
                    LINUX,
                    now,
                    Lookup::Cached,
                    fetch
                )
                .unwrap(),
                Some(release())
            );
        }
        assert_eq!(calls.get(), 1);
        cached_at(
            directory.path(),
            UpdateChannel::Stable,
            LINUX,
            NOW + CACHE_TTL.as_secs(),
            Lookup::Cached,
            fetch,
        )
        .unwrap();
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn failures_are_cooled_down_without_stale_success() {
        let directory = tempdir().unwrap();
        cached_at(
            directory.path(),
            UpdateChannel::Stable,
            LINUX,
            NOW,
            Lookup::Cached,
            || Ok(release()),
        )
        .unwrap();
        let expired = NOW + CACHE_TTL.as_secs();
        assert!(matches!(
            cached_at(
                directory.path(),
                UpdateChannel::Stable,
                LINUX,
                expired,
                Lookup::Cached,
                || Err(VersionError::Status(UNAVAILABLE))
            ),
            Err(VersionError::Status(UNAVAILABLE))
        ));
        let calls = Cell::new(0);
        let fetch = || {
            calls.set(calls.get() + 1);
            Ok(release())
        };
        let cached = cached_at(
            directory.path(),
            UpdateChannel::Stable,
            LINUX,
            expired + FAILURE_COOLDOWN.as_secs() - 1,
            Lookup::Cached,
            fetch,
        )
        .unwrap();
        assert_eq!(cached, None);
        assert_eq!(calls.get(), 0);
        cached_at(
            directory.path(),
            UpdateChannel::Stable,
            LINUX,
            expired + FAILURE_COOLDOWN.as_secs(),
            Lookup::Cached,
            fetch,
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn cache_keys_separate_channels_and_targets() {
        let directory = tempdir().unwrap();
        let calls = Cell::new(0);
        for (channel, target) in [
            (UpdateChannel::Stable, LINUX),
            (UpdateChannel::Preview, LINUX),
            (UpdateChannel::Stable, WINDOWS),
        ] {
            cached_at(
                directory.path(),
                channel,
                target,
                NOW,
                Lookup::Cached,
                || {
                    calls.set(calls.get() + 1);
                    Ok(release())
                },
            )
            .unwrap();
        }
        assert_eq!(calls.get(), 3);
    }

    #[test_case(b"{".to_vec(); "malformed")]
    #[test_case(vec![b' '; MAX_CACHE_BYTES + 1]; "oversized")]
    fn corrupt_cache_is_refetched(bytes: Vec<u8>) {
        let directory = tempdir().unwrap();
        let path = directory.path().join(format!("stable-{LINUX}.json"));
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            cached_at(
                directory.path(),
                UpdateChannel::Stable,
                LINUX,
                NOW,
                Lookup::Cached,
                || Ok(release())
            )
            .unwrap(),
            Some(release())
        );
        let entry: CacheEntry = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(entry.usable(&UpdateChannel::Stable, LINUX, NOW));
    }

    #[test_case("checked_at", json!(NOW + 1); "clock_rollback")]
    #[test_case("checked_at", json!(0); "clock_forward")]
    #[test_case("schema", json!(CACHE_SCHEMA + 1); "unknown_schema")]
    #[test_case("schema", json!(CACHE_SCHEMA - 1); "obsolete_asset_validation")]
    #[test_case("channel", json!("preview"); "wrong_channel")]
    #[test_case("target", json!(WINDOWS); "wrong_target")]
    #[test_case("release", json!({"tag": TAG, "version": "9.9.9"}); "version_mismatch")]
    #[test_case("release", json!({"tag": "v2.0.0-rc.1", "version": "2.0.0-rc.1"}); "preview_in_stable_cache")]
    fn invalid_cache_entries_are_refetched(field: &str, value: Value) {
        let directory = tempdir().unwrap();
        let mut entry = serde_json::to_value(CacheEntry {
            schema: CACHE_SCHEMA,
            channel: UpdateChannel::Stable,
            target: LINUX.to_owned(),
            checked_at: NOW,
            release: Some(release()),
        })
        .unwrap();
        entry[field] = value;
        fs::write(
            directory.path().join(format!("stable-{LINUX}.json")),
            serde_json::to_vec(&entry).unwrap(),
        )
        .unwrap();
        let calls = Cell::new(0);
        cached_at(
            directory.path(),
            UpdateChannel::Stable,
            LINUX,
            NOW,
            Lookup::Cached,
            || {
                calls.set(calls.get() + 1);
                Ok(release())
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
    }

    #[test_case(Lookup::Cached; "cached")]
    #[test_case(Lookup::Fresh; "fresh")]
    fn concurrent_cache_check_does_not_fetch_or_block(lookup: Lookup) {
        let directory = tempdir().unwrap();
        let lock_path = directory.path().join(format!("stable-{LINUX}.lock"));
        let lock = try_exclusive_state_lock(&lock_path, LOCK_MODE)
            .unwrap()
            .unwrap();
        let calls = Cell::new(0);
        let fetch = || {
            calls.set(calls.get() + 1);
            Ok(release())
        };
        assert_eq!(
            cached_at(
                directory.path(),
                UpdateChannel::Stable,
                LINUX,
                NOW,
                lookup,
                fetch
            )
            .unwrap(),
            None
        );
        assert_eq!(calls.get(), 0);
        drop(lock);
        assert_eq!(
            cached_at(
                directory.path(),
                UpdateChannel::Stable,
                LINUX,
                NOW,
                lookup,
                fetch
            )
            .unwrap(),
            Some(release())
        );
        assert_eq!(calls.get(), 1);
    }

    fn stable_lookup(
        directory: &Path,
        now: u64,
        lookup: Lookup,
        fetch: impl FnOnce() -> Result<Release, VersionError>,
    ) -> Result<Option<Release>, VersionError> {
        cached_at(directory, UpdateChannel::Stable, LINUX, now, lookup, fetch)
    }

    #[test]
    fn fresh_lookup_bypasses_and_refreshes_a_valid_cache() {
        let directory = tempdir().unwrap();
        stable_lookup(directory.path(), NOW, Lookup::Cached, || Ok(release())).unwrap();
        assert_eq!(
            stable_lookup(directory.path(), NOW + 1, Lookup::Fresh, || Ok(
                newer_release()
            ))
            .unwrap(),
            Some(newer_release()),
            "{FRESH_READ_CACHE}"
        );
        let calls = Cell::new(0);
        let cached = stable_lookup(directory.path(), NOW + 2, Lookup::Cached, || {
            calls.set(calls.get() + 1);
            Ok(release())
        })
        .unwrap();
        assert_eq!(cached, Some(newer_release()), "{FRESH_NOT_SAVED}");
        assert_eq!(calls.get(), 0, "{FRESH_NOT_SAVED}");
    }

    #[test]
    fn fresh_lookup_bypasses_a_failure_cooldown() {
        let directory = tempdir().unwrap();
        assert!(
            stable_lookup(directory.path(), NOW, Lookup::Cached, || Err(
                VersionError::Status(UNAVAILABLE)
            ))
            .is_err()
        );
        assert_eq!(
            stable_lookup(directory.path(), NOW + 1, Lookup::Fresh, || Ok(release())).unwrap(),
            Some(release()),
            "{FRESH_READ_CACHE}"
        );
    }

    #[test]
    fn failed_fresh_lookup_keeps_the_cached_success() {
        let directory = tempdir().unwrap();
        stable_lookup(directory.path(), NOW, Lookup::Cached, || Ok(release())).unwrap();
        assert!(matches!(
            stable_lookup(directory.path(), NOW + 1, Lookup::Fresh, || Err(
                VersionError::Status(UNAVAILABLE)
            )),
            Err(VersionError::Status(UNAVAILABLE))
        ));
        let calls = Cell::new(0);
        let cached = stable_lookup(directory.path(), NOW + 2, Lookup::Cached, || {
            calls.set(calls.get() + 1);
            Ok(newer_release())
        })
        .unwrap();
        assert_eq!(cached, Some(release()), "{FRESH_FAILURE_CLOBBERED}");
        assert_eq!(calls.get(), 0, "{FRESH_FAILURE_CLOBBERED}");
    }

    #[test_case(&[("GITHUB_TOKEN", TOKEN), ("GH_TOKEN", FALLBACK_TOKEN)], Some(TOKEN); "github_token_wins")]
    #[test_case(&[("GITHUB_TOKEN", ""), ("GH_TOKEN", FALLBACK_TOKEN)], Some(FALLBACK_TOKEN); "empty_github_token_falls_back")]
    #[test_case(&[("GH_TOKEN", FALLBACK_TOKEN)], Some(FALLBACK_TOKEN); "gh_token_alone")]
    #[test_case(&[("GITHUB_TOKEN", ""), ("GH_TOKEN", "")], None; "empty_is_unset")]
    #[test_case(&[], None; "unset")]
    fn token_lookup(variables: &[(&str, &str)], expected: Option<&str>) {
        let header = github_authorization(environment(variables)).unwrap();
        assert!(header.as_ref().is_none_or(HeaderValue::is_sensitive));
        assert_eq!(header, expected.map(bearer));
    }

    #[test_case(&[("GITHUB_TOKEN", UNSENDABLE_TOKEN), ("GH_TOKEN", FALLBACK_TOKEN)], "GITHUB_TOKEN"; "github_token")]
    #[test_case(&[("GH_TOKEN", UNSENDABLE_TOKEN)], "GH_TOKEN"; "gh_token")]
    fn unsendable_token_fails_instead_of_going_anonymous(
        variables: &[(&str, &str)],
        variable: &str,
    ) {
        assert!(matches!(
            github_authorization(environment(variables)),
            Err(VersionError::InvalidToken(name)) if name == variable
        ));
    }

    #[test_case(Some(TOKEN); "authorized")]
    #[test_case(None; "anonymous")]
    fn page_request_sends_the_token_only_when_set(token: Option<&str>) {
        let authorization = token.map(bearer);
        let (result, head) = serve_once(OK, authorization.as_ref());
        assert_eq!(result.unwrap(), EMPTY_PAGE);
        assert_eq!(head.contains(AUTHORIZATION_HEADER), token.is_some());
        if let Some(token) = token {
            assert!(head.contains(&format!("{AUTHORIZATION_HEADER} bearer {token}\r\n")));
        }
    }

    #[test]
    fn page_request_sends_caudras_user_agent() {
        let (_, head) = serve_once(OK, None);
        let expected = format!("{USER_AGENT_HEADER} {}\r\n", user_agent().to_lowercase());
        assert!(head.contains(&expected), "{head}");
    }

    #[test]
    fn curl_sends_caudras_user_agent() {
        let command = curl_command(RELEASES_URL, REQUEST_TIMEOUT, false, &ProxyEnv::direct());
        let sends = command
            .get_args()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair == [CURL_USER_AGENT_FLAG, user_agent()]);
        assert!(sends);
    }

    #[test_case(FORBIDDEN, false => matches Err(VersionError::RateLimited(FORBIDDEN)); "forbidden_anonymous")]
    #[test_case(TOO_MANY_REQUESTS, false => matches Err(VersionError::RateLimited(TOO_MANY_REQUESTS)); "too_many_anonymous")]
    #[test_case(FORBIDDEN, true => matches Err(VersionError::Status(FORBIDDEN)); "forbidden_authorized")]
    #[test_case(UNAVAILABLE, false => matches Err(VersionError::Status(UNAVAILABLE)); "unavailable_anonymous")]
    fn refusals_suggest_a_token_only_when_anonymous(
        status: u16,
        authorized: bool,
    ) -> Result<Vec<u8>, VersionError> {
        let authorization = authorized.then(|| bearer(TOKEN));
        serve_once(status, authorization.as_ref()).0
    }

    #[test_case(true; "authorized")]
    #[test_case(false; "anonymous")]
    fn curl_reads_headers_from_stdin_only_when_authorized(authorized: bool) {
        let command = curl_command(
            RELEASES_URL,
            REQUEST_TIMEOUT,
            authorized,
            &ProxyEnv::direct(),
        );
        let reads_stdin = command
            .get_args()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair == ["-H", CURL_HEADERS_FROM_STDIN]);
        assert_eq!(reads_stdin, authorized);
    }
}
