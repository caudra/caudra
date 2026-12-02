//! The rules every named endpoint table of `providers.toml` shares for its
//! `base_url` and `api_key_env`.

use url::Url;

use crate::workcell::{WorkcellEndpoint, WorkcellEndpointError};

pub(crate) const INVALID_BASE_URL_MESSAGE: &str = "must be an absolute HTTP(S) URL without credentials, query, fragment, whitespace or control characters";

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
    let (url, is_loopback) = match WorkcellEndpoint::parse(base_url) {
        Ok(endpoint) => (endpoint.as_url().clone(), endpoint.is_loopback()),
        Err(WorkcellEndpointError::InsecureRemote) => (
            Url::parse(base_url).map_err(|_| BaseUrlError::Invalid)?,
            false,
        ),
        Err(_) => return Err(BaseUrlError::Invalid),
    };
    if !is_loopback && url.scheme() == "http" && !allow_http {
        return Err(BaseUrlError::PlainHttp);
    }
    Ok(url)
}

/// Whether `variable` is an environment variable name rather than a credential.
pub(crate) fn is_env_name(variable: &str) -> bool {
    let mut bytes = variable.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{BaseUrlError, parse_base_url};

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
}
