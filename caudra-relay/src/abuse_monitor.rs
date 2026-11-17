//! The issuer's watch for abuse at live device names: Google Web Risk lookups, urlscan.io
//! searches, and plaintext or CSV URL feeds. A strong sign suspends the device, unless too many
//! were suspended in the last hour; a weaker one waits for an operator's review. A urlscan.io
//! scan or a feed counts only at the address of a live device with a label it holds or held
//! within the last year, never at a bare name, a relay's host, or the zone itself.
//!
//! Web Risk is asked about bare names only, because the issuer keeps label hashes and never a
//! label. It matches a listing of the bare name or a zone above it, never one of a labelled
//! address, so labelled addresses reach the issuer through feeds and urlscan.io alone.

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use caudra_connect::{api::SuspensionReason, label::Label};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::time::interval;
use tracing::{info, warn};
use url::Url;

use crate::{
    authority::Authority,
    registry::{AbuseSource, DeviceRecord, Hit, RegistryError},
    unix_now,
};

pub const WEB_RISK_BASE: &str = "https://webrisk.googleapis.com/";
pub const URLSCAN_BASE: &str = "https://urlscan.io/";
const WEB_RISK_PATH: &str = "v1/uris:search";
const WEB_RISK_KEY_HEADER: &str = "X-Goog-Api-Key";
const URLSCAN_PATH: &str = "api/v1/search/";
const URLSCAN_KEY_HEADER: &str = "API-Key";
/// The date of the newest scan read, where the next search starts.
const URLSCAN_CURSOR: &str = "urlscan_cursor";
/// A search whose pages did not fit in one tick, which the next tick goes on with.
const URLSCAN_PROGRESS: &str = "urlscan_progress";
const WEB_RISK_THREATS: [&str; 3] = ["MALWARE", "SOCIAL_ENGINEERING", "UNWANTED_SOFTWARE"];
const PHISHING_THREAT: &str = "SOCIAL_ENGINEERING";
const PHISHING_TAG: &str = "phishing";
const MALWARE_TAG: &str = "malware";
const URL_SCHEME_SEPARATOR: &str = "://";
const FEED_SEPARATORS: [char; 5] = [',', ';', '"', '\'', '\t'];
const COMMENT: char = '#';
const NEWLINE: u8 = b'\n';
const SEARCH_AFTER_SEPARATOR: &str = ",";
/// How often the issuer looks for devices due a Web Risk lookup.
const WEB_RISK_TICK: Duration = Duration::from_secs(10 * 60);
/// Lookups per tick, which caps a day's lookups at 14,400 however many devices are live.
const WEB_RISK_BUDGET: usize = 100;
/// Lookups failing one after another that end a tick early, as when the service is down.
const WEB_RISK_MAX_FAILURES: u32 = 3;
const WEB_RISK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// A device's first lookups come this long after its first certificate.
const WEB_RISK_AFTER_ISSUANCE: [Duration; 2] = [
    Duration::from_secs(60 * 60),
    Duration::from_secs(24 * 60 * 60),
];
const URLSCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
const URLSCAN_PAGE_SIZE: &str = "100";
/// Result pages one tick reads; a longer search goes on at the next tick.
pub(crate) const URLSCAN_MAX_PAGES: usize = 10;
/// How far before the newest scan read the next search starts, for scans indexed late.
const URLSCAN_OVERLAP: Duration = Duration::from_secs(10 * 60);
const FEED_INTERVAL: Duration = Duration::from_secs(60 * 60);
const FEED_LIMITS: FeedLimits = FeedLimits {
    bytes: 32 * 1024 * 1024,
    line: 8 * 1024,
    entries: 1000,
};
/// How long any one call to an outside service may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum MonitorError {
    #[error("the request failed: {0}")]
    Http(reqwest::Error),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error("the URL does not build: {0}")]
    Url(#[from] url::ParseError),
    #[error("the API key is not a valid header value")]
    Key,
    #[error("the urlscan.io progress does not encode: {0}")]
    Progress(#[from] serde_json::Error),
}

/// Never shows the URL, which may carry an API key.
impl From<reqwest::Error> for MonitorError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

/// Which checks run, and where they reach their services.
#[derive(Debug, Clone)]
pub struct MonitorConfig {
    pub web_risk_key: Option<String>,
    pub urlscan_key: Option<String>,
    pub feeds: Vec<Url>,
    pub web_risk_base: Url,
    pub urlscan_base: Url,
}

impl MonitorConfig {
    pub fn new(
        web_risk_key: Option<String>,
        urlscan_key: Option<String>,
        feeds: Vec<Url>,
    ) -> Result<Self, url::ParseError> {
        Ok(Self {
            web_risk_key,
            urlscan_key,
            feeds,
            web_risk_base: Url::parse(WEB_RISK_BASE)?,
            urlscan_base: Url::parse(URLSCAN_BASE)?,
        })
    }
}

/// Where a urlscan.io search stands between ticks.
#[derive(Debug, Serialize, Deserialize)]
struct UrlscanProgress {
    /// The search finds scans after this date.
    since: u64,
    /// The newest scan date read so far, the cursor once the search ends.
    newest: u64,
    /// The `sort` of the last result read, after which the next page starts.
    after: Vec<Value>,
}

/// How much of a feed one tick reads.
#[derive(Debug)]
pub(crate) struct FeedLimits {
    pub bytes: usize,
    pub line: usize,
    /// URLs inside the device zone.
    pub entries: usize,
}

/// Why a feed was read only in part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeedCut {
    TooLarge,
    TooManyEntries,
}

/// Collects the URLs inside the device zone from a plaintext or CSV feed, a chunk at a time and
/// within its limits. Skips comments, lines over the limit, and anything else.
pub(crate) struct FeedReader {
    /// `.<device zone>`, which a listed host must end with.
    zone_suffix: String,
    limits: FeedLimits,
    read: usize,
    line: Vec<u8>,
    /// True while the line being read is over the limit, so is skipped.
    overlong: bool,
    listed: Vec<Url>,
}

impl FeedReader {
    pub(crate) fn new(device_zone: &str, limits: FeedLimits) -> Self {
        Self {
            zone_suffix: format!(".{device_zone}"),
            limits,
            read: 0,
            line: Vec::new(),
            overlong: false,
            listed: Vec::new(),
        }
    }

    /// Reads the next `chunk`, which it cuts short at a limit.
    pub(crate) fn read(&mut self, chunk: &[u8]) -> Result<(), FeedCut> {
        let room = self.limits.bytes - self.read;
        let within = &chunk[..chunk.len().min(room)];
        self.read += within.len();
        for piece in within.split_inclusive(|&byte| byte == NEWLINE) {
            let (text, ended) = match piece.strip_suffix(&[NEWLINE]) {
                Some(text) => (text, true),
                None => (piece, false),
            };
            self.overlong |= self.line.len() + text.len() > self.limits.line;
            if !self.overlong {
                self.line.extend_from_slice(text);
            }
            if ended {
                self.end_line();
                if self.listed.len() >= self.limits.entries {
                    return Err(FeedCut::TooManyEntries);
                }
            }
        }
        if within.len() < chunk.len() {
            self.overlong = true;
            return Err(FeedCut::TooLarge);
        }
        Ok(())
    }

    /// The URLs read, with those of a last line that has no newline.
    pub(crate) fn finish(mut self) -> Vec<Url> {
        self.end_line();
        self.listed
    }

    fn end_line(&mut self) {
        if !self.overlong
            && let Ok(line) = str::from_utf8(&self.line)
        {
            let room = self.limits.entries.saturating_sub(self.listed.len());
            let zone_suffix = &self.zone_suffix;
            let inside = listed_urls(line)
                .filter(|url| {
                    url.host_str()
                        .is_some_and(|host| host.trim_end_matches('.').ends_with(zone_suffix))
                })
                .take(room);
            self.listed.extend(inside);
        }
        self.line.clear();
        self.overlong = false;
    }
}

pub struct AbuseMonitor {
    authority: Arc<Authority>,
    config: MonitorConfig,
    http: reqwest::Client,
}

impl AbuseMonitor {
    pub fn new(authority: Arc<Authority>, config: MonitorConfig, http: reqwest::Client) -> Self {
        Self {
            authority,
            config,
            http,
        }
    }

    /// Runs every configured check on its schedule, each failure logged and retried at its next
    /// tick. Returns at once when no check is configured.
    pub async fn run(self) {
        let (web_risk_on, urlscan_on, feeds_on) = (
            self.config.web_risk_key.is_some(),
            self.config.urlscan_key.is_some(),
            !self.config.feeds.is_empty(),
        );
        info!(
            web_risk = web_risk_on,
            urlscan = urlscan_on,
            feeds = self.config.feeds.len(),
            "abuse checks"
        );
        if !(web_risk_on || urlscan_on || feeds_on) {
            return;
        }
        let mut web_risk = interval(WEB_RISK_TICK);
        let mut urlscan = interval(URLSCAN_INTERVAL);
        let mut feeds = interval(FEED_INTERVAL);
        loop {
            tokio::select! {
                _ = web_risk.tick(), if web_risk_on => {
                    if let Err(error) = self.check_web_risk(unix_now()).await {
                        warn!(%error, "the Web Risk check failed");
                    }
                }
                _ = urlscan.tick(), if urlscan_on => {
                    if let Err(error) = self.check_urlscan(unix_now(), URLSCAN_MAX_PAGES).await {
                        warn!(%error, "the urlscan.io check failed");
                    }
                }
                _ = feeds.tick(), if feeds_on => self.check_feeds().await,
            }
        }
    }

    /// Looks up the devices due at `now` with Web Risk, logging a failed lookup and going on
    /// with the next device, unless several fail in a row. Returns how many it looked up.
    pub(crate) async fn check_web_risk(&self, now: u64) -> Result<usize, MonitorError> {
        let Some(key) = &self.config.web_risk_key else {
            return Ok(0);
        };
        let key = sensitive(key)?;
        let registry = self.authority.registry();
        let due = registry
            .web_risk_due(
                now,
                WEB_RISK_EVERY.as_secs(),
                WEB_RISK_AFTER_ISSUANCE.map(|after| after.as_secs()),
                WEB_RISK_BUDGET,
            )
            .await?;
        let url = self.config.web_risk_base.join(WEB_RISK_PATH)?;
        let mut looked_up = 0;
        let mut failures = 0;
        for device in due {
            let host = self
                .authority
                .config()
                .device_host(&device.name, &device.location);
            let uri = format!("https://{host}/");
            let threats = match self.web_risk_lookup(&url, &key, &uri).await {
                Ok(threats) => threats,
                Err(error) => {
                    failures += 1;
                    warn!(device = device.id, failures, %error, "a Web Risk lookup failed");
                    if failures >= WEB_RISK_MAX_FAILURES {
                        return Err(error);
                    }
                    continue;
                }
            };
            failures = 0;
            registry.web_risk_checked(device.id.clone(), now).await?;
            looked_up += 1;
            if threats.is_empty() {
                continue;
            }
            let reason = match threats.contains(&PHISHING_THREAT) {
                true => SuspensionReason::Phishing,
                false => SuspensionReason::Malware,
            };
            self.report(Hit {
                device,
                source: AbuseSource::WebRisk,
                detail: format!("{uri} {}", threats.join(" ")),
                reason,
                suspend: true,
                reference: None,
            })
            .await?;
        }
        Ok(looked_up)
    }

    async fn web_risk_lookup(
        &self,
        url: &Url,
        key: &HeaderValue,
        uri: &str,
    ) -> Result<Vec<&'static str>, MonitorError> {
        let mut lookup = url.clone();
        lookup
            .query_pairs_mut()
            .extend_pairs(WEB_RISK_THREATS.map(|threat| ("threatTypes", threat)))
            .append_pair("uri", uri);
        let answer: Value = self
            .http
            .get(lookup)
            .header(WEB_RISK_KEY_HEADER, key.clone())
            .timeout(CALL_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(web_risk_threats(&answer))
    }

    /// Searches urlscan.io for scans of device names since the newest scan the last search
    /// read, at most `max_pages` result pages, going on with an unfinished search first. A
    /// scan with a malicious verdict suspends its device; one tagged phishing or malware asks
    /// for review. Returns how many scans it read.
    pub(crate) async fn check_urlscan(
        &self,
        now: u64,
        max_pages: usize,
    ) -> Result<usize, MonitorError> {
        let Some(key) = &self.config.urlscan_key else {
            return Ok(0);
        };
        let key = sensitive(key)?;
        let registry = self.authority.registry();
        let unfinished = registry
            .abuse_state(URLSCAN_PROGRESS)
            .await?
            .and_then(|progress| serde_json::from_str(&progress).ok());
        let mut progress = match unfinished {
            Some(progress) => progress,
            None => {
                let cursor = registry
                    .abuse_state(URLSCAN_CURSOR)
                    .await?
                    .and_then(|cursor| cursor.parse().ok())
                    .unwrap_or_else(|| now.saturating_sub(URLSCAN_INTERVAL.as_secs()));
                UrlscanProgress {
                    since: cursor.saturating_sub(URLSCAN_OVERLAP.as_secs()),
                    newest: cursor,
                    after: Vec::new(),
                }
            }
        };
        let mut read = 0;
        for _ in 0..max_pages {
            let page = self.urlscan_page(&key, &progress).await?;
            let results = page
                .get("results")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for result in results {
                self.consider_scan(result).await?;
                if let Some(date) = scan_date(result) {
                    progress.newest = progress.newest.max(date.min(now));
                }
            }
            read += results.len();
            let more = page
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or_default();
            match results.last().and_then(|last| last.get("sort")) {
                Some(Value::Array(sort)) if more => progress.after.clone_from(sort),
                _ => {
                    registry
                        .set_abuse_state(URLSCAN_CURSOR, progress.newest.to_string())
                        .await?;
                    registry.clear_abuse_state(URLSCAN_PROGRESS).await?;
                    return Ok(read);
                }
            }
        }
        registry
            .set_abuse_state(URLSCAN_PROGRESS, serde_json::to_string(&progress)?)
            .await?;
        Ok(read)
    }

    async fn urlscan_page(
        &self,
        key: &HeaderValue,
        progress: &UrlscanProgress,
    ) -> Result<Value, MonitorError> {
        let since =
            humantime::format_rfc3339_seconds(UNIX_EPOCH + Duration::from_secs(progress.since))
                .to_string()
                .replace(':', "\\:");
        let query = format!(
            "page.domain:*.{} AND date:>{since}",
            self.authority.config().device_zone
        );
        let mut search = self.config.urlscan_base.join(URLSCAN_PATH)?;
        {
            let mut pairs = search.query_pairs_mut();
            pairs
                .append_pair("q", &query)
                .append_pair("size", URLSCAN_PAGE_SIZE);
            if !progress.after.is_empty() {
                pairs.append_pair("search_after", &search_after(&progress.after));
            }
        }
        Ok(self
            .http
            .get(search)
            .header(URLSCAN_KEY_HEADER, key.clone())
            .timeout(CALL_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// Reports the scan `result` when it shows abuse at a live device, once per scan.
    async fn consider_scan(&self, result: &Value) -> Result<(), MonitorError> {
        let Some(host) = result.pointer("/page/domain").and_then(Value::as_str) else {
            return Ok(());
        };
        let malicious = result
            .pointer("/verdicts/overall/malicious")
            .and_then(Value::as_bool)
            .unwrap_or_default();
        let tags = tags(result);
        let reason = if tags.contains(PHISHING_TAG) {
            SuspensionReason::Phishing
        } else if tags.contains(MALWARE_TAG) {
            SuspensionReason::Malware
        } else {
            SuspensionReason::Other
        };
        if !malicious && reason == SuspensionReason::Other {
            return Ok(());
        }
        let Some(device) = self.live_device(host).await? else {
            return Ok(());
        };
        let detail = ["/result", "/task/url"]
            .iter()
            .find_map(|pointer| result.pointer(pointer).and_then(Value::as_str))
            .unwrap_or(host)
            .to_owned();
        self.report(Hit {
            device,
            source: AbuseSource::Urlscan,
            detail,
            reason,
            suspend: malicious,
            reference: result.get("_id").and_then(Value::as_str).map(str::to_owned),
        })
        .await
    }

    /// Fetches every feed and suspends each live device a listed URL names.
    pub(crate) async fn check_feeds(&self) {
        for feed in &self.config.feeds {
            let source = feed.host_str().unwrap_or_default();
            if let Err(error) = self.check_feed(feed).await {
                warn!(feed = source, %error, "the abuse feed check failed");
            }
        }
    }

    async fn check_feed(&self, feed: &Url) -> Result<(), MonitorError> {
        let source = feed.host_str().unwrap_or_default();
        let mut response = self
            .http
            .get(feed.clone())
            .timeout(CALL_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        let mut reader = FeedReader::new(&self.authority.config().device_zone, FEED_LIMITS);
        while let Some(chunk) = response.chunk().await? {
            if let Err(cut) = reader.read(&chunk) {
                warn!(
                    feed = source,
                    ?cut,
                    max_bytes = FEED_LIMITS.bytes,
                    max_entries = FEED_LIMITS.entries,
                    "reading only the start of an abuse feed"
                );
                break;
            }
        }
        for listed in reader.finish() {
            let Some(host) = listed.host_str() else {
                continue;
            };
            let Some(device) = self.live_device(host).await? else {
                continue;
            };
            self.report(Hit {
                device,
                source: AbuseSource::Feed,
                detail: format!("{source}: {listed}"),
                reason: SuspensionReason::Report,
                suspend: true,
                reference: None,
            })
            .await?;
        }
        Ok(())
    }

    async fn report(&self, hit: Hit) -> Result<(), MonitorError> {
        self.authority.report(hit).await?;
        Ok(())
    }

    /// The live device whose address is `host`: `<label>.<name>.<device zone>`, or
    /// `<label>.<name>.<location>.<device zone>` of the device's own location, with the label
    /// the device holds or one it replaced within the last year, so changing its label after
    /// serving a page does not hide it from a report. A name without its label reaches no
    /// device, since the relay closes it, so a report of one names nobody, as does one with a
    /// made-up label.
    pub(crate) async fn live_device(
        &self,
        host: &str,
    ) -> Result<Option<DeviceRecord>, RegistryError> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let zone = &self.authority.config().device_zone;
        let Some((label, below)) = host
            .strip_suffix(zone.as_str())
            .and_then(|below| below.strip_suffix('.'))
            .and_then(|below| below.split_once('.'))
        else {
            return Ok(None);
        };
        let Ok(label) = Label::parse(label) else {
            return Ok(None);
        };
        let (name, location) = below.split_once('.').unwrap_or((below, ""));
        if name.is_empty() || location.contains('.') {
            return Ok(None);
        }
        let registry = self.authority.registry();
        let Some(device) = registry
            .find(name.to_owned())
            .await?
            .filter(|device| !device.revoked && device.name == name && device.location == location)
        else {
            return Ok(None);
        };
        let former = registry.former_label_hashes(device.id.clone()).await?;
        let held = device
            .label_hash
            .iter()
            .chain(&former)
            .fold(false, |held, hash| held | hash.matches(label.as_str()));
        Ok(held.then_some(device))
    }
}

fn sensitive(key: &str) -> Result<HeaderValue, MonitorError> {
    let mut value = HeaderValue::from_str(key).map_err(|_| MonitorError::Key)?;
    value.set_sensitive(true);
    Ok(value)
}

/// The threat types Web Risk lists for a URI among those asked for. None for a clean URI, whose
/// answer has no threat, a null one, or one without types.
fn web_risk_threats(answer: &Value) -> Vec<&'static str> {
    let listed: Vec<&str> = answer
        .pointer("/threat/threatTypes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    WEB_RISK_THREATS
        .into_iter()
        .filter(|threat| listed.contains(threat))
        .collect()
}

/// When urlscan.io scanned the page of `result`, in seconds since the epoch.
fn scan_date(result: &Value) -> Option<u64> {
    let time = result.pointer("/task/time").and_then(Value::as_str)?;
    let at = humantime::parse_rfc3339_weak(time).ok()?;
    Some(at.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// The `search_after` parameter that continues a search after the result sorted as `sort`.
fn search_after(sort: &[Value]) -> String {
    sort.iter()
        .map(|value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(SEARCH_AFTER_SEPARATOR)
}

/// Every tag a urlscan.io result carries, lower case.
fn tags(result: &Value) -> BTreeSet<String> {
    ["/task/tags", "/tags", "/usertags", "/labels"]
        .iter()
        .filter_map(|pointer| result.pointer(pointer).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The URLs on one line of a plaintext or CSV feed, none on a comment.
fn listed_urls(line: &str) -> impl Iterator<Item = Url> {
    let line = line.trim();
    let listed = match line.starts_with(COMMENT) {
        true => "",
        false => line,
    };
    listed
        .split(FEED_SEPARATORS)
        .map(str::trim)
        .filter(|field| field.contains(URL_SCHEME_SEPARATOR))
        .filter_map(|field| Url::parse(field).ok())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        FeedCut, FeedLimits, FeedReader, listed_urls, scan_date, search_after, web_risk_threats,
    };

    const ZONE: &str = "d.caudra.test";
    const DEVICE_URL: &str = "https://quiet-otter.d.caudra.test/login";
    const OTHER_DEVICE_URL: &str = "https://bold-heron.eu.d.caudra.test/";
    const FOREIGN_URL: &str = "https://phish.example.com/";
    const LIMITS: FeedLimits = FeedLimits {
        bytes: 1024,
        line: 128,
        entries: 10,
    };
    const SCAN_TIME: &str = "2024-11-13T22:13:20.123Z";
    const SCAN_SECS: u64 = 1_731_536_000;

    fn urls(line: &str) -> Vec<String> {
        listed_urls(line).map(String::from).collect()
    }

    #[test_case("https://a.test/x", &["https://a.test/x"] ; "plain_url")]
    #[test_case("  https://a.test/x  ", &["https://a.test/x"] ; "padded_url")]
    #[test_case("# https://a.test/x", &[] ; "comment")]
    #[test_case("", &[] ; "empty_line")]
    #[test_case("1,\"https://a.test/x\",online,phishing", &["https://a.test/x"] ; "csv_row")]
    #[test_case("https://a.test/x;https://b.test/y", &["https://a.test/x", "https://b.test/y"] ; "two_urls")]
    #[test_case("a.test/x", &[] ; "no_scheme")]
    #[test_case("https://", &[] ; "unparseable")]
    fn a_feed_line_lists_its_urls(line: &str, expected: &[&str]) {
        assert_eq!(urls(line), expected);
    }

    fn read_all(feed: &str, limits: FeedLimits) -> (Option<FeedCut>, Vec<String>) {
        let mut reader = FeedReader::new(ZONE, limits);
        let cut = feed
            .as_bytes()
            .chunks(7)
            .find_map(|chunk| reader.read(chunk).err());
        let listed = reader.finish().into_iter().map(String::from).collect();
        (cut, listed)
    }

    #[test]
    fn a_feed_read_in_chunks_keeps_only_device_zone_urls() {
        let feed = format!("# list\n{DEVICE_URL}\n{FOREIGN_URL}\n{OTHER_DEVICE_URL}");
        assert_eq!(
            read_all(&feed, LIMITS),
            (
                None,
                vec![DEVICE_URL.to_owned(), OTHER_DEVICE_URL.to_owned()]
            )
        );
    }

    #[test]
    fn a_feed_line_over_the_limit_is_skipped() {
        let long = format!("{DEVICE_URL}?{}", "x".repeat(LIMITS.line));
        let feed = format!("{long}\n{OTHER_DEVICE_URL}\n");
        assert_eq!(
            read_all(&feed, LIMITS),
            (None, vec![OTHER_DEVICE_URL.to_owned()])
        );
    }

    #[test]
    fn a_feed_over_the_byte_limit_is_read_only_up_to_it() {
        let filler = format!("{FOREIGN_URL}\n").repeat(LIMITS.bytes / FOREIGN_URL.len());
        let feed = format!("{DEVICE_URL}\n{filler}{OTHER_DEVICE_URL}\n");
        assert_eq!(
            read_all(&feed, LIMITS),
            (Some(FeedCut::TooLarge), vec![DEVICE_URL.to_owned()])
        );
    }

    #[test]
    fn a_feed_with_too_many_entries_is_cut_at_the_limit() {
        let feed = format!("{DEVICE_URL}\n").repeat(LIMITS.entries * 2);
        let (cut, listed) = read_all(&feed, LIMITS);
        assert_eq!(cut, Some(FeedCut::TooManyEntries));
        assert_eq!(listed.len(), LIMITS.entries);
    }

    #[test_case(json!({}), &[] ; "clean")]
    #[test_case(json!({"threat": null}), &[] ; "null_threat")]
    #[test_case(json!({"threat": {}}), &[] ; "threat_without_types")]
    #[test_case(json!({"threat": {"threatTypes": ["THREAT_TYPE_UNSPECIFIED"]}}), &[] ; "unrequested_type")]
    #[test_case(
        json!({"threat": {"threatTypes": ["SOCIAL_ENGINEERING", "MALWARE"], "expireTime": "2030-01-01T00:00:00Z"}}),
        &["MALWARE", "SOCIAL_ENGINEERING"] ;
        "listed"
    )]
    fn web_risk_hits_only_on_a_requested_threat_type(answer: Value, expected: &[&str]) {
        assert_eq!(web_risk_threats(&answer), expected);
    }

    #[test_case(json!({"task": {"time": SCAN_TIME}}), Some(SCAN_SECS) ; "fractional_utc")]
    #[test_case(json!({"task": {"time": "yesterday"}}), None ; "unparseable")]
    #[test_case(json!({"task": {}}), None ; "missing")]
    fn a_scan_is_dated_by_its_task(result: Value, expected: Option<u64>) {
        assert_eq!(scan_date(&result), expected);
    }

    #[test]
    fn search_after_joins_the_sort_values() {
        assert_eq!(
            search_after(&[json!(1_731_536_000_123_u64), json!("scan-id")]),
            "1731536000123,scan-id"
        );
    }
}
