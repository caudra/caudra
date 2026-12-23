use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_config::client::HttpClient;
use caudra_storage::auth::{OAuthTokens, now_millis};
use caudra_storage::provider_accounts::{AccountIdentity, StoredSecret};
use http::Request;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::AgentError;
use crate::provider_accounts::LoginCredential;
use crate::provider_accounts::login_flow::{
    Challenge, LoginCancel, LoginError, LoginErrorKind, PastedLines, Redirect, expiry,
};
use crate::providers::oauth::{ProviderAccountStore, RefreshReason, TokenError};
use crate::providers::{ResolvedAuth, exchange_client, urlenc};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const ACCEPT_POLL: Duration = Duration::from_millis(100);
const DEFAULT_EXPIRES_SECS: u64 = 3600;
const REDIRECT_HOST: &str = "127.0.0.1";
const REDIRECT_URI_HOST: &str = "localhost";
const REDIRECT_PATH: &str = "/callback";
/// Where a login with no listener sends the browser, which the user pastes
/// back from the address bar. Anthropic accepts any loopback port.
pub(crate) const PASTE_REDIRECT_URI: &str = "http://localhost:54545/callback";

pub(crate) const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub(crate) const AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
pub(crate) const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
pub(crate) const API_ORIGIN: &str = "https://api.anthropic.com";
pub(crate) const SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
/// Sent as the `claude-cli/<version>` user agent and folded into the OAuth
/// billing header. The API refuses a model released after the version it is
/// told about, and its 400 names the minimum version. This has to move when a
/// new Claude ships.
pub(crate) const CLAUDE_CODE_VERSION: &str = "2.1.357";

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    expires_at: Option<u64>,
    /// Seconds until the login itself ends, which a refresh does not extend.
    #[serde(default)]
    refresh_token_expires_in: Option<u64>,
}

#[derive(Serialize)]
struct ExchangeRequest<'a> {
    grant_type: &'static str,
    code: &'a str,
    redirect_uri: &'a str,
    client_id: &'static str,
    code_verifier: &'a str,
    state: &'a str,
}

#[derive(Serialize)]
struct RefreshRequest<'a> {
    grant_type: &'static str,
    refresh_token: &'a str,
    client_id: &'static str,
}

struct CallbackResult {
    code: Option<String>,
    denied: bool,
}

fn http_client() -> Result<HttpClient, AgentError> {
    exchange_client(
        &caudra_config::https_proxy_route(),
        CONNECT_TIMEOUT,
        TOKEN_TIMEOUT,
    )
    .map_err(|error| AgentError::Config {
        message: format!("Anthropic OAuth HTTP client: {error}"),
    })
}

fn post_token(body: &impl Serialize) -> Result<TokenResponse, TokenError> {
    let (status, text) = send_token_request(body)?;
    if status != 200 {
        return Err(TokenError::refused(
            status,
            &text,
            oauth_error(status, &text),
        ));
    }
    Ok(serde_json::from_str(&text).map_err(AgentError::from)?)
}

fn send_token_request(body: &impl Serialize) -> Result<(u16, String), AgentError> {
    let request = Request::builder()
        .method("POST")
        .uri(TOKEN_URL)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header(
            "user-agent",
            format!("claude-cli/{CLAUDE_CODE_VERSION} (external, cli)"),
        )
        .body(serde_json::to_vec(body)?)?;
    let mut response = http_client()?.send_blocking(request)?;
    let status = response.status().as_u16();
    let text = io::read_to_string(response.body_mut()).unwrap_or_default();
    Ok((status, text))
}

fn oauth_error(status: u16, body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let code = parsed.as_ref().and_then(|value| {
        value
            .get("error")
            .and_then(|error| error.as_str().or_else(|| error.get("type")?.as_str()))
    });
    let description = parsed.as_ref().and_then(|value| {
        value
            .get("error_description")
            .and_then(Value::as_str)
            .or_else(|| value.pointer("/error/message").and_then(Value::as_str))
    });
    match (code, description) {
        (Some(code), Some(description)) => {
            format!("Anthropic OAuth request failed ({status}): {code}: {description}")
        }
        (Some(code), None) => format!("Anthropic OAuth request failed ({status}): {code}"),
        _ => format!("Anthropic OAuth request failed ({status})"),
    }
}

fn into_oauth_tokens(
    response: TokenResponse,
    previous: Option<&OAuthTokens>,
) -> Result<OAuthTokens, AgentError> {
    if response.access_token.is_empty() {
        return Err(AgentError::Config {
            message: "Anthropic token response did not include an access token".into(),
        });
    }
    let refresh = response
        .refresh_token
        .filter(|token| !token.is_empty())
        .or_else(|| previous.map(|tokens| tokens.refresh.clone()))
        .ok_or_else(|| AgentError::Config {
            message: "Anthropic token response did not include a refresh token".into(),
        })?;
    let now = now_millis();
    let expires = response
        .expires_at
        .map(|expiry| {
            if expiry > 10_000_000_000 {
                expiry
            } else {
                expiry.saturating_mul(1000)
            }
        })
        .filter(|expiry| *expiry > now)
        .unwrap_or_else(|| {
            now.saturating_add(
                response
                    .expires_in
                    .unwrap_or(DEFAULT_EXPIRES_SECS)
                    .saturating_mul(1000),
            )
        });
    let refresh_expires = response
        .refresh_token_expires_in
        .map(|secs| now.saturating_add(secs.saturating_mul(1000)))
        .or_else(|| previous.and_then(|tokens| tokens.refresh_expires));
    Ok(OAuthTokens {
        access: response.access_token,
        refresh,
        expires,
        refresh_expires,
        account_id: None,
    })
}

pub(crate) fn build_oauth_resolved(tokens: &OAuthTokens) -> ResolvedAuth {
    ResolvedAuth {
        base_url: Some(API_ORIGIN.into()),
        headers: vec![("authorization".into(), format!("Bearer {}", tokens.access))],
    }
}

pub(crate) fn refresh_from_storage(
    store: &ProviderAccountStore,
    rejected_accesses: &[String],
) -> Result<OAuthTokens, AgentError> {
    store.refresh(
        RefreshReason::for_rejected(rejected_accesses),
        refresh_tokens,
    )
}

pub(crate) fn refresh_tokens(tokens: &OAuthTokens) -> Result<OAuthTokens, TokenError> {
    if tokens.refresh.is_empty() {
        return Err(
            AgentError::api(401, "Anthropic credentials do not include a refresh token").into(),
        );
    }
    debug!(
        expired = tokens.is_expired(),
        "refreshing Anthropic OAuth token"
    );
    let response = post_token(&RefreshRequest {
        grant_type: "refresh_token",
        refresh_token: &tokens.refresh,
        client_id: CLIENT_ID,
    })?;
    Ok(into_oauth_tokens(response, Some(tokens))?)
}

/// A browser login waiting for its redirect. It holds the PKCE verifier and
/// the exact redirect URI the code is exchanged with.
pub(crate) struct PendingOAuth {
    pub(crate) verifier: String,
    state: String,
    redirect_uri: String,
    listener: Option<TcpListener>,
    pub(crate) deadline: Instant,
}

pub(crate) fn begin(loopback: bool) -> Result<(Challenge, PendingOAuth), LoginError> {
    let (verifier, challenge) = pkce_pair()?;
    let state = random_token()?;
    let (listener, redirect_uri) = if loopback {
        let (listener, port) = bind_callback()?;
        (
            Some(listener),
            format!("http://{REDIRECT_URI_HOST}:{port}{REDIRECT_PATH}"),
        )
    } else {
        (None, PASTE_REDIRECT_URI.to_owned())
    };
    let authorize_url = build_authorize_url(&redirect_uri, &challenge, &state);
    let (deadline, expires_at) = expiry(CALLBACK_TIMEOUT);
    Ok((
        Challenge::Paste {
            authorize_url,
            redirect_uri: redirect_uri.clone(),
            expires_at,
        },
        PendingOAuth {
            verifier,
            state,
            redirect_uri,
            listener,
            deadline,
        },
    ))
}

pub(crate) fn finish(
    pending: &PendingOAuth,
    redirect: Redirect,
    cancel: &LoginCancel,
) -> Result<LoginCredential, LoginError> {
    let callback = match redirect {
        Redirect::Pasted(_) if Instant::now() >= pending.deadline => {
            return Err(LoginErrorKind::Expired.into());
        }
        Redirect::Pasted(pasted) => parse_callback_input(&pasted, &pending.state)?,
        Redirect::Callback if pending.listener.is_none() => {
            return Err(LoginErrorKind::NoCallbackListener.into());
        }
        Redirect::Callback => wait_for_callback(pending, None, cancel)?,
        Redirect::Lines(lines) => wait_for_callback(pending, Some(lines), cancel)?,
    };
    if callback.denied {
        return Err(LoginErrorKind::Denied.into());
    }
    let code = callback.code.ok_or(LoginErrorKind::NoCode)?;
    cancel.check()?;
    let response = post_token(&ExchangeRequest {
        grant_type: "authorization_code",
        code: &code,
        redirect_uri: &pending.redirect_uri,
        client_id: CLIENT_ID,
        code_verifier: &pending.verifier,
        state: &pending.state,
    })
    .map_err(AgentError::from)?;
    cancel.check()?;
    let tokens = into_oauth_tokens(response, None).map_err(|_| LoginErrorKind::InvalidResponse)?;
    let identity = fetch_identity(&tokens).unwrap_or_else(|error| {
        warn!(%error, "could not read the Anthropic account profile");
        AccountIdentity::default()
    });
    Ok(LoginCredential {
        secret: StoredSecret::OAuth(tokens),
        identity,
    })
}

/// Who `tokens` sign in as, from the OAuth profile.
fn fetch_identity(tokens: &OAuthTokens) -> Result<AccountIdentity, AgentError> {
    let request = Request::builder()
        .method("GET")
        .uri(format!("{API_ORIGIN}{}", super::PROFILE_PATH))
        .header("authorization", format!("Bearer {}", tokens.access))
        .header("anthropic-version", super::API_VERSION)
        .header("anthropic-beta", super::OAUTH_BETA)
        .header(
            "user-agent",
            format!("claude-cli/{CLAUDE_CODE_VERSION} (external, cli)"),
        )
        .body(Vec::new())?;
    let mut response = http_client()?.send_blocking(request)?;
    let status = response.status().as_u16();
    let text = io::read_to_string(response.body_mut()).unwrap_or_default();
    if status != 200 {
        return Err(AgentError::api(
            status,
            format!("Anthropic profile request failed ({status})"),
        ));
    }
    let profile: super::OauthProfile = serde_json::from_str(&text)?;
    Ok(super::profile_identity(&profile))
}

fn build_authorize_url(redirect_uri: &str, challenge: &str, state: &str) -> String {
    format!(
        "{AUTHORIZE_URL}?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        urlenc(CLIENT_ID),
        urlenc(redirect_uri),
        urlenc(SCOPES),
        urlenc(challenge),
        urlenc(state),
    )
}

fn bind_callback() -> Result<(TcpListener, u16), LoginError> {
    let bound = TcpListener::bind((REDIRECT_HOST, 0)).and_then(|listener| {
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok((listener, port))
    });
    bound.map_err(|error| {
        warn!(%error, "could not listen for the Anthropic OAuth callback");
        LoginErrorKind::CallbackServer.into()
    })
}

fn wait_for_callback(
    pending: &PendingOAuth,
    mut lines: Option<PastedLines>,
    cancel: &LoginCancel,
) -> Result<CallbackResult, LoginError> {
    loop {
        cancel.check()?;
        if Instant::now() >= pending.deadline {
            return Err(LoginErrorKind::Expired.into());
        }
        if let Some(lines) = &mut lines
            && let Some(pasted) = lines.next()
        {
            match parse_callback_input(&pasted, &pending.state) {
                Ok(result) => return Ok(result),
                Err(error) => lines.reject(&error),
            }
        }
        if let Some(listener) = &pending.listener
            && let Some(result) = accept_callback(listener, &pending.state)?
        {
            return Ok(result);
        }
        cancel.wait(ACCEPT_POLL);
    }
}

/// The callback a browser sent, when one arrived and carried this login's
/// state.
fn accept_callback(
    listener: &TcpListener,
    expected_state: &str,
) -> Result<Option<CallbackResult>, LoginError> {
    let mut stream = match listener.accept() {
        Ok((stream, _)) => stream,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(error) => {
            warn!(%error, "the Anthropic OAuth callback listener failed");
            return Err(LoginErrorKind::CallbackServer.into());
        }
    };
    let mut buffer = [0u8; 4096];
    stream.set_nonblocking(false).ok();
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let read = stream.read(&mut buffer).unwrap_or_default();
    let request = String::from_utf8_lossy(&buffer[..read]);
    let Some(target) = request.split_whitespace().nth(1) else {
        return Ok(None);
    };
    if target.split('?').next() != Some(REDIRECT_PATH) {
        let _ = write_http(&mut stream, 404, "Not found");
        return Ok(None);
    }
    match parse_callback_target(target, expected_state) {
        Ok(result) => {
            let _ = write_http(
                &mut stream,
                200,
                "Anthropic authorization received. You can close this tab.",
            );
            Ok(Some(result))
        }
        Err(_) => {
            let _ = write_http(&mut stream, 400, "Anthropic authorization state mismatch.");
            Ok(None)
        }
    }
}

fn write_http(stream: &mut impl Write, status: u16, message: &str) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Bad Request",
    };
    let body = format!("<html><body><h1>{message}</h1></body></html>");
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn parse_callback_target(target: &str, expected_state: &str) -> Result<CallbackResult, LoginError> {
    parse_callback_query(
        target.split_once('?').map_or("", |(_, query)| query),
        expected_state,
    )
}

fn parse_callback_input(input: &str, expected_state: &str) -> Result<CallbackResult, LoginError> {
    let value = input.trim();
    if let Some((code, state)) = value.split_once('#')
        && !code.is_empty()
        && !state.is_empty()
    {
        if percent_decode(state) != expected_state {
            return Err(LoginErrorKind::StateMismatch.into());
        }
        return Ok(CallbackResult {
            code: Some(percent_decode(code)),
            denied: false,
        });
    }
    let query = if let Some(index) = value.find('?') {
        &value[index + 1..]
    } else if value.contains('=') {
        value
    } else {
        return Err(LoginErrorKind::MalformedPaste.into());
    };
    parse_callback_query(query, expected_state)
}

fn parse_callback_query(query: &str, expected_state: &str) -> Result<CallbackResult, LoginError> {
    let mut code = None;
    let mut state = None;
    let mut denied = false;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "code" => code = Some(percent_decode(value)),
            "state" => state = Some(percent_decode(value)),
            "error" => denied = true,
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Err(LoginErrorKind::StateMismatch.into());
    }
    Ok(CallbackResult { code, denied })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = bytes.get(index + 1..index + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            output.push(value);
            index += 3;
            continue;
        }
        output.push(if bytes[index] == b'+' {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn pkce_pair() -> Result<(String, String), AgentError> {
    let verifier = random_token()?;
    Ok((verifier.clone(), pkce_challenge(&verifier)))
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token() -> Result<String, AgentError> {
    let mut buffer = [0u8; 32];
    getrandom::fill(&mut buffer).map_err(|error| AgentError::Config {
        message: format!("CSPRNG unavailable: {error}"),
    })?;
    Ok(URL_SAFE_NO_PAD.encode(buffer))
}

#[cfg(test)]
mod tests {
    use std::net::TcpStream;
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;

    use super::*;
    use test_case::test_case;

    const AUTH_CODE: &str = "auth-code";
    const EXPECTED_STATE: &str = "expected";
    const VERIFIER: &str = "verifier";
    const REDIRECT_URI: &str = "http://localhost:1234/callback";
    const DENIED_REDIRECT: &str =
        "http://localhost:1234/callback?error=access_denied&state=expected";
    const CANARY: &str = "canary-41b7";
    const LOGIN_END: u64 = 4_000_000_000_000;
    const LIFETIME: Duration = Duration::from_secs(60);

    fn pending(listener: Option<TcpListener>, deadline: Instant) -> PendingOAuth {
        PendingOAuth {
            verifier: VERIFIER.into(),
            state: EXPECTED_STATE.into(),
            redirect_uri: REDIRECT_URI.into(),
            listener,
            deadline,
        }
    }

    fn live(listener: Option<TcpListener>) -> PendingOAuth {
        pending(listener, Instant::now() + LIFETIME)
    }

    fn kind<T>(result: Result<T, LoginError>) -> LoginErrorKind {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error.kind().clone(),
        }
    }

    #[test]
    fn authorization_url_contains_required_fields() {
        let url = build_authorize_url("http://localhost:1234/callback", "challenge", "state");
        assert!(url.starts_with(AUTHORIZE_URL));
        assert!(url.contains("code=true"));
        assert!(url.contains(&format!("client_id={CLIENT_ID}")));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1234%2Fcallback"));
        assert!(url.contains("code_challenge=challenge"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state"));
        assert!(url.contains("user%3Ainference"));
    }

    #[test]
    fn pkce_matches_rfc_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifier_and_state_are_independent_random_values() {
        let (verifier, challenge) = pkce_pair().unwrap();
        let state = random_token().unwrap();
        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge.len(), 43);
        assert_eq!(state.len(), 43);
        assert_ne!(verifier, state);
    }

    #[test_case("http://localhost:1234/callback?code=auth-code&state=expected"; "redirect_url")]
    #[test_case("auth-code#expected"; "code_and_state")]
    fn callback_input_is_accepted(input: &str) {
        let parsed = parse_callback_input(input, EXPECTED_STATE).unwrap();
        assert_eq!(parsed.code.as_deref(), Some(AUTH_CODE));
        assert!(!parsed.denied);
    }

    #[test_case("http://localhost:1234/callback?code=auth-code&state=wrong"; "redirect_url")]
    #[test_case("auth-code#wrong"; "code_and_state")]
    fn callback_input_requires_matching_state(input: &str) {
        assert_eq!(
            kind(parse_callback_input(input, EXPECTED_STATE)),
            LoginErrorKind::StateMismatch
        );
    }

    #[test_case("http://localhost:1234/callback?code=auth-code&state=wrong"; "redirect_url")]
    #[test_case("auth-code#wrong"; "code_and_state")]
    fn a_pasted_answer_for_another_login_is_refused_and_the_login_stays(input: &str) {
        let login = live(None);
        let cancel = LoginCancel::default();

        let result = finish(&login, Redirect::Pasted(input.into()), &cancel);
        assert_eq!(kind(result), LoginErrorKind::StateMismatch);

        let result = finish(&login, Redirect::Pasted(DENIED_REDIRECT.into()), &cancel);
        assert_eq!(kind(result), LoginErrorKind::Denied);
    }

    #[test]
    fn a_pasted_denial_never_echoes_its_error_text() {
        let pasted = format!("{REDIRECT_URI}?error={CANARY}&state={EXPECTED_STATE}");

        let error = finish(
            &live(None),
            Redirect::Pasted(pasted),
            &LoginCancel::default(),
        )
        .err()
        .unwrap();

        assert_eq!(error.kind(), &LoginErrorKind::Denied);
        assert!(!format!("{error} {error:?}").contains(CANARY));
    }

    #[test]
    fn a_paste_after_expiry_is_refused() {
        let result = finish(
            &pending(None, Instant::now()),
            Redirect::Pasted(DENIED_REDIRECT.into()),
            &LoginCancel::default(),
        );

        assert_eq!(kind(result), LoginErrorKind::Expired);
    }

    #[test]
    fn waiting_needs_a_listener() {
        let result = finish(&live(None), Redirect::Callback, &LoginCancel::default());

        assert_eq!(kind(result), LoginErrorKind::NoCallbackListener);
    }

    #[test]
    fn a_paste_only_login_binds_no_listener() {
        let (challenge, pending) = begin(false).unwrap();

        assert!(pending.listener.is_none());
        assert_eq!(pending.redirect_uri, PASTE_REDIRECT_URI);
        assert!(matches!(
            challenge,
            Challenge::Paste { redirect_uri, .. } if redirect_uri == PASTE_REDIRECT_URI
        ));
    }

    #[test]
    fn cancelling_stops_the_callback_wait() {
        let cancel = LoginCancel::default();
        cancel.cancel();
        let (listener, _) = bind_callback().unwrap();

        let result = finish(&live(Some(listener)), Redirect::Callback, &cancel);

        assert_eq!(kind(result), LoginErrorKind::Cancelled);
    }

    #[test]
    fn pasted_lines_that_fail_are_reported_and_the_next_one_counts() {
        let (sender, lines) = mpsc::channel();
        let rejected = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&rejected);
        sender.send("auth-code#wrong".to_owned()).unwrap();
        sender.send(DENIED_REDIRECT.to_owned()).unwrap();
        let lines = PastedLines::new(lines, move |error| {
            seen.lock().unwrap().push(error.kind().clone());
        });

        let result = finish(&live(None), Redirect::Lines(lines), &LoginCancel::default());

        assert_eq!(kind(result), LoginErrorKind::Denied);
        assert_eq!(*rejected.lock().unwrap(), [LoginErrorKind::StateMismatch]);
    }

    #[test]
    fn a_browser_callback_completes_the_wait() {
        let (listener, _) = bind_callback().unwrap();
        let address = listener.local_addr().unwrap();
        let login = live(Some(listener));
        let browser = thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            write!(
                stream,
                "GET /callback?error=access_denied&state={EXPECTED_STATE} HTTP/1.1\r\n\r\n"
            )
            .unwrap();
            io::read_to_string(stream).unwrap()
        });

        let result = finish(&login, Redirect::Callback, &LoginCancel::default());

        assert_eq!(kind(result), LoginErrorKind::Denied);
        assert!(browser.join().unwrap().starts_with("HTTP/1.1 200 OK"));
    }

    fn stored_tokens() -> OAuthTokens {
        OAuthTokens {
            access: "old-access".into(),
            refresh: "old-refresh".into(),
            expires: 0,
            refresh_expires: Some(LOGIN_END),
            account_id: None,
        }
    }

    #[test]
    fn a_sparse_refresh_response_keeps_the_refresh_token_and_the_end_of_the_login() {
        let response = serde_json::from_str(r#"{"access_token":"new-access","expires_in":60}"#);

        let tokens = into_oauth_tokens(response.unwrap(), Some(&stored_tokens())).unwrap();

        assert_eq!(tokens.refresh, "old-refresh");
        assert_eq!(tokens.refresh_expires, Some(LOGIN_END));
    }

    #[test]
    fn a_token_response_says_when_the_login_ends() {
        let response = serde_json::from_str(
            r#"{"access_token":"a","refresh_token":"r","expires_in":60,"refresh_token_expires_in":3600}"#,
        );
        let before = now_millis();

        let tokens = into_oauth_tokens(response.unwrap(), Some(&stored_tokens())).unwrap();

        let ends = before + 3_600_000..=now_millis() + 3_600_000;
        assert!(ends.contains(&tokens.refresh_expires.unwrap()));
    }

    #[test]
    fn token_requests_use_expected_json_fields() {
        let exchange = serde_json::to_value(ExchangeRequest {
            grant_type: "authorization_code",
            code: "code",
            redirect_uri: "http://localhost:1234/callback",
            client_id: CLIENT_ID,
            code_verifier: "verifier",
            state: "state",
        })
        .unwrap();
        assert_eq!(exchange["client_id"], CLIENT_ID);
        assert_eq!(exchange["state"], "state");
        assert_eq!(exchange["code_verifier"], "verifier");

        let refresh = serde_json::to_value(RefreshRequest {
            grant_type: "refresh_token",
            refresh_token: "refresh",
            client_id: CLIENT_ID,
        })
        .unwrap();
        assert!(refresh.get("scope").is_none());
        assert_eq!(refresh["refresh_token"], "refresh");
    }
}
