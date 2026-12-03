use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Host;

use crate::network::parse_cidr;
use crate::{ConfigField, ConfigValue};

pub const ALLOW_PRIVATE_HOSTS_FIELD: &str = "allow_private_hosts";
pub const ALLOW_PRIVATE_NETWORKS_FIELD: &str = "allow_private_networks";
pub const USER_AGENT_FIELD: &str = "user_agent";
pub const RENDER_FALLBACK_FIELD: &str = "render_fallback";
pub const AUTO_USER_AGENT: &str = "auto";
const LOOPBACK_CLASS: &str = "loopback";
const PRIVATE_CLASS: &str = "private";
const CGNAT_CLASS: &str = "cgnat";
const TAILSCALE_CLASS: &str = "tailscale";
const SCHEME_SEPARATOR: &str = "://";
const NOT_HOST_CHARACTERS: [char; 4] = ['/', '@', '?', '#'];
const WILDCARD: char = '*';
const HAS_SCHEME: &str = "has a scheme; write only HOST:PORT";
const NOT_ONLY_HOST: &str = "has a path, user name, query or fragment; write only HOST:PORT";
const HAS_WILDCARD: &str = "has a wildcard; name one host";
const NEEDS_PORT: &str = "needs a port from 1 to 65535, as HOST:PORT";
const NEEDS_BRACKETS: &str = "needs brackets around an IPv6 address, such as \"[fd7a::1]:80\"";
const NOT_HOST: &str = "is not a valid host name or IP address";
const NOT_NETWORK: &str =
    "is not loopback, private, cgnat, tailscale, or a CIDR such as \"10.20.0.0/16\"";
const EMPTY_USER_AGENT: &str = "is empty; write auto or the User-Agent to send";
pub(crate) const NOT_HEADER_TEXT: &str =
    "may hold only printable ASCII characters, spaces, and tabs";

/// The `[web]` table as written. Global-only, so a repository cannot open
/// private networks to the model.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct WebFileConfig {
    pub allow_private_hosts: Option<Vec<String>>,
    pub allow_private_networks: Option<Vec<String>>,
    pub user_agent: Option<String>,
    pub render_fallback: Option<bool>,
}

impl WebFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.allow_private_hosts.is_some() {
            self.allow_private_hosts = overlay.allow_private_hosts;
        }
        if overlay.allow_private_networks.is_some() {
            self.allow_private_networks = overlay.allow_private_networks;
        }
        if overlay.user_agent.is_some() {
            self.user_agent = overlay.user_agent;
        }
        if overlay.render_fallback.is_some() {
            self.render_fallback = overlay.render_fallback;
        }
    }
}

/// How `webfetch` reaches the web in local sessions: the private destinations
/// it may reach besides the public internet, and the user agent it sends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebConfig {
    pub allow_private_hosts: Vec<WebHost>,
    pub allow_private_networks: Vec<WebNetwork>,
    pub user_agent: WebUserAgent,
    pub render_fallback: bool,
}

/// A `user_agent` setting, of `[web]` or `[browser]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum WebUserAgent {
    /// Up to the sender: `webfetch` sends a desktop browser's, then Caudra's own once when a bot
    /// challenge refuses it, and the built-in browser its own without the `Headless` in it.
    #[default]
    Auto,
    /// Sent as written.
    Custom(String),
}

/// A `user_agent` that is neither `auto` nor text a header can carry.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("\"{entry}\" {reason}")]
pub struct UserAgentError {
    entry: String,
    reason: &'static str,
}

impl TryFrom<String> for WebUserAgent {
    type Error = UserAgentError;

    fn try_from(entry: String) -> Result<Self, Self::Error> {
        parse_user_agent(entry.trim()).map_err(|reason| UserAgentError { entry, reason })
    }
}

impl From<WebUserAgent> for String {
    fn from(user_agent: WebUserAgent) -> Self {
        match user_agent {
            WebUserAgent::Auto => AUTO_USER_AGENT.to_owned(),
            WebUserAgent::Custom(custom) => custom,
        }
    }
}

/// One exact `HOST:PORT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebHost {
    pub host: Host<String>,
    pub port: u16,
}

/// A named address class or a CIDR, reachable on any port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebNetwork {
    Loopback,
    Private,
    Cgnat,
    Tailscale,
    Range { network: IpAddr, prefix: u8 },
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid config: web.{key}: \"{entry}\" {reason}")]
pub struct WebConfigError {
    key: &'static str,
    entry: String,
    reason: &'static str,
}

impl WebConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: ALLOW_PRIVATE_HOSTS_FIELD,
            ty: "string[]",
            default: ConfigValue::Toml("[]"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Exact `HOST:PORT` targets on loopback or private networks that `webfetch` may reach, such as `\"localhost:3000\"` or `\"[fd7a::1]:80\"`. The port is required",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: ALLOW_PRIVATE_NETWORKS_FIELD,
            ty: "string[]",
            default: ConfigValue::Toml("[]"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Networks `webfetch` may reach on any port: `loopback`, `private`, `cgnat`, `tailscale`, or a CIDR such as `\"10.20.0.0/16\"`. Every private address a name resolves to must be inside one",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: USER_AGENT_FIELD,
            ty: "string",
            default: ConfigValue::Str(AUTO_USER_AGENT),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The `User-Agent` header `webfetch` and `websearch` send. `auto` sends a desktop browser's, and when Cloudflare answers with a bot challenge, retries once with Caudra's own. Any other value is sent as written. A site rule such as Reddit's keeps the one its site requires",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: RENDER_FALLBACK_FIELD,
            ty: "boolean",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Lets `webfetch` load a page with little readable text again in the built-in browser, which may start the project's browser. Off by default: the page's WebRTC traffic leaves the browser directly, outside these network rules",
            ..ConfigField::GLOBAL
        },
    ];

    pub(crate) fn from_file(file: WebFileConfig) -> Result<Self, WebConfigError> {
        Ok(Self {
            allow_private_hosts: parse_entries(
                ALLOW_PRIVATE_HOSTS_FIELD,
                file.allow_private_hosts,
                parse_host,
            )?,
            allow_private_networks: parse_entries(
                ALLOW_PRIVATE_NETWORKS_FIELD,
                file.allow_private_networks,
                parse_network,
            )?,
            user_agent: file
                .user_agent
                .map(WebUserAgent::try_from)
                .transpose()
                .map_err(|UserAgentError { entry, reason }| WebConfigError {
                    key: USER_AGENT_FIELD,
                    entry,
                    reason,
                })?
                .unwrap_or_default(),
            render_fallback: file.render_fallback.unwrap_or_default(),
        })
    }
}

fn parse_user_agent(entry: &str) -> Result<WebUserAgent, &'static str> {
    match entry {
        "" => Err(EMPTY_USER_AGENT),
        AUTO_USER_AGENT => Ok(WebUserAgent::Auto),
        custom
            if custom
                .chars()
                .all(|c| c == ' ' || c == '\t' || c.is_ascii_graphic()) =>
        {
            Ok(WebUserAgent::Custom(custom.to_owned()))
        }
        _ => Err(NOT_HEADER_TEXT),
    }
}

fn parse_entries<T: PartialEq>(
    key: &'static str,
    entries: Option<Vec<String>>,
    parse: fn(&str) -> Result<T, &'static str>,
) -> Result<Vec<T>, WebConfigError> {
    let mut parsed = Vec::new();
    for entry in entries.unwrap_or_default() {
        let value = parse(entry.trim()).map_err(|reason| WebConfigError {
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

fn parse_host(entry: &str) -> Result<WebHost, &'static str> {
    if entry.contains(SCHEME_SEPARATOR) {
        return Err(HAS_SCHEME);
    }
    if entry.contains(NOT_HOST_CHARACTERS) {
        return Err(NOT_ONLY_HOST);
    }
    if entry.contains(WILDCARD) {
        return Err(HAS_WILDCARD);
    }
    let (host, port) = entry.rsplit_once(':').ok_or(NEEDS_PORT)?;
    if host.contains(':') && !host.starts_with('[') {
        return Err(NEEDS_BRACKETS);
    }
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(NEEDS_PORT);
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or(NEEDS_PORT)?;
    let host = Host::parse(host).map_err(|_| NOT_HOST)?;
    Ok(WebHost { host, port })
}

fn parse_network(entry: &str) -> Result<WebNetwork, &'static str> {
    Ok(match entry {
        LOOPBACK_CLASS => WebNetwork::Loopback,
        PRIVATE_CLASS => WebNetwork::Private,
        CGNAT_CLASS => WebNetwork::Cgnat,
        TAILSCALE_CLASS => WebNetwork::Tailscale,
        cidr => {
            let (network, prefix) = parse_cidr(cidr).ok_or(NOT_NETWORK)?;
            WebNetwork::Range { network, prefix }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        ALLOW_PRIVATE_HOSTS_FIELD, ALLOW_PRIVATE_NETWORKS_FIELD, AUTO_USER_AGENT, EMPTY_USER_AGENT,
        HAS_SCHEME, HAS_WILDCARD, NEEDS_BRACKETS, NEEDS_PORT, NOT_HEADER_TEXT, NOT_HOST,
        NOT_NETWORK, NOT_ONLY_HOST, USER_AGENT_FIELD, WebConfig, WebConfigError, WebFileConfig,
        WebHost, WebNetwork, WebUserAgent,
    };
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use test_case::test_case;
    use url::Host;

    fn hosts(entries: &[&str]) -> Result<WebConfig, WebConfigError> {
        WebConfig::from_file(WebFileConfig {
            allow_private_hosts: Some(entries.iter().map(ToString::to_string).collect()),
            ..WebFileConfig::default()
        })
    }

    fn networks(entries: &[&str]) -> Result<WebConfig, WebConfigError> {
        WebConfig::from_file(WebFileConfig {
            allow_private_networks: Some(entries.iter().map(ToString::to_string).collect()),
            ..WebFileConfig::default()
        })
    }

    fn user_agent(entry: &str) -> Result<WebUserAgent, WebConfigError> {
        WebConfig::from_file(WebFileConfig {
            user_agent: Some(entry.to_owned()),
            ..WebFileConfig::default()
        })
        .map(|config| config.user_agent)
    }

    const CUSTOM_AGENT: &str = "my-agent/1.0 (+https://example.com)";

    #[test]
    fn the_user_agent_defaults_to_auto() {
        assert_eq!(
            WebConfig::from_file(WebFileConfig::default())
                .unwrap()
                .user_agent,
            WebUserAgent::Auto
        );
    }

    #[test_case(AUTO_USER_AGENT, WebUserAgent::Auto; "auto")]
    #[test_case(" my-agent/1.0 (+https://example.com) ", WebUserAgent::Custom(CUSTOM_AGENT.into()); "custom_trimmed")]
    fn parses_user_agents(entry: &str, expected: WebUserAgent) {
        assert_eq!(user_agent(entry).unwrap(), expected);
    }

    #[test_case("  ", EMPTY_USER_AGENT; "empty")]
    #[test_case("agent\u{7}/1.0", NOT_HEADER_TEXT; "control_character")]
    #[test_case("agent\r\nX-Injected: 1", NOT_HEADER_TEXT; "header_injection")]
    #[test_case("agént/1.0", NOT_HEADER_TEXT; "non_ascii")]
    fn rejects_bad_user_agents(entry: &str, reason: &'static str) {
        assert_eq!(
            user_agent(entry),
            Err(WebConfigError {
                key: USER_AGENT_FIELD,
                entry: entry.to_owned(),
                reason,
            })
        );
    }

    #[test]
    fn web_defaults_to_nothing_private() {
        assert_eq!(
            WebConfig::from_file(WebFileConfig::default()).unwrap(),
            WebConfig::default()
        );
    }

    #[test_case("100.64.0.2:8787", Host::Ipv4(Ipv4Addr::new(100, 64, 0, 2)), 8787; "ipv4")]
    #[test_case("LocalHost:3000", Host::Domain("localhost".into()), 3000; "name_lowercased")]
    #[test_case("[fd7a::1]:80", Host::Ipv6(Ipv6Addr::new(0xfd7a, 0, 0, 0, 0, 0, 0, 1)), 80; "ipv6")]
    #[test_case(" nas.lan:443 ", Host::Domain("nas.lan".into()), 443; "trimmed")]
    fn parses_host_entries(entry: &str, host: Host<String>, port: u16) {
        assert_eq!(
            hosts(&[entry]).unwrap().allow_private_hosts,
            vec![WebHost { host, port }]
        );
    }

    #[test_case("http://localhost:3000", HAS_SCHEME; "scheme")]
    #[test_case("localhost:3000/admin", NOT_ONLY_HOST; "path")]
    #[test_case("user@localhost:3000", NOT_ONLY_HOST; "userinfo")]
    #[test_case("*.lan:80", HAS_WILDCARD; "wildcard")]
    #[test_case("localhost", NEEDS_PORT; "missing_port")]
    #[test_case("localhost:", NEEDS_PORT; "empty_port")]
    #[test_case("localhost:0", NEEDS_PORT; "port_zero")]
    #[test_case("localhost:65536", NEEDS_PORT; "port_too_large")]
    #[test_case("localhost:+80", NEEDS_PORT; "signed_port")]
    #[test_case("fd7a::1:80", NEEDS_BRACKETS; "bare_ipv6")]
    #[test_case(":80", NOT_HOST; "empty_host")]
    #[test_case("bad host:80", NOT_HOST; "space")]
    fn rejects_bad_host_entries(entry: &str, reason: &'static str) {
        assert_eq!(
            hosts(&[entry]),
            Err(WebConfigError {
                key: ALLOW_PRIVATE_HOSTS_FIELD,
                entry: entry.to_owned(),
                reason,
            })
        );
    }

    #[test_case("loopback", WebNetwork::Loopback; "loopback")]
    #[test_case("private", WebNetwork::Private; "private")]
    #[test_case("cgnat", WebNetwork::Cgnat; "cgnat")]
    #[test_case("tailscale", WebNetwork::Tailscale; "tailscale")]
    #[test_case("10.20.1.2/16", WebNetwork::Range { network: IpAddr::V4(Ipv4Addr::new(10, 20, 0, 0)), prefix: 16 }; "cidr")]
    fn parses_network_entries(entry: &str, network: WebNetwork) {
        assert_eq!(
            networks(&[entry]).unwrap().allow_private_networks,
            vec![network]
        );
    }

    #[test_case("link-local"; "unknown_class")]
    #[test_case("Loopback"; "class_case")]
    #[test_case("10.0.0.0"; "no_prefix")]
    #[test_case("10.0.0.0/33"; "prefix_too_long")]
    fn rejects_bad_network_entries(entry: &str) {
        assert_eq!(
            networks(&[entry]),
            Err(WebConfigError {
                key: ALLOW_PRIVATE_NETWORKS_FIELD,
                entry: entry.to_owned(),
                reason: NOT_NETWORK,
            })
        );
    }

    #[test]
    fn duplicate_entries_are_kept_once() {
        let config = WebConfig::from_file(WebFileConfig {
            allow_private_hosts: Some(vec!["localhost:3000".into(), "LOCALHOST:3000".into()]),
            allow_private_networks: Some(vec!["10.1.2.3/8".into(), "10.0.0.0/8".into()]),
            ..WebFileConfig::default()
        })
        .unwrap();
        assert_eq!(config.allow_private_hosts.len(), 1);
        assert_eq!(config.allow_private_networks.len(), 1);
    }
}
