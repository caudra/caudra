//! What every named endpoint table of `providers.toml` shares: its
//! `base_url` rules and the key it resolves.

use std::fmt;

use thiserror::Error;
use url::{Host, Url};

use crate::api_key::{ApiKeyError, ApiKeySetting, env_key};
use crate::providers::{API_KEY_FIELD, global_providers_path};
use crate::{ConfigField, ConfigValue};

const MAX_BASE_URL_BYTES: usize = 2048;
pub(crate) const INVALID_BASE_URL_MESSAGE: &str = "must be an absolute HTTP(S) URL without credentials, query, fragment, whitespace or control characters";
pub(crate) const INVALID_CREDENTIAL_MESSAGE: &str =
    "credential must be nonempty and contain no control characters";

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
    /// An environment variable: an `{env:NAME}` `api_key`, or the fallback.
    Environment,
    /// An `api_key` written as the key or as a `{file:PATH}` reference.
    Config,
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
    /// `env`, `config`, or `none` for a keyless endpoint.
    pub const fn label(source: Option<Self>) -> &'static str {
        match source {
            Some(Self::Stored) => "saved",
            Some(Self::Environment) => "env",
            Some(Self::Config) => "config",
            Some(Self::Hub) => "hub",
            None => "none",
        }
    }
}

/// Where an endpoint's key comes from when none is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOrigin<'a> {
    /// Written in `api_key`, as the key or as references other than one
    /// whole `{env:NAME}`.
    Written,
    /// The variable that holds it.
    Variable(&'a str),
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

/// Why a key cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum KeyError {
    #[error("{API_KEY_FIELD} {message}")]
    Invalid { message: &'static str },
    #[error(transparent)]
    Unreadable(#[from] ApiKeyError),
}

/// The saved key, else the one `api_key` yields, else, when there is no
/// `api_key`, the `fallback` variable's, read from the global environment
/// only. A keyless endpoint, such as a loopback server, answers `None`.
pub(crate) fn resolve_api_key(
    stored: Option<String>,
    api_key: Option<&ApiKeySetting>,
    fallback: Option<&str>,
) -> Result<Option<ApiKey>, KeyError> {
    let key = match stored {
        Some(value) => Some(ApiKey {
            value,
            source: KeySource::Stored,
        }),
        None => configured_key(api_key, fallback)?,
    };
    if let Some(key) = &key
        && (key.value.is_empty() || key.value.chars().any(char::is_control))
    {
        return Err(KeyError::Invalid {
            message: INVALID_CREDENTIAL_MESSAGE,
        });
    }
    Ok(key)
}

/// Whether an endpoint with `api_key` and `fallback` looks for a key, so
/// going without one is an error rather than a keyless call.
pub(crate) fn expects_key(api_key: Option<&ApiKeySetting>, fallback: Option<&str>) -> bool {
    api_key.map_or(fallback.is_some(), |key| !key.is_disabled())
}

/// Where the key of an endpoint with `api_key` and `fallback` comes from
/// when none is saved, as at runtime, or `None` when it has none. The
/// fallback applies only without an `api_key`, and a reference that cannot
/// be read yields none.
pub fn key_origin<'a>(
    api_key: Option<&'a ApiKeySetting>,
    fallback: Option<&'a str>,
) -> Option<KeyOrigin<'a>> {
    let variable_set = |variable: &&str| env_key(variable).is_ok_and(|key| key.is_some());
    let Some(api_key) = api_key else {
        return fallback.filter(variable_set).map(KeyOrigin::Variable);
    };
    match api_key.env_name() {
        Some(variable) => Some(variable).filter(variable_set).map(KeyOrigin::Variable),
        None => api_key
            .resolve(&global_providers_path())
            .is_ok_and(|key| key.is_some())
            .then_some(KeyOrigin::Written),
    }
}

/// The key `api_key` yields, or without one the `fallback` variable's.
fn configured_key(
    api_key: Option<&ApiKeySetting>,
    fallback: Option<&str>,
) -> Result<Option<ApiKey>, KeyError> {
    let Some(setting) = api_key else {
        return Ok(fallback
            .map(env_key)
            .transpose()?
            .flatten()
            .map(|value| ApiKey {
                value,
                source: KeySource::Environment,
            }));
    };
    let source = match setting.env_name() {
        Some(_) => KeySource::Environment,
        None => KeySource::Config,
    };
    Ok(setting
        .resolve(&global_providers_path())?
        .map(|value| ApiKey { value, source }))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        ApiKeySetting, BaseUrlError, Destination, KeyOrigin, key_origin, needs_allow_http,
        parse_base_url, resolve_api_key,
    };

    const OPENAI: &str = "openai";
    const UNSET: &str = "TEST_CAUDRA_KEY_ORIGIN_UNSET";
    /// Unique to these tests, so neither the process nor a developer sets it.
    const SET: &str = "TEST_CAUDRA_KEY_ORIGIN_SET";
    const UNSET_REFERENCE: &str = "{env:TEST_CAUDRA_KEY_ORIGIN_UNSET}";
    const KEY: &str = "sk-written";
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

    #[test_case(Some(KEY), Some(UNSET), Some(KeyOrigin::Written) ; "a_key_written_out")]
    #[test_case(Some(""), Some(UNSET), None ; "no_key")]
    #[test_case(Some("sk-{env:TEST_CAUDRA_KEY_ORIGIN_UNSET}"), None, None ; "a_partial_reference_to_an_unset_variable")]
    #[test_case(None, None, None ; "nothing_to_read")]
    #[test_case(None, Some(SET), Some(KeyOrigin::Variable(SET)) ; "the_fallback")]
    #[test_case(Some(UNSET_REFERENCE), Some(SET), None ; "an_unset_named_variable_reads_no_fallback")]
    #[test_case(Some("{file:missing}"), Some(SET), None ; "a_missing_file_reads_no_fallback")]
    fn where_a_key_comes_from(
        api_key: Option<&str>,
        fallback: Option<&str>,
        expected: Option<KeyOrigin<'_>>,
    ) {
        unsafe { std::env::set_var(SET, KEY) };
        let api_key = api_key.map(|key| ApiKeySetting::from(key.to_owned()));
        assert_eq!(key_origin(api_key.as_ref(), fallback), expected);
    }

    #[test_case(None, Some(KEY) ; "the_fallback")]
    #[test_case(Some(UNSET_REFERENCE), None ; "an_unset_named_variable")]
    #[test_case(Some("sk-{env:TEST_CAUDRA_KEY_ORIGIN_UNSET}"), None ; "a_partial_reference")]
    #[test_case(Some(""), None ; "no_key")]
    fn the_fallback_applies_only_without_an_api_key(api_key: Option<&str>, expected: Option<&str>) {
        unsafe { std::env::set_var(SET, KEY) };
        let api_key = api_key.map(ApiKeySetting::from);
        let key = resolve_api_key(None, api_key.as_ref(), Some(SET)).unwrap();
        assert_eq!(key.map(|key| key.value).as_deref(), expected);
    }
}
