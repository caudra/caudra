//! What every named endpoint table of `providers.toml` shares: its
//! `base_url` and `api_key_env` rules and the key it resolves.

use std::fmt;

use url::{Host, Url};

use crate::{ConfigField, ConfigValue};

const MAX_BASE_URL_BYTES: usize = 2048;
pub(crate) const INVALID_BASE_URL_MESSAGE: &str = "must be an absolute HTTP(S) URL without credentials, query, fragment, whitespace or control characters";
pub(crate) const INVALID_CREDENTIAL_MESSAGE: &str =
    "credential must be nonempty and contain no control characters";
const NOT_UTF8_MESSAGE: &str = "credential must be UTF-8";
const STORED_KEY_FIELD: &str = "api_key";
const API_KEY_ENV_FIELD: &str = "api_key_env";

/// The `usage_provider` key every named endpoint table takes.
pub(crate) const USAGE_PROVIDER_FIELD: ConfigField = ConfigField {
    name: "usage_provider",
    ty: "string",
    default: ConfigValue::Varies(
        "the provider of the preset at the same address, else a provider in this file whose `base_url` has the same host and port",
    ),
    description: "Slug of the provider whose usage this endpoint's spend counts under. Usage views list the endpoint beneath that provider, and the provider's total includes it. A slug that names no built-in or configured provider logs a warning, and the endpoint then counts under no provider. A hub lends an endpoint without it, because the slug may name no provider on the node that borrows it, so that node infers the provider from its own.",
    ..ConfigField::GLOBAL
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseUrlError {
    Invalid,
    /// Plain HTTP to a non-loopback host without `allow_http`.
    PlainHttp,
}

/// `base_url` as an absolute HTTPS URL, or plain HTTP to a numeric loopback
/// host, or to any host with `allow_http`.
pub(crate) fn parse_base_url(base_url: &str, allow_http: bool) -> Result<Url, BaseUrlError> {
    if base_url
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
        || !base_url
            .split_once(':')
            .and_then(|(_, authority)| authority.strip_prefix("//"))
            .is_some_and(|authority| !authority.starts_with(['/', '\\']))
    {
        return Err(BaseUrlError::Invalid);
    }
    if base_url.len() > MAX_BASE_URL_BYTES || has_userinfo(base_url) {
        return Err(BaseUrlError::Invalid);
    }
    let url = Url::parse(base_url).map_err(|_| BaseUrlError::Invalid)?;
    if url.host().is_none()
        || url.cannot_be_a_base()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.scheme(), "https" | "http")
    {
        return Err(BaseUrlError::Invalid);
    }
    if url.scheme() == "http" && !host_is_loopback(&url) && !allow_http {
        return Err(BaseUrlError::PlainHttp);
    }
    Ok(url)
}

fn has_userinfo(base_url: &str) -> bool {
    base_url
        .split_once("://")
        .and_then(|(_, remainder)| remainder.split(['/', '?', '#']).next())
        .is_some_and(|authority| authority.contains('@'))
}

pub fn host_is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(_)) | None => false,
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
    }
}

/// Whether `base_url` parses only with `allow_http`, which is when login
/// flows ask for consent.
pub fn needs_allow_http(base_url: &str) -> bool {
    parse_base_url(base_url, false) == Err(BaseUrlError::PlainHttp)
        && parse_base_url(base_url, true).is_ok()
}

/// Where an endpoint's key goes: its protocol and base URL as written. A
/// key saved for one destination never goes to another.
#[derive(Debug, Clone, Copy)]
pub struct Destination<'a> {
    pub protocol: &'static str,
    pub base_url: &'a str,
}

impl Destination<'_> {
    /// Whether both name one server under one protocol: base URLs that parse
    /// compare by origin and path, a trailing slash aside, and any other,
    /// such as an `{env:NAME}` reference, by its text.
    pub fn same_as(&self, other: &Destination<'_>) -> bool {
        self.protocol == other.protocol
            && match (
                Url::parse(self.base_url.trim()),
                Url::parse(other.base_url.trim()),
            ) {
                (Ok(first), Ok(second)) => {
                    first.origin() == second.origin()
                        && first.path().trim_end_matches('/') == second.path().trim_end_matches('/')
                }
                (Err(_), Err(_)) => self.base_url.trim() == other.base_url.trim(),
                _ => false,
            }
    }
}

/// Whether `variable` is an environment variable name rather than a credential.
pub(crate) fn is_env_name(variable: &str) -> bool {
    let mut bytes = variable.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Stored,
    Environment,
    /// Leased by the hub that manages this machine, in memory only.
    Hub,
}

/// The classes of named model endpoint: decisions and embeddings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelClass {
    Decisions,
    Embeddings,
}

impl KeySource {
    /// Where an endpoint's key comes from as listings show it: `saved`,
    /// `env`, or `none` for a keyless endpoint.
    pub const fn label(source: Option<Self>) -> &'static str {
        match source {
            Some(Self::Stored) => "saved",
            Some(Self::Environment) => "env",
            Some(Self::Hub) => "hub",
            None => "none",
        }
    }

    const fn field(self) -> &'static str {
        match self {
            Self::Stored | Self::Hub => STORED_KEY_FIELD,
            Self::Environment => API_KEY_ENV_FIELD,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub value: String,
    pub source: KeySource,
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ApiKey")
            .field("value", &"<redacted>")
            .field("source", &self.source)
            .finish()
    }
}

/// Why a key cannot be used: the field it came from and what is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyError {
    pub field: &'static str,
    pub message: &'static str,
}

/// The saved key wins; otherwise the global value of `api_key_env`. A
/// keyless endpoint, such as a loopback server, answers `None`.
pub(crate) fn resolve_api_key(
    stored: Option<String>,
    api_key_env: Option<&str>,
) -> Result<Option<ApiKey>, KeyError> {
    let key = match (stored, api_key_env) {
        (Some(value), _) => Some(ApiKey {
            value,
            source: KeySource::Stored,
        }),
        (None, Some(variable)) => crate::global_env_value(variable)
            .map_err(|_| KeyError {
                field: API_KEY_ENV_FIELD,
                message: NOT_UTF8_MESSAGE,
            })?
            .map(|value| ApiKey {
                value,
                source: KeySource::Environment,
            }),
        (None, None) => None,
    };
    if let Some(key) = &key
        && (key.value.is_empty() || key.value.chars().any(char::is_control))
    {
        return Err(KeyError {
            field: key.source.field(),
            message: INVALID_CREDENTIAL_MESSAGE,
        });
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{BaseUrlError, Destination, needs_allow_http, parse_base_url};

    const OPENAI: &str = "openai";
    const TYPESAFE: &str = "typesafe";

    #[test_case(OPENAI, "https://api.example.com/v1", OPENAI, "https://API.example.com:443/v1/", true ; "trailing_slash_case_and_default_port")]
    #[test_case(OPENAI, "https://api.example.com/v1", OPENAI, "https://api.example.com/v2", false ; "another_path")]
    #[test_case(OPENAI, "https://api.example.com/v1", OPENAI, "http://api.example.com/v1", false ; "another_scheme")]
    #[test_case(OPENAI, "https://api.example.com/v1", OPENAI, "https://api.example.com.evil.test/v1", false ; "another_host")]
    #[test_case(OPENAI, "https://api.example.com/v1", TYPESAFE, "https://api.example.com/v1", false ; "another_protocol")]
    #[test_case(OPENAI, "{env:EMBEDDINGS_URL}", OPENAI, "{env:EMBEDDINGS_URL}", true ; "one_reference")]
    #[test_case(OPENAI, "{env:EMBEDDINGS_URL}", OPENAI, "https://api.example.com/v1", false ; "a_reference_and_an_address")]
    fn destinations(
        protocol: &'static str,
        base_url: &str,
        other_protocol: &'static str,
        other_base_url: &str,
        same: bool,
    ) {
        let first = Destination { protocol, base_url };
        let second = Destination {
            protocol: other_protocol,
            base_url: other_base_url,
        };
        assert_eq!(first.same_as(&second), same);
    }

    #[test_case("https://api.example.com/v1", false, Ok(()) ; "https")]
    #[test_case("http://127.0.0.1:8080/v1", false, Ok(()) ; "loopback_http")]
    #[test_case("http://192.0.2.1/v1", false, Err(BaseUrlError::PlainHttp) ; "remote_http")]
    #[test_case("http://192.0.2.1/v1", true, Ok(()) ; "remote_http_allowed")]
    #[test_case("https:api.example.com", false, Err(BaseUrlError::Invalid) ; "no_authority")]
    #[test_case("https:///api.example.com", false, Err(BaseUrlError::Invalid) ; "empty_authority")]
    #[test_case("https://api.example.com/ v1", false, Err(BaseUrlError::Invalid) ; "whitespace")]
    #[test_case("https://user:pass@api.example.com", false, Err(BaseUrlError::Invalid) ; "credentials")]
    #[test_case("https://api.example.com/v1?key=1", false, Err(BaseUrlError::Invalid) ; "query")]
    fn base_url_rules(base_url: &str, allow_http: bool, expected: Result<(), BaseUrlError>) {
        assert_eq!(parse_base_url(base_url, allow_http).map(drop), expected);
    }

    #[test_case("http://192.0.2.1/v1", true ; "remote_http")]
    #[test_case("http://127.0.0.1/v1", false ; "loopback")]
    #[test_case("https://api.example.com", false ; "https")]
    #[test_case("ftp://192.0.2.1", false ; "invalid")]
    fn consent_is_asked_only_for_remote_http(base_url: &str, expected: bool) {
        assert_eq!(needs_allow_http(base_url), expected);
    }
}
