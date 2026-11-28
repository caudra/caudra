//! Cookie exports: a Netscape `cookies.txt`, and a JSON array in the CDP `Network.Cookie` shape
//! that browser extensions export, their `expirationDate`, `hostOnly` and `sameSite` spellings
//! included.

use serde::Deserialize;
use zeroize::Zeroizing;

use super::{Cookie, CookieError, Partition, SameSite};

const HTTP_ONLY_PREFIX: &str = "#HttpOnly_";
const COMMENT: char = '#';
const FIELDS: usize = 7;
const TRUE: &str = "TRUE";
const ROOT_PATH: &str = "/";
pub(crate) const TOO_FEW_FIELDS: &str = "a cookie line has 7 tab-separated fields";
pub(crate) const BAD_EXPIRY: &str = "the expiry is not a number of seconds";

/// The cookies of a Netscape `cookies.txt`: per line the domain, whether subdomains share the
/// cookie, the path, whether it is secure, its expiry in Unix seconds (0 for a session cookie),
/// its name and its value, tab-separated. `#HttpOnly_` before the domain marks an HTTP-only
/// cookie, and any other line starting with `#` is a comment.
pub(super) fn netscape(text: &str) -> Result<Vec<Cookie>, CookieError> {
    let mut cookies = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        let (http_only, line) = match line.strip_prefix(HTTP_ONLY_PREFIX) {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        if line.trim().is_empty() || (!http_only && line.starts_with(COMMENT)) {
            continue;
        }
        let failed = |reason| CookieError::Netscape {
            line: index + 1,
            reason,
        };
        let fields: Vec<&str> = line.splitn(FIELDS, '\t').collect();
        let [domain, subdomains, path, secure, expires, name, value] = fields[..] else {
            return Err(failed(TOO_FEW_FIELDS));
        };
        let expires: i64 = expires.trim().parse().map_err(|_| failed(BAD_EXPIRY))?;
        let (host, host_only) = Cookie::host_of(domain, subdomains != TRUE);
        cookies.push(Cookie {
            name: name.to_owned(),
            value: Zeroizing::new(value.to_owned()),
            host,
            host_only,
            path: path.to_owned(),
            secure: secure == TRUE,
            http_only,
            same_site: None,
            expires: (expires > 0).then_some(expires as f64),
            partition: None,
        });
    }
    Ok(cookies)
}

/// One cookie of a JSON export. Unknown fields, such as a CDP cookie's `size`, are ignored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exported {
    name: String,
    value: String,
    domain: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    secure: bool,
    #[serde(default)]
    http_only: bool,
    #[serde(default)]
    host_only: Option<bool>,
    #[serde(default)]
    session: bool,
    /// CDP's spelling, `-1` for a session cookie.
    #[serde(default)]
    expires: Option<f64>,
    /// Extensions' spelling.
    #[serde(default)]
    expiration_date: Option<f64>,
    #[serde(default)]
    same_site: Option<String>,
    #[serde(default)]
    partition_key: Option<PartitionKey>,
}

/// CDP's `CookiePartitionKey`, or the bare top-level site older versions wrote, which had no
/// cross-site ancestor bit.
#[derive(Deserialize)]
#[serde(untagged)]
enum PartitionKey {
    Site(String),
    #[serde(rename_all = "camelCase")]
    Key {
        top_level_site: String,
        #[serde(default)]
        has_cross_site_ancestor: bool,
    },
}

impl From<PartitionKey> for Partition {
    fn from(key: PartitionKey) -> Self {
        match key {
            PartitionKey::Site(top_level_site) => Self {
                top_level_site,
                cross_site_ancestor: false,
            },
            PartitionKey::Key {
                top_level_site,
                has_cross_site_ancestor,
            } => Self {
                top_level_site,
                cross_site_ancestor: has_cross_site_ancestor,
            },
        }
    }
}

/// The cookies of a JSON array of them. A parse error says where, never what it read.
pub(super) fn json(text: &str) -> Result<Vec<Cookie>, CookieError> {
    let exported: Vec<Exported> =
        serde_json::from_str(text).map_err(|error| CookieError::Json {
            line: error.line(),
            column: error.column(),
        })?;
    Ok(exported
        .into_iter()
        .map(|cookie| {
            let (host, host_only) =
                Cookie::host_of(&cookie.domain, cookie.host_only.unwrap_or(true));
            let expires = cookie
                .expires
                .or(cookie.expiration_date)
                .filter(|expires| !cookie.session && *expires > 0.0);
            Cookie {
                name: cookie.name,
                value: Zeroizing::new(cookie.value),
                host,
                host_only,
                path: cookie.path.unwrap_or_else(|| ROOT_PATH.to_owned()),
                secure: cookie.secure,
                http_only: cookie.http_only,
                same_site: cookie.same_site.as_deref().and_then(same_site),
                expires,
                partition: cookie.partition_key.map(Partition::from),
            }
        })
        .collect())
}

/// CDP's `Strict`, `Lax` and `None`, or extensions' `strict`, `lax` and `no_restriction`.
/// `unspecified` leaves it to the browser.
fn same_site(spelled: &str) -> Option<SameSite> {
    match spelled.to_ascii_lowercase().as_str() {
        "strict" => Some(SameSite::Strict),
        "lax" => Some(SameSite::Lax),
        "none" | "no_restriction" => Some(SameSite::None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;
    use zeroize::Zeroizing;

    use super::{BAD_EXPIRY, TOO_FEW_FIELDS, json, netscape};
    use crate::cookies::{Cookie, CookieError, Partition, SameSite};

    const EXPIRES: f64 = 1_900_000_000.0;
    const TOP_LEVEL_SITE: &str = "https://example.org";

    fn partition(cross_site_ancestor: bool) -> Partition {
        Partition {
            top_level_site: TOP_LEVEL_SITE.to_owned(),
            cross_site_ancestor,
        }
    }

    fn cookie(name: &str, host: &str, host_only: bool) -> Cookie {
        Cookie {
            name: name.to_owned(),
            value: Zeroizing::new(format!("{name}-value")),
            host: host.to_owned(),
            host_only,
            path: "/".to_owned(),
            secure: false,
            http_only: false,
            same_site: None,
            expires: None,
            partition: None,
        }
    }

    #[test]
    fn a_cookies_txt_reads_comments_http_only_lines_and_tabs_in_values() {
        let text = "# Netscape HTTP Cookie File\r\n\
            \n\
            #HttpOnly_.Example.com\tTRUE\t/\tTRUE\t1900000000\tsid\tsid-value\r\n\
            app.example.com\tFALSE\t/\tFALSE\t0\tapp\tapp-value\twith\ttabs\n";

        let read = netscape(text).unwrap();

        assert_eq!(
            read,
            [
                Cookie {
                    secure: true,
                    http_only: true,
                    expires: Some(EXPIRES),
                    ..cookie("sid", "example.com", false)
                },
                Cookie {
                    value: Zeroizing::new("app-value\twith\ttabs".to_owned()),
                    ..cookie("app", "app.example.com", true)
                },
            ]
        );
    }

    #[test_case("example.com\tFALSE\t/\tFALSE\t0\tname", 1, TOO_FEW_FIELDS ; "a_short_line")]
    #[test_case("# comment\nexample.com\tFALSE\t/\tFALSE\tsoon\tname\tvalue", 2, BAD_EXPIRY ; "a_bad_expiry")]
    fn a_bad_cookies_txt_line_is_named_without_its_value(text: &str, at: usize, why: &str) {
        let refused = netscape(text).err();

        assert!(
            matches!(refused, Some(CookieError::Netscape { line, reason }) if line == at && reason == why)
        );
    }

    #[test]
    fn a_json_export_reads_cdp_and_extension_spellings() {
        let text = json!([
            { "name": "sid", "value": "sid-value", "domain": ".example.com", "path": "/", "expires": EXPIRES, "httpOnly": true, "secure": true, "sameSite": "Strict", "size": 12 },
            { "name": "app", "value": "app-value", "domain": "app.example.com", "expires": -1, "session": true },
            { "name": "ext", "value": "ext-value", "domain": "example.com", "hostOnly": false, "expirationDate": EXPIRES, "sameSite": "no_restriction" },
            { "name": "lax", "value": "lax-value", "domain": "example.com", "hostOnly": true, "sameSite": "unspecified" },
            { "name": "cut", "value": "cut-value", "domain": "example.com", "partitionKey": { "topLevelSite": TOP_LEVEL_SITE, "hasCrossSiteAncestor": true } },
            { "name": "old", "value": "old-value", "domain": "example.com", "partitionKey": TOP_LEVEL_SITE },
        ])
        .to_string();

        let read = json(&text).unwrap();

        assert_eq!(
            read,
            [
                Cookie {
                    secure: true,
                    http_only: true,
                    same_site: Some(SameSite::Strict),
                    expires: Some(EXPIRES),
                    ..cookie("sid", "example.com", false)
                },
                cookie("app", "app.example.com", true),
                Cookie {
                    same_site: Some(SameSite::None),
                    expires: Some(EXPIRES),
                    ..cookie("ext", "example.com", false)
                },
                cookie("lax", "example.com", true),
                Cookie {
                    partition: Some(partition(true)),
                    ..cookie("cut", "example.com", true)
                },
                Cookie {
                    partition: Some(partition(false)),
                    ..cookie("old", "example.com", true)
                },
            ]
        );
    }

    #[test]
    fn a_bad_json_export_says_where_but_not_what() {
        let text = r#"[{ "name": "sid", "value": 12345678 }]"#;

        let refused = json(text).err().map(|error| error.to_string());

        assert!(
            refused
                .as_deref()
                .is_some_and(|refused| !refused.contains("12345678")),
            "{refused:?}"
        );
    }
}
