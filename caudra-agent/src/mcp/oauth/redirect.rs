use url::Url;

use super::callback::CallbackResult;

const CODE_PARAM: &str = "code";
const STATE_PARAM: &str = "state";
const ISSUER_PARAM: &str = "iss";
const ERROR_PARAM: &str = "error";
const ERROR_DESCRIPTION_PARAM: &str = "error_description";
/// Keeps a server's own words short enough for one line of a status.
const MAX_DENIAL_CHARS: usize = 200;

/// Why a redirect URL does not finish a sign-in. No message repeats the
/// URL's code or state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RedirectError {
    #[error("paste the full URL from the browser's address bar")]
    Malformed,
    #[error("the URL does not go to {expected}")]
    Elsewhere { expected: String },
    #[error("the URL has more than one {0} parameter")]
    Repeated(&'static str),
    #[error("the URL belongs to another sign-in attempt")]
    StateMismatch,
    #[error("the URL has no authorization code")]
    NoCode,
    #[error("the authorization server refused the sign-in: {0}")]
    Denied(String),
}

/// Reads the URL the authorization server sent the browser to. It must go to
/// `redirect_uri` itself (scheme, host, port and path) and carry `state`
/// once. Only then does an `error` end the sign-in, so a stray page cannot.
pub fn read_redirect(
    pasted: &str,
    redirect_uri: &str,
    state: &str,
) -> Result<CallbackResult, RedirectError> {
    let url = Url::parse(pasted.trim()).map_err(|_| RedirectError::Malformed)?;
    if !same_endpoint(&url, redirect_uri) {
        return Err(RedirectError::Elsewhere {
            expected: redirect_uri.into(),
        });
    }
    let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    if single(&params, STATE_PARAM)? != Some(state) {
        return Err(RedirectError::StateMismatch);
    }
    if let Some(error) = single(&params, ERROR_PARAM)? {
        return Err(RedirectError::Denied(denial(
            error,
            single(&params, ERROR_DESCRIPTION_PARAM)?,
        )));
    }
    let code = single(&params, CODE_PARAM)?
        .filter(|code| !code.is_empty())
        .ok_or(RedirectError::NoCode)?;
    Ok(CallbackResult {
        code: code.to_owned(),
        issuer: single(&params, ISSUER_PARAM)?.map(str::to_owned),
    })
}

fn same_endpoint(url: &Url, redirect_uri: &str) -> bool {
    Url::parse(redirect_uri).is_ok_and(|expected| {
        url.scheme() == expected.scheme()
            && url.username().is_empty()
            && url.password().is_none()
            && url.host_str() == expected.host_str()
            && url.port_or_known_default() == expected.port_or_known_default()
            && url.path() == expected.path()
    })
}

fn single<'a>(
    params: &'a [(String, String)],
    key: &'static str,
) -> Result<Option<&'a str>, RedirectError> {
    let mut values = params
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.as_str());
    let first = values.next();
    match values.next() {
        Some(_) => Err(RedirectError::Repeated(key)),
        None => Ok(first),
    }
}

/// The error code and description, kept to the characters RFC 6749 allows
/// them and cut short.
fn denial(error: &str, description: Option<&str>) -> String {
    let clean = |text: &str| -> String {
        text.chars()
            .filter(|c| matches!(c, ' '..='~') && !matches!(c, '"' | '\\'))
            .take(MAX_DENIAL_CHARS)
            .collect()
    };
    match description.map(clean).filter(|text| !text.is_empty()) {
        Some(description) => format!("{} ({description})", clean(error)),
        None => clean(error),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MAX_DENIAL_CHARS, RedirectError, read_redirect};

    const REDIRECT_URI: &str = "http://127.0.0.1:19876/mcp/oauth/callback";
    const STATE: &str = "expected-state";
    const CODE: &str = "secret-code";
    const ISSUER: &str = "https://auth.example.com";

    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=expected-state", None ; "full_url")]
    #[test_case("  http://127.0.0.1:19876/mcp/oauth/callback?state=expected-state&code=secret-code#frag\n", None ; "fragment_and_whitespace")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=expected-state&iss=https%3A%2F%2Fauth.example.com", Some(ISSUER) ; "issuer_kept")]
    fn accepts_the_redirect(pasted: &str, issuer: Option<&str>) {
        let result = read_redirect(pasted, REDIRECT_URI, STATE).unwrap();
        assert_eq!(result.code, CODE);
        assert_eq!(result.issuer.as_deref(), issuer);
    }

    #[test_case("code=secret-code&state=expected-state", RedirectError::Malformed ; "bare_query")]
    #[test_case("secret-code", RedirectError::Malformed ; "bare_code")]
    #[test_case("https://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=expected-state", elsewhere() ; "other_scheme")]
    #[test_case("http://localhost:19876/mcp/oauth/callback?code=secret-code&state=expected-state", elsewhere() ; "other_host")]
    #[test_case("http://127.0.0.1:1/mcp/oauth/callback?code=secret-code&state=expected-state", elsewhere() ; "other_port")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback/x?code=secret-code&state=expected-state", elsewhere() ; "longer_path")]
    #[test_case("http://user@127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=expected-state", elsewhere() ; "credentials")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=other", RedirectError::StateMismatch ; "other_state")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code", RedirectError::StateMismatch ; "no_state")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=expected-state&state=x", RedirectError::Repeated("state") ; "repeated_state")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&code=b&state=expected-state", RedirectError::Repeated("code") ; "repeated_code")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=secret-code&state=expected-state&iss=a&iss=b", RedirectError::Repeated("iss") ; "repeated_issuer")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?state=expected-state", RedirectError::NoCode ; "no_code")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?code=&state=expected-state", RedirectError::NoCode ; "empty_code")]
    #[test_case("http://127.0.0.1:19876/mcp/oauth/callback?error=access_denied&state=other", RedirectError::StateMismatch ; "error_of_another_attempt")]
    fn refuses_the_redirect(pasted: &str, expected: RedirectError) {
        let error = read_redirect(pasted, REDIRECT_URI, STATE).unwrap_err();
        assert_eq!(error, expected);
        assert!(!error.to_string().contains(CODE));
        assert!(!error.to_string().contains(STATE));
    }

    fn elsewhere() -> RedirectError {
        RedirectError::Elsewhere {
            expected: REDIRECT_URI.into(),
        }
    }

    #[test_case("error=access_denied", "access_denied" ; "code_only")]
    #[test_case("error=access_denied&error_description=User%20said%20no", "access_denied (User said no)" ; "with_description")]
    #[test_case("error=access_denied&error_description=%22quoted%22%0A", "access_denied (quoted)" ; "disallowed_characters_dropped")]
    fn surfaces_the_servers_error(query: &str, expected: &str) {
        let pasted = format!("{REDIRECT_URI}?{query}&state={STATE}&code={CODE}");
        assert_eq!(
            read_redirect(&pasted, REDIRECT_URI, STATE),
            Err(RedirectError::Denied(expected.into()))
        );
    }

    #[test]
    fn a_long_description_is_cut_short() {
        let pasted = format!(
            "{REDIRECT_URI}?state={STATE}&error=e&error_description={}",
            "x".repeat(MAX_DENIAL_CHARS * 2)
        );
        let Err(RedirectError::Denied(reason)) = read_redirect(&pasted, REDIRECT_URI, STATE) else {
            panic!("expected a denial");
        };
        assert!(reason.len() < MAX_DENIAL_CHARS + 10);
    }
}
