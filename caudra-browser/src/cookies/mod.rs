//! Cookies the user imports into a profile: read from a Chrome-family profile's cookie store, a
//! Netscape `cookies.txt` or a JSON export, kept only for the domains the user named, and written
//! into the profile's own browser context. No value is ever logged or reported.

mod chrome;
mod files;

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::mem;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::BrowserError;
use crate::tabs::Browser;
use crate::wire::{CookieFormat, CookieReport, DomainCookies};

const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
const JSON_START: char = '[';
/// The largest `cookies.txt` or JSON export read.
const MAX_TEXT_BYTES: u64 = 64 << 20;
const SECURE_SCHEME: &str = "https";
const PLAIN_SCHEME: &str = "http";
pub const NO_DOMAINS: &str = "name at least one domain to import cookies for";
pub const NOT_A_DOMAIN: &str = "is not a domain";
pub const NOT_TEXT: &str = "is not a cookie store, a cookies.txt or a JSON export";
pub const TOO_LARGE: &str = "is larger than 64 MiB";
pub const NOT_A_FILE: &str = "is not a regular file";

/// Why no cookies were read.
#[derive(Debug, thiserror::Error)]
pub enum CookieError {
    #[error("{NO_DOMAINS}")]
    NoDomains,
    #[error("{0:?} {NOT_A_DOMAIN}")]
    Domain(String),
    #[error("could not read {}: {error}", .path.display())]
    Read { path: PathBuf, error: io::Error },
    #[error("{} holds no Cookies file of a Chrome-family profile", .0.display())]
    NoStore(PathBuf),
    #[error("{} {NOT_TEXT}", .0.display())]
    NotText(PathBuf),
    #[error("{} {TOO_LARGE}", .0.display())]
    TooLarge(PathBuf),
    #[error("{} {NOT_A_FILE}", .0.display())]
    NotFile(PathBuf),
    #[error("could not read the cookie store: {0}")]
    Store(#[from] rusqlite::Error),
    #[error("line {line} of the cookies.txt: {reason}")]
    Netscape { line: usize, reason: &'static str },
    /// Where the JSON went wrong, never what it held.
    #[error("not a JSON array of cookies: line {line}, column {column}")]
    Json { line: usize, column: usize },
    #[error("{0}")]
    Unsupported(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SameSite {
    Strict,
    Lax,
    None,
}

impl SameSite {
    fn cdp(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }
}

/// The top-level site a partitioned cookie is kept under, as CDP's `CookiePartitionKey` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Partition {
    /// Scheme and registrable domain, such as `https://example.com`.
    pub(crate) top_level_site: String,
    pub(crate) cross_site_ancestor: bool,
}

/// One cookie as a source holds it. Its `Debug` leaves the value out.
#[derive(PartialEq)]
pub(crate) struct Cookie {
    pub(crate) name: String,
    pub(crate) value: Zeroizing<String>,
    /// Lowercase, without a leading dot.
    pub(crate) host: String,
    /// Sent to `host` only, not to its subdomains.
    pub(crate) host_only: bool,
    pub(crate) path: String,
    pub(crate) secure: bool,
    pub(crate) http_only: bool,
    pub(crate) same_site: Option<SameSite>,
    /// Seconds since the Unix epoch, `None` for a session cookie.
    pub(crate) expires: Option<f64>,
    /// `None` for a cookie every site it is sent to shares.
    pub(crate) partition: Option<Partition>,
}

impl fmt::Debug for Cookie {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Cookie")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("host_only", &self.host_only)
            .field("path", &self.path)
            .field("expires", &self.expires)
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

impl Cookie {
    /// The cookie in a source's spelling of its domain: a leading dot, or a host-only flag,
    /// makes it a domain cookie.
    pub(crate) fn host_of(domain: &str, host_only: bool) -> (String, bool) {
        let host = domain.trim_start_matches('.').to_ascii_lowercase();
        (host, host_only && !domain.starts_with('.'))
    }

    fn expired(&self, now: f64) -> bool {
        self.expires.is_some_and(|expires| expires <= now)
    }

    /// `Storage.setCookies` parameters: a host-only cookie through a URL of its host, a domain
    /// cookie through its domain.
    fn cdp(&self) -> Value {
        let mut cookie = json!({
            "name": self.name,
            "value": self.value.as_str(),
            "path": self.path,
            "secure": self.secure,
            "httpOnly": self.http_only,
        });
        match self.host_only {
            true => {
                let scheme = if self.secure {
                    SECURE_SCHEME
                } else {
                    PLAIN_SCHEME
                };
                cookie["url"] = json!(format!("{scheme}://{}{}", self.host, self.path));
            }
            false => cookie["domain"] = json!(format!(".{}", self.host)),
        }
        if let Some(same_site) = self.same_site {
            cookie["sameSite"] = json!(same_site.cdp());
        }
        if let Some(expires) = self.expires {
            cookie["expires"] = json!(expires);
        }
        if let Some(partition) = &self.partition {
            cookie["partitionKey"] = json!({
                "topLevelSite": partition.top_level_site,
                "hasCrossSiteAncestor": partition.cross_site_ancestor,
            });
        }
        cookie
    }
}

/// Why a cookie a source holds was left out before it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Skip {
    Undecryptable,
    Unsupported,
}

/// One cookie of a source, read or left out, after the index of the domain asked for that it
/// falls under.
pub(crate) type Entry = (usize, Result<Cookie, Skip>);

/// What a source is: a Chrome-family cookie store, or the text of an export.
enum Source {
    Store(PathBuf),
    Text(Zeroizing<String>),
}

impl Source {
    fn of(path: &Path) -> Result<Self, CookieError> {
        let failed = |error| CookieError::Read {
            path: path.to_owned(),
            error,
        };
        if fs::metadata(path).map_err(failed)?.is_dir() {
            return chrome::store_in(path)
                .map(Self::Store)
                .ok_or_else(|| CookieError::NoStore(path.to_owned()));
        }
        let mut file = open_regular(path)?;
        let mut header = [0; SQLITE_HEADER.len()];
        if file.read_exact(&mut header).is_ok() && header == SQLITE_HEADER {
            return Ok(Self::Store(path.to_owned()));
        }
        let mut bytes = Zeroizing::new(Vec::new());
        file.rewind().map_err(failed)?;
        file.by_ref()
            .take(MAX_TEXT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        if bytes.len() as u64 > MAX_TEXT_BYTES {
            return Err(CookieError::TooLarge(path.to_owned()));
        }
        let text = String::from_utf8(mem::take(&mut *bytes)).map_err(|error| {
            drop(Zeroizing::new(error.into_bytes()));
            CookieError::NotText(path.to_owned())
        })?;
        Ok(Self::Text(Zeroizing::new(text)))
    }
}

/// `path` opened for reading if it is a regular file, or a symbolic link to one. A FIFO or a
/// device is refused before it is opened, and again once open in case it changed in between.
pub(crate) fn open_regular(path: &Path) -> Result<File, CookieError> {
    let failed = |error| CookieError::Read {
        path: path.to_owned(),
        error,
    };
    let regular = |metadata: fs::Metadata| {
        metadata
            .is_file()
            .then_some(())
            .ok_or_else(|| CookieError::NotFile(path.to_owned()))
    };
    regular(fs::metadata(path).map_err(failed)?)?;
    let file = File::open(path).map_err(failed)?;
    regular(file.metadata().map_err(failed)?)?;
    Ok(file)
}

/// The cookies a source holds for the domains asked for.
pub struct Cookies {
    format: CookieFormat,
    domains: Vec<String>,
    entries: Vec<Entry>,
    notes: Vec<String>,
}

/// `raw`, each lowercase without a leading dot and once, in the order given.
pub fn domains(raw: &[String]) -> Result<Vec<String>, CookieError> {
    let mut domains: Vec<String> = Vec::with_capacity(raw.len());
    for domain in raw {
        let trimmed = domain.trim();
        let normal = trimmed
            .strip_prefix('.')
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        let valid = !normal.is_empty()
            && normal.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
        if !valid {
            return Err(CookieError::Domain(domain.clone()));
        }
        if !domains.contains(&normal) {
            domains.push(normal);
        }
    }
    if domains.is_empty() {
        return Err(CookieError::NoDomains);
    }
    Ok(domains)
}

/// The domain in `domains` that `host` falls under, the longest when several do: itself, or one
/// it is a subdomain of.
fn owner(domains: &[String], host: &str) -> Option<usize> {
    domains
        .iter()
        .enumerate()
        .filter(|(_, domain)| {
            host == domain.as_str()
                || host
                    .strip_suffix(domain.as_str())
                    .is_some_and(|rest| rest.ends_with('.'))
        })
        .max_by_key(|(_, domain)| domain.len())
        .map(|(index, _)| index)
}

/// Now, in seconds since the Unix epoch.
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

impl Cookies {
    /// Reads the cookies `source` holds for `domains`, which [`domains`] made: a Chrome-family
    /// profile directory or its `Cookies` file, a `cookies.txt`, or a JSON export. A cookie whose
    /// nearest domain is one of `declined` stays out, though a domain taken holds it too. A cookie
    /// store is read from a copy, so the source is never touched. It blocks, and may ask the
    /// operating system's key store for the browser's key.
    pub fn read(
        source: &Path,
        domains: Vec<String>,
        declined: &[String],
    ) -> Result<Self, CookieError> {
        let asked: Vec<String> = domains.iter().chain(declined).cloned().collect();
        let wanted = |host: &str| owner(&asked, host).filter(|index| *index < domains.len());
        let (format, entries, notes) = match Source::of(source)? {
            Source::Store(store) => {
                let (entries, notes) = chrome::read(&store, wanted)?;
                (CookieFormat::Chrome, entries, notes)
            }
            Source::Text(text) => {
                let (format, cookies) = match text.trim_start().starts_with(JSON_START) {
                    true => (CookieFormat::Json, files::json(&text)?),
                    false => (CookieFormat::Netscape, files::netscape(&text)?),
                };
                let entries = cookies
                    .into_iter()
                    .filter_map(|cookie| Some((wanted(&cookie.host)?, Ok(cookie))))
                    .collect();
                (format, entries, Vec::new())
            }
        };
        Ok(Self {
            format,
            domains,
            entries,
            notes,
        })
    }

    /// What an import at `now` would bring in, per domain, writing nothing.
    pub fn preview(&self, now: f64) -> CookieReport {
        self.tally(now).0
    }

    /// Writes the cookies that have not expired by `now` into `browser`'s own context, a
    /// session cookie as a session cookie, and reports what it imported per domain.
    pub async fn import(self, browser: &Browser, now: f64) -> Result<CookieReport, BrowserError> {
        let (mut report, importing) = self.tally(now);
        for (domain, cookie) in importing {
            if let Err(error) = browser.set_cookie(cookie.cdp()).await {
                if browser.is_closed() {
                    return Err(error);
                }
                let counts = &mut report.domains[domain];
                counts.cookies -= 1;
                counts.refused += 1;
            }
        }
        Ok(report)
    }

    /// The counts per domain at `now`, and the cookies to import.
    fn tally(&self, now: f64) -> (CookieReport, Vec<(usize, &Cookie)>) {
        let mut domains: Vec<DomainCookies> = self
            .domains
            .iter()
            .map(|domain| DomainCookies {
                domain: domain.clone(),
                ..DomainCookies::default()
            })
            .collect();
        let mut importing = Vec::new();
        for (domain, read) in &self.entries {
            let counts = &mut domains[*domain];
            match read {
                Ok(cookie) if cookie.expired(now) => counts.expired += 1,
                Ok(cookie) => {
                    counts.cookies += 1;
                    importing.push((*domain, cookie));
                }
                Err(Skip::Undecryptable) => counts.undecryptable += 1,
                Err(Skip::Unsupported) => counts.unsupported += 1,
            }
        }
        let report = CookieReport {
            format: self.format,
            domains,
            notes: self.notes.clone(),
        };
        (report, importing)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::process::Command;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{CookieError, Cookies, NO_DOMAINS, NOT_A_DOMAIN, domains, owner};
    use crate::wire::{CookieFormat, DomainCookies};

    const NOW: f64 = 1_800_000_000.0;
    const COOKIES_TXT: &str = "cookies.txt";
    const EXPORT_JSON: &str = "cookies.json";
    const TOP_LEVEL_SITE: &str = "https://example.org";
    /// One cookie per host, one of them expired, one of them a session cookie.
    const NETSCAPE: &str = "# Netscape HTTP Cookie File\n\
        .example.com\tTRUE\t/\tTRUE\t1900000000\tsid\tsecret-one\n\
        app.example.com\tFALSE\t/\tFALSE\t0\tapp\tsecret-two\n\
        old.example.com\tFALSE\t/\tFALSE\t1700000000\told\tsecret-three\n\
        example.org\tFALSE\t/\tFALSE\t1900000000\tother\tsecret-four\n";

    fn names(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|domain| (*domain).to_owned()).collect()
    }

    #[test_case(&["Example.COM", ".example.com", "app.example.com"], &["example.com", "app.example.com"] ; "lowercase_without_a_dot_once_each")]
    #[test_case(&[" 127.0.0.1 "], &["127.0.0.1"] ; "an_address")]
    fn domains_are_normalized(raw: &[&str], expected: &[&str]) {
        assert_eq!(domains(&names(raw)).unwrap(), names(expected));
    }

    #[test]
    fn some_domain_is_required() {
        let refused = domains(&[]).err().map(|error| error.to_string());
        assert_eq!(refused, Some(NO_DOMAINS.to_owned()));
    }

    #[test]
    fn a_refused_domain_is_named() {
        let refused = domains(&names(&["a b"]))
            .err()
            .map(|error| error.to_string());
        assert_eq!(refused, Some(format!("\"a b\" {NOT_A_DOMAIN}")));
    }

    #[test_case("" ; "blank")]
    #[test_case("https://example.com" ; "a_url")]
    #[test_case("example..com" ; "an_empty_label")]
    #[test_case("exa mple.com" ; "a_space")]
    fn a_domain_is_only_a_host_name(raw: &str) {
        assert!(matches!(
            domains(&names(&[raw])),
            Err(CookieError::Domain(refused)) if refused == raw
        ));
    }

    #[test_case("example.com", Some(0) ; "itself")]
    #[test_case("app.example.com", Some(1) ; "the_longest_match")]
    #[test_case("deep.app.example.com", Some(1) ; "a_deeper_subdomain")]
    #[test_case("badexample.com", None ; "a_lookalike")]
    #[test_case("com", None ; "a_parent")]
    fn a_domain_takes_itself_and_its_subdomains(host: &str, expected: Option<usize>) {
        let domains = names(&["example.com", "app.example.com"]);
        assert_eq!(owner(&domains, host), expected);
    }

    #[test]
    fn a_cookies_txt_previews_counts_for_the_domains_asked_for_only() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(COOKIES_TXT);
        fs::write(&path, NETSCAPE).unwrap();

        let read = Cookies::read(&path, names(&["example.com", "example.net"]), &[]).unwrap();
        let report = read.preview(NOW);

        assert_eq!(report.format, CookieFormat::Netscape);
        assert_eq!(
            report.domains,
            [
                DomainCookies {
                    domain: "example.com".to_owned(),
                    cookies: 2,
                    expired: 1,
                    ..DomainCookies::default()
                },
                DomainCookies {
                    domain: "example.net".to_owned(),
                    ..DomainCookies::default()
                },
            ]
        );
        assert!(!serde_json::to_string(&report).unwrap().contains("secret"));
    }

    #[test]
    fn a_declined_subdomain_stays_out_of_the_domain_taken() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(COOKIES_TXT);
        fs::write(&path, NETSCAPE).unwrap();

        let read =
            Cookies::read(&path, names(&["example.com"]), &names(&["app.example.com"])).unwrap();
        let taken: Vec<&str> = read
            .entries
            .iter()
            .filter_map(|(_, read)| Some(read.as_ref().ok()?.name.as_str()))
            .collect();

        assert_eq!(taken, ["sid", "old"]);
    }

    #[test]
    fn a_json_export_is_told_apart_from_a_cookies_txt() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(EXPORT_JSON);
        let export = json!([{ "name": "sid", "value": "secret", "domain": ".example.com" }]);
        fs::write(&path, format!("\n  {export}")).unwrap();

        let report = Cookies::read(&path, names(&["example.com"]), &[])
            .unwrap()
            .preview(NOW);

        assert_eq!(
            (report.format, report.domains[0].cookies),
            (CookieFormat::Json, 1)
        );
    }

    #[test]
    fn a_cookies_debug_leaves_its_value_out() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(COOKIES_TXT);
        fs::write(&path, NETSCAPE).unwrap();

        let read = Cookies::read(&path, names(&["example.com"]), &[]).unwrap();
        let shown: Vec<String> = read
            .entries
            .iter()
            .map(|(_, read)| format!("{read:?}"))
            .collect();

        assert!(
            shown.iter().all(|shown| !shown.contains("secret")),
            "{shown:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_before_it_is_opened() {
        let directory = TempDir::new().unwrap();
        let fifo = directory.path().join(COOKIES_TXT);
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );

        let refused = Cookies::read(&fifo, names(&["example.com"]), &[]).err();

        assert!(
            matches!(refused, Some(CookieError::NotFile(_))),
            "{refused:?}"
        );
    }

    #[test]
    fn a_partitioned_cookie_keeps_its_partition_key() {
        let cookie = super::Cookie {
            name: "sid".to_owned(),
            value: "v".to_owned().into(),
            host: "app.example.com".to_owned(),
            host_only: true,
            path: "/".to_owned(),
            secure: true,
            http_only: false,
            same_site: None,
            expires: None,
            partition: Some(super::Partition {
                top_level_site: TOP_LEVEL_SITE.to_owned(),
                cross_site_ancestor: true,
            }),
        };

        assert_eq!(
            cookie.cdp()["partitionKey"],
            json!({ "topLevelSite": TOP_LEVEL_SITE, "hasCrossSiteAncestor": true })
        );
    }

    #[test_case(true, false, json!({ "name": "sid", "value": "v", "path": "/a", "secure": true, "httpOnly": false, "url": "https://app.example.com/a" }) ; "host_only_through_its_url")]
    #[test_case(false, true, json!({ "name": "sid", "value": "v", "path": "/a", "secure": false, "httpOnly": true, "domain": ".app.example.com", "sameSite": "Lax", "expires": 1.9e9 }) ; "a_domain_cookie_through_its_domain")]
    fn a_cookie_becomes_set_cookies_parameters(
        host_only: bool,
        persistent: bool,
        expected: serde_json::Value,
    ) {
        let cookie = super::Cookie {
            name: "sid".to_owned(),
            value: "v".to_owned().into(),
            host: "app.example.com".to_owned(),
            host_only,
            path: "/a".to_owned(),
            secure: host_only,
            http_only: persistent,
            same_site: persistent.then_some(super::SameSite::Lax),
            expires: persistent.then_some(1.9e9),
            partition: None,
        };

        assert_eq!(cookie.cdp(), expected);
    }
}
