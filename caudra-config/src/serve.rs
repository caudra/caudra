use serde::Deserialize;
use thiserror::Error;
use url::{Host, Url};

use crate::{ConfigField, ConfigValue};

pub const ALLOWED_HOSTS_FIELD: &str = "allowed_hosts";
pub const ALLOWED_ORIGINS_FIELD: &str = "allowed_origins";
pub const SESSION_HOLDERS_FIELD: &str = "session_holders";
const HTTP_SCHEME: &str = "http";
const HTTPS_SCHEME: &str = "https";
const ROOT_PATH: &str = "/";
const NOT_HOST_CHARACTERS: [char; 5] = ['/', '@', '?', '#', ':'];
const WILDCARD: char = '*';
const IPV6_OPEN: char = '[';
const NOT_ONLY_HOST: &str = "has a scheme, port, path, or user name; write only the host name, such as \"box.tailnet.ts.net\"";
const HAS_WILDCARD: &str = "has a wildcard; name one host";
const NOT_HOST: &str = "is not a valid host name or IP address";
const NOT_ORIGIN: &str =
    "is not an http:// or https:// origin, such as \"https://box.tailnet.ts.net\"";
const NOT_ONLY_ORIGIN: &str =
    "has a path, query, fragment, or user name; write only the scheme, host, and port";

/// The `[serve]` table as written. Global-only, so a repository cannot open
/// the web server to other hosts or pages.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ServeFileConfig {
    pub allowed_hosts: Option<Vec<String>>,
    pub allowed_origins: Option<Vec<String>>,
    pub session_holders: Option<bool>,
}

impl ServeFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.allowed_hosts.is_some() {
            self.allowed_hosts = overlay.allowed_hosts;
        }
        if overlay.allowed_origins.is_some() {
            self.allowed_origins = overlay.allowed_origins;
        }
        if overlay.session_holders.is_some() {
            self.session_holders = overlay.session_holders;
        }
    }
}

/// Browser access and local session settings read when `caudra serve` starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeConfig {
    pub allowed_hosts: Vec<Host<String>>,
    /// Each in the form a browser sends in `Origin`.
    pub allowed_origins: Vec<String>,
    pub session_holders: bool,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid config: serve.{key}: \"{entry}\" {reason}")]
pub struct ServeConfigError {
    key: &'static str,
    entry: String,
    reason: &'static str,
}

impl ServeConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: ALLOWED_HOSTS_FIELD,
            ty: "string[]",
            default: ConfigValue::Toml("[]"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "More host names the web server answers to on any port, besides localhost and the addresses it listens on, such as a Tailscale MagicDNS name `\"box.tailnet.ts.net\"`. Any other name gets 421",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: ALLOWED_ORIGINS_FIELD,
            ty: "string[]",
            default: ConfigValue::Toml("[]"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Origins of pages that may send the web server requests that change something and open its sockets, besides the server's own, such as a TLS proxy at `\"https://box.tailnet.ts.net\"`. Any other origin gets 403",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: SESSION_HOLDERS_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Runs local web and mobile chats in separate processes so work continues across server restarts. Applies to new chats and to saved chats you resume when no process owns them. Reopening a chat starts its stopped host. Requires Linux or macOS and persistent sessions",
            ..ConfigField::GLOBAL
        },
    ];

    pub(crate) fn from_file(file: ServeFileConfig) -> Result<Self, ServeConfigError> {
        Ok(Self {
            allowed_hosts: parse_entries(ALLOWED_HOSTS_FIELD, file.allowed_hosts, parse_host)?,
            allowed_origins: parse_entries(
                ALLOWED_ORIGINS_FIELD,
                file.allowed_origins,
                parse_origin,
            )?,
            session_holders: file.session_holders.unwrap_or_default(),
        })
    }
}

fn parse_entries<T: PartialEq>(
    key: &'static str,
    entries: Option<Vec<String>>,
    parse: fn(&str) -> Result<T, &'static str>,
) -> Result<Vec<T>, ServeConfigError> {
    let mut parsed = Vec::new();
    for entry in entries.unwrap_or_default() {
        let value = parse(entry.trim()).map_err(|reason| ServeConfigError {
            key,
            entry: entry.clone(),
            reason,
        })?;
        if !parsed.contains(&value) {
            parsed.push(value);
        }
    }
    Ok(parsed)
}

fn parse_host(entry: &str) -> Result<Host<String>, &'static str> {
    if entry.contains(WILDCARD) {
        return Err(HAS_WILDCARD);
    }
    if !entry.starts_with(IPV6_OPEN) && entry.contains(NOT_HOST_CHARACTERS) {
        return Err(NOT_ONLY_HOST);
    }
    Host::parse(entry).map_err(|_| NOT_HOST)
}

fn parse_origin(entry: &str) -> Result<String, &'static str> {
    let url = Url::parse(entry).map_err(|_| NOT_ORIGIN)?;
    if ![HTTP_SCHEME, HTTPS_SCHEME].contains(&url.scheme()) || url.host().is_none() {
        return Err(NOT_ORIGIN);
    }
    if url.path() != ROOT_PATH
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(NOT_ONLY_ORIGIN);
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use test_case::test_case;
    use url::Host;

    use super::{
        ALLOWED_HOSTS_FIELD, ALLOWED_ORIGINS_FIELD, HAS_WILDCARD, NOT_HOST, NOT_ONLY_HOST,
        NOT_ONLY_ORIGIN, NOT_ORIGIN, ServeConfig, ServeConfigError, ServeFileConfig,
    };

    fn hosts(entries: &[&str]) -> Result<ServeConfig, ServeConfigError> {
        ServeConfig::from_file(ServeFileConfig {
            allowed_hosts: Some(entries.iter().map(ToString::to_string).collect()),
            ..Default::default()
        })
    }

    fn origins(entries: &[&str]) -> Result<ServeConfig, ServeConfigError> {
        ServeConfig::from_file(ServeFileConfig {
            allowed_origins: Some(entries.iter().map(ToString::to_string).collect()),
            ..Default::default()
        })
    }

    #[test]
    fn serve_defaults_to_nothing_more() {
        assert_eq!(
            ServeConfig::from_file(ServeFileConfig::default()).unwrap(),
            ServeConfig::default()
        );
    }

    #[test_case("", false; "off_by_default")]
    #[test_case("session_holders = true", true; "enabled")]
    fn session_holders_are_opt_in(table: &str, enabled: bool) {
        let file = toml::from_str(table).unwrap();
        assert_eq!(
            ServeConfig::from_file(file).unwrap().session_holders,
            enabled
        );
    }

    #[test_case("", true; "omitted_preserves_setting")]
    #[test_case("session_holders = false", false; "explicit_false_overrides_true")]
    fn merge_session_holders(overlay: &str, enabled: bool) {
        let mut file: ServeFileConfig = toml::from_str("session_holders = true").unwrap();
        file.merge(toml::from_str(overlay).unwrap());
        assert_eq!(file.session_holders, Some(enabled));
    }

    #[test_case("Box.Tailnet.ts.net", Host::Domain("box.tailnet.ts.net".into()); "name_lowercased")]
    #[test_case(" nas.lan ", Host::Domain("nas.lan".into()); "trimmed")]
    #[test_case("100.64.0.2", Host::Ipv4(Ipv4Addr::new(100, 64, 0, 2)); "ipv4")]
    #[test_case("[fd7a::1]", Host::Ipv6(Ipv6Addr::new(0xfd7a, 0, 0, 0, 0, 0, 0, 1)); "ipv6")]
    fn parses_host_entries(entry: &str, host: Host<String>) {
        assert_eq!(hosts(&[entry]).unwrap().allowed_hosts, vec![host]);
    }

    #[test_case("http://box.lan", NOT_ONLY_HOST; "scheme")]
    #[test_case("box.lan:22837", NOT_ONLY_HOST; "port")]
    #[test_case("box.lan/admin", NOT_ONLY_HOST; "path")]
    #[test_case("user@box.lan", NOT_ONLY_HOST; "userinfo")]
    #[test_case("*.lan", HAS_WILDCARD; "wildcard")]
    #[test_case("bad host", NOT_HOST; "space")]
    #[test_case("", NOT_HOST; "empty")]
    #[test_case("[fd7a::1]:80", NOT_HOST; "ipv6_with_port")]
    fn rejects_bad_host_entries(entry: &str, reason: &'static str) {
        assert_eq!(
            hosts(&[entry]),
            Err(ServeConfigError {
                key: ALLOWED_HOSTS_FIELD,
                entry: entry.to_owned(),
                reason,
            })
        );
    }

    #[test_case("https://Box.Tailnet.ts.net", "https://box.tailnet.ts.net"; "name_lowercased")]
    #[test_case("https://box.lan:443/", "https://box.lan"; "default_port_dropped")]
    #[test_case("http://100.64.0.2:22837", "http://100.64.0.2:22837"; "address_and_port")]
    fn parses_origin_entries(entry: &str, origin: &str) {
        assert_eq!(origins(&[entry]).unwrap().allowed_origins, vec![origin]);
    }

    #[test_case("box.lan", NOT_ORIGIN; "no_scheme")]
    #[test_case("ftp://box.lan", NOT_ORIGIN; "other_scheme")]
    #[test_case("https://box.lan/app", NOT_ONLY_ORIGIN; "path")]
    #[test_case("https://box.lan/?a=1", NOT_ONLY_ORIGIN; "query")]
    #[test_case("https://me@box.lan", NOT_ONLY_ORIGIN; "userinfo")]
    fn rejects_bad_origin_entries(entry: &str, reason: &'static str) {
        assert_eq!(
            origins(&[entry]),
            Err(ServeConfigError {
                key: ALLOWED_ORIGINS_FIELD,
                entry: entry.to_owned(),
                reason,
            })
        );
    }
}
