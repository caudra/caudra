use std::io::{self, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::str;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use std::{env, fs};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_config::client::HttpClient;
use caudra_storage::accounts::{AccountIdentity, StoredSecret};
use caudra_storage::auth::{OAuthTokens, now_millis};
use http::Request;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{debug, error, warn};

use crate::AgentError;
use crate::accounts::login_flow::{
    CatalogRefresh, Challenge, DevicePolling, FinishedLogin, LOGIN_EXPIRED, LoginCancel,
    NO_CALLBACK_LISTENER, PastedLines, Poll, Redirect, SystemClock, config_error, expiry,
    poll_device,
};
use crate::accounts::{AccountSecret, LoginCredential};
use crate::providers::oauth::{AccountStore, RefreshReason, jwt_claims};
use crate::providers::{ResolvedAuth, exchange_client, urlenc};

use super::catalog;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TOKEN_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_TIMEOUT: Duration = Duration::from_secs(300);
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);
const ACCEPT_POLL: Duration = Duration::from_millis(100);
const DEFAULT_EXPIRES_SECS: u64 = 3600;
const GROK_CLI_DEFAULT_TTL_MS: u64 = 6 * 60 * 60 * 1000;
const MS_THRESHOLD: f64 = 10_000_000_000.0;

pub(crate) const PROVIDER: &str = "xai";
pub(crate) const API_KEY_ENV: &str = "XAI_API_KEY";
pub(crate) const TOKEN_AUTH: &str = "xai-grok-cli";
pub(crate) const AUTHENTICATE_RESPONSE: &str = "authenticate-response";
pub(crate) const CLIENT_IDENTIFIER: &str = "caudra";
pub(crate) const CLI_BASE_URL: &str = "https://cli-chat-proxy.grok.com/v1";
/// Sent as `x-grok-client-version`. The CLI proxy reads it as a Grok Build
/// release and answers 426 below the minimum it serves, so this has to move
/// when xAI raises that minimum: 1.0.13 was the floor in October 2026.
pub(crate) const GROK_BUILD_VERSION: &str = "1.0.50";
pub(crate) const CLIENT_VERSION_ENV: &str = "CAUDRA_XAI_CLIENT_VERSION";

const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const ISSUER: &str = "https://auth.x.ai";
const AUTHORIZE_URL: &str = "https://auth.x.ai/oauth2/authorize";
const DEVICE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access conversations:read conversations:write";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const REDIRECT_HOST: &str = "127.0.0.1";
const REDIRECT_PORT: u16 = 56121;
const REDIRECT_PATH: &str = "/callback";
const GROK_AUTH_REL: &str = ".grok/auth.json";
const GROK_SCOPE_PREFIX: &str = "https://auth.x.ai::";
const GROK_LEGACY_SCOPE: &str = "https://accounts.x.ai/sign-in";
const DEVICE_DEFAULT_INTERVAL_SECS: u64 = 5;
const DEVICE_MIN_INTERVAL_SECS: u64 = 1;
const DEVICE_SLOW_DOWN_SECS: u64 = 5;
const MAX_USER_CODE_LEN: usize = 128;
const MAX_DEVICE_CODE_LEN: usize = 4096;
const MAX_VERIFICATION_URI_LEN: usize = 2048;
const MAX_DEVICE_EXPIRY_SECS: u64 = 24 * 60 * 60;
const SUBJECT_CLAIM: &str = "sub";
const EMAIL_CLAIM: &str = "email";

const NOT_AUTHENTICATED: &str = "not authenticated, run `caudra auth login xai` or set XAI_API_KEY";
const DEVICE_TIMEOUT: &str = "xAI device authorization timed out";
const DEVICE_DENIED: &str = "xAI device authorization was denied";
const DEVICE_EXPIRED: &str = "xAI device authorization expired; run `caudra auth login xai` again";
const CALLBACK_TIMEOUT_MSG: &str = "timed out waiting for xAI OAuth callback";
const STATE_MISMATCH: &str = "xAI authorization failed: state mismatch";
const RAW_CODE_MSG: &str = "raw xAI authorization codes are not accepted; paste the complete redirect URL containing both code and state";

static CLIENT_VERSION: LazyLock<String> = LazyLock::new(|| {
    let Some(raw) = env::var_os(CLIENT_VERSION_ENV) else {
        return GROK_BUILD_VERSION.into();
    };
    match raw.to_str().and_then(client_version_override) {
        Some(version) => version.into(),
        None => {
            warn!(
                env = CLIENT_VERSION_ENV,
                fallback = GROK_BUILD_VERSION,
                "ignoring an xAI client version that is not one printable ASCII token"
            );
            GROK_BUILD_VERSION.into()
        }
    }
});

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct DeviceTokenError {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    interval: Option<u64>,
}

fn http_client(timeout: Duration) -> Result<HttpClient, AgentError> {
    exchange_client(
        &caudra_config::https_proxy_route(),
        CONNECT_TIMEOUT,
        timeout,
    )
    .map_err(|e| AgentError::Config {
        message: format!("http client: {e}"),
    })
}

fn oauth_form_headers() -> Vec<(&'static str, String)> {
    vec![
        ("content-type", "application/x-www-form-urlencoded".into()),
        ("accept", "application/json".into()),
        ("user-agent", crate::providers::user_agent().into()),
        ("x-grok-client-version", client_version().into()),
        ("x-grok-client-surface", "cli".into()),
    ]
}

pub(crate) fn client_version() -> &'static str {
    &CLIENT_VERSION
}

fn client_version_override(raw: &str) -> Option<&str> {
    let version = raw.trim();
    (!version.is_empty() && version.bytes().all(|b| b.is_ascii_graphic())).then_some(version)
}

fn post_form(url: &str, body: &str, timeout: Duration) -> Result<(u16, String), AgentError> {
    if url != TOKEN_URL && url != DEVICE_URL {
        return Err(AgentError::Config {
            message: "refusing to send xAI credentials to an untrusted endpoint".into(),
        });
    }
    let client = http_client(timeout)?;
    let mut builder = Request::builder().method("POST").uri(url);
    for (key, value) in oauth_form_headers() {
        builder = builder.header(key, value);
    }
    let request = builder.body(body.as_bytes().to_vec())?;
    let mut resp = client
        .send_blocking(request)
        .map_err(|e| AgentError::Config {
            message: format!("xAI OAuth request: {e}"),
        })?;
    let status = resp.status().as_u16();
    let text = io::read_to_string(resp.body_mut()).unwrap_or_default();
    Ok((status, text))
}

fn into_oauth_tokens(
    resp: TokenResponse,
    fallback_refresh: Option<String>,
) -> Result<OAuthTokens, AgentError> {
    let refresh = resp
        .refresh_token
        .filter(|s| !s.is_empty())
        .or(fallback_refresh)
        .ok_or_else(|| AgentError::Config {
            message: "xAI token response did not include a refresh token".into(),
        })?;
    let expires = now_millis() + resp.expires_in.unwrap_or(DEFAULT_EXPIRES_SECS) * 1000;
    Ok(OAuthTokens {
        access: resp.access_token,
        refresh,
        expires,
        account_id: None,
    })
}

pub(crate) fn refresh_tokens(tokens: &OAuthTokens) -> Result<OAuthTokens, AgentError> {
    if tokens.refresh.is_empty() {
        return Err(AgentError::Config {
            message: "xAI credentials are expired and do not include a refresh token".into(),
        });
    }
    debug!(expired = tokens.is_expired(), "refreshing xAI OAuth tokens");

    let form_body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        urlenc(&tokens.refresh),
        urlenc(CLIENT_ID),
    );
    let (status, body_text) = post_form(TOKEN_URL, &form_body, TOKEN_EXCHANGE_TIMEOUT)?;
    if status != 200 {
        return Err(AgentError::Config {
            message: format!("xAI token refresh failed ({status}): {body_text}"),
        });
    }
    let token_resp: TokenResponse = serde_json::from_str(&body_text)?;
    into_oauth_tokens(token_resp, Some(tokens.refresh.clone()))
}

fn oauth_headers(access: &str) -> Vec<(String, String)> {
    vec![
        ("authorization".into(), format!("Bearer {access}")),
        ("x-xai-token-auth".into(), TOKEN_AUTH.into()),
        (
            "x-authenticateresponse".into(),
            AUTHENTICATE_RESPONSE.into(),
        ),
        ("x-grok-client-identifier".into(), CLIENT_IDENTIFIER.into()),
        ("x-grok-client-version".into(), client_version().into()),
        ("x-grok-client-mode".into(), client_mode().into()),
    ]
}

fn client_mode() -> &'static str {
    if io::IsTerminal::is_terminal(&io::stdin()) && io::IsTerminal::is_terminal(&io::stdout()) {
        "interactive"
    } else {
        "headless"
    }
}

pub(crate) fn build_oauth_resolved(tokens: &OAuthTokens) -> ResolvedAuth {
    ResolvedAuth {
        base_url: Some(CLI_BASE_URL.into()),
        headers: oauth_headers(&tokens.access),
    }
}

/// The auth `secret` signs in with: the CLI proxy over a login, the public
/// API over a key.
pub(crate) fn account_auth(secret: &AccountSecret) -> Result<ResolvedAuth, AgentError> {
    match secret {
        AccountSecret::OAuth(tokens) => Ok(build_oauth_resolved(tokens)),
        AccountSecret::ApiKey { key, .. } => Ok(ResolvedAuth::bearer(key)),
        AccountSecret::Keyless => Err(AgentError::Config {
            message: NOT_AUTHENTICATED.into(),
        }),
    }
}

pub(crate) fn refresh_from_storage(
    store: &AccountStore,
    rejected_accesses: &[String],
) -> Result<OAuthTokens, AgentError> {
    store.refresh(
        RefreshReason::for_rejected(rejected_accesses),
        refresh_tokens,
    )
}

/// Who a login signs in as, when its access token carries the claims.
fn login_identity(tokens: &OAuthTokens) -> AccountIdentity {
    let claims = jwt_claims(&tokens.access);
    let claim = |name: &str| {
        claims
            .as_ref()
            .and_then(|claims| claims.get(name)?.as_str().map(str::to_owned))
    };
    AccountIdentity {
        subject: claim(SUBJECT_CLAIM),
        email: claim(EMAIL_CLAIM),
        ..AccountIdentity::default()
    }
}

/// Signs in with tokens found elsewhere, refreshing them first when they
/// have expired.
pub(crate) fn adopt(tokens: OAuthTokens) -> Result<FinishedLogin, AgentError> {
    let tokens = if tokens.is_expired() {
        refresh_tokens(&tokens)?
    } else {
        tokens
    };
    Ok(signed_in(tokens))
}

fn signed_in(tokens: OAuthTokens) -> FinishedLogin {
    let catalog = match catalog::refresh(&tokens.access) {
        Ok(models) => CatalogRefresh::Loaded(models.len()),
        Err(e) => {
            warn!(error = %e, "xAI catalog refresh failed after login");
            CatalogRefresh::Fallback
        }
    };
    FinishedLogin {
        credential: LoginCredential {
            identity: login_identity(&tokens),
            secret: StoredSecret::OAuth(tokens),
        },
        catalog: Some(catalog),
    }
}

/// Whether this session is better served by a device code than by a
/// browser on this machine.
pub(crate) fn prefer_device() -> bool {
    env::var_os("SSH_CONNECTION").is_some()
        || env::var_os("SSH_CLIENT").is_some()
        || env::var_os("SSH_TTY").is_some()
        || env::var_os("WSL_DISTRO_NAME").is_some()
        || env::var_os("WSL_INTEROP").is_some()
        || env::var_os("container").is_some()
        || env::var_os("KUBERNETES_SERVICE_HOST").is_some()
        || env::var_os("CODESPACES").is_some()
        || env::var_os("REMOTE_CONTAINERS").is_some()
        || env::var_os("DEVCONTAINER").is_some()
        || !io::IsTerminal::is_terminal(&io::stdin())
}

/// A device login waiting for approval. `device_code` is its secret.
pub(crate) struct PendingDevice {
    device: DeviceCodeResponse,
    deadline: Instant,
}

pub(crate) fn begin_device() -> Result<(Challenge, PendingDevice), AgentError> {
    let device = request_device_code()?;
    let lifetime = Duration::from_secs(
        device
            .expires_in
            .unwrap_or(POLL_TIMEOUT.as_secs())
            .min(MAX_DEVICE_EXPIRY_SECS)
            .min(POLL_TIMEOUT.as_secs()),
    );
    let (deadline, expires_at) = expiry(lifetime);
    Ok((
        Challenge::DeviceCode {
            verification_uri: device.verification_uri.clone(),
            user_code: device.user_code.clone(),
            expires_at,
            interval: device_interval(&device),
        },
        PendingDevice { device, deadline },
    ))
}

pub(crate) fn finish_device(
    pending: &PendingDevice,
    cancel: &LoginCancel,
) -> Result<FinishedLogin, AgentError> {
    let tokens = poll_device_token(pending, cancel).inspect_err(|e| {
        error!(error = %e, "xAI device authorization failed");
    })?;
    Ok(signed_in(tokens))
}

fn device_interval(device: &DeviceCodeResponse) -> Duration {
    Duration::from_secs(
        device
            .interval
            .unwrap_or(DEVICE_DEFAULT_INTERVAL_SECS)
            .max(DEVICE_MIN_INTERVAL_SECS),
    )
}

fn request_device_code() -> Result<DeviceCodeResponse, AgentError> {
    let form_body = format!(
        "client_id={}&scope={}&referrer={}",
        urlenc(CLIENT_ID),
        urlenc(SCOPE),
        urlenc(CLIENT_IDENTIFIER),
    );
    let (status, body_text) = post_form(DEVICE_URL, &form_body, TOKEN_EXCHANGE_TIMEOUT)?;
    if status == 404 {
        return Err(AgentError::Config {
            message: "xAI device authorization is not available; choose browser login".into(),
        });
    }
    if status != 200 {
        return Err(AgentError::Config {
            message: format!("xAI device authorization request failed ({status}): {body_text}"),
        });
    }
    let device: DeviceCodeResponse = serde_json::from_str(&body_text)?;
    validate_device_challenge(&device)?;
    Ok(device)
}

fn validate_device_challenge(device: &DeviceCodeResponse) -> Result<(), AgentError> {
    if device.device_code.is_empty() || device.device_code.len() > MAX_DEVICE_CODE_LEN {
        return Err(AgentError::Config {
            message: "xAI device authorization response had an invalid schema".into(),
        });
    }
    if device.user_code.is_empty()
        || device.user_code.len() > MAX_USER_CODE_LEN
        || !device
            .user_code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(AgentError::Config {
            message: "xAI device authorization response had an invalid schema".into(),
        });
    }
    if !valid_verification_uri(&device.verification_uri, &device.device_code) {
        return Err(AgentError::Config {
            message: "xAI device authorization response had an invalid schema".into(),
        });
    }
    Ok(())
}

pub(crate) fn valid_verification_uri(uri: &str, device_code: &str) -> bool {
    if uri.is_empty() || uri.len() > MAX_VERIFICATION_URI_LEN {
        return false;
    }
    let Ok(parsed) = url_origin(uri) else {
        return false;
    };
    if parsed != ISSUER && parsed != "https://accounts.x.ai" {
        return false;
    }
    !uri.contains(device_code)
}

fn url_origin(uri: &str) -> Result<String, ()> {
    let rest = uri.strip_prefix("https://").ok_or(())?;
    let host = rest.split(['/', '?', '#']).next().ok_or(())?;
    if host.is_empty() || host.contains('@') {
        return Err(());
    }
    Ok(format!("https://{host}"))
}

fn poll_device_token(
    pending: &PendingDevice,
    cancel: &LoginCancel,
) -> Result<OAuthTokens, AgentError> {
    let form_body = format!(
        "grant_type={}&device_code={}&client_id={}",
        urlenc(DEVICE_GRANT),
        urlenc(&pending.device.device_code),
        urlenc(CLIENT_ID),
    );
    let polling = DevicePolling {
        deadline: pending.deadline,
        interval: device_interval(&pending.device),
        margin: Duration::ZERO,
    };
    poll_device(&SystemClock, cancel, polling, DEVICE_EXPIRED, |interval| {
        let (status, body_text) = post_form(TOKEN_URL, &form_body, TOKEN_EXCHANGE_TIMEOUT)?;
        if status == 200 {
            let token_resp: TokenResponse = serde_json::from_str(&body_text)?;
            return into_oauth_tokens(token_resp, None).map(Poll::Ready);
        }

        let parsed: DeviceTokenError =
            serde_json::from_str(&body_text).unwrap_or(DeviceTokenError {
                error: None,
                interval: None,
            });
        match parsed.error.as_deref() {
            Some("authorization_pending") => Ok(Poll::Pending),
            Some("slow_down") => {
                let stepped = interval.as_secs() + DEVICE_SLOW_DOWN_SECS;
                Ok(Poll::SlowDown(Duration::from_secs(
                    parsed.interval.unwrap_or(stepped).max(stepped),
                )))
            }
            Some("access_denied" | "authorization_denied") => Err(AgentError::Config {
                message: DEVICE_DENIED.into(),
            }),
            Some("expired_token") => Err(AgentError::Config {
                message: DEVICE_EXPIRED.into(),
            }),
            Some(_) if status == 400 || status == 401 || status == 403 => Err(AgentError::Config {
                message: format!("xAI device authorization failed ({status}): {body_text}"),
            }),
            _ if status == 408 || status == 429 || status >= 500 => Ok(Poll::Pending),
            _ => Err(AgentError::Config {
                message: DEVICE_TIMEOUT.into(),
            }),
        }
    })
}

/// A browser login waiting for its redirect. It holds the PKCE verifier and
/// the exact redirect URI the code is exchanged with.
pub(crate) struct PendingBrowser {
    verifier: String,
    state: String,
    redirect_uri: String,
    listener: Option<TcpListener>,
    deadline: Instant,
}

pub(crate) fn begin_browser(loopback: bool) -> Result<(Challenge, PendingBrowser), AgentError> {
    let (verifier, challenge) = pkce_pair()?;
    let state = random_token()?;
    let nonce = random_token()?;
    let listener = bind_callback()?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://{REDIRECT_HOST}:{port}{REDIRECT_PATH}");

    let authorize_url = format!(
        "{AUTHORIZE_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&nonce={}",
        urlenc(CLIENT_ID),
        urlenc(&redirect_uri),
        urlenc(SCOPE),
        urlenc(&challenge),
        urlenc(&state),
        urlenc(&nonce),
    );
    let (deadline, expires_at) = expiry(CALLBACK_TIMEOUT);
    Ok((
        Challenge::Paste {
            authorize_url,
            redirect_uri: redirect_uri.clone(),
            expires_at,
        },
        PendingBrowser {
            verifier,
            state,
            redirect_uri,
            listener: loopback.then_some(listener),
            deadline,
        },
    ))
}

pub(crate) fn finish_browser(
    pending: &PendingBrowser,
    redirect: Redirect,
    cancel: &LoginCancel,
) -> Result<FinishedLogin, AgentError> {
    let callback = match redirect {
        Redirect::Pasted(_) if Instant::now() >= pending.deadline => {
            return Err(config_error(LOGIN_EXPIRED));
        }
        Redirect::Pasted(pasted) => parse_callback_input(&pasted, &pending.state)?,
        Redirect::Callback if pending.listener.is_none() => {
            return Err(config_error(NO_CALLBACK_LISTENER));
        }
        Redirect::Callback => wait_for_callback(pending, None, cancel)?,
        Redirect::Lines(lines) => wait_for_callback(pending, Some(lines), cancel)?,
    };
    if let Some(error) = callback.error {
        return Err(AgentError::Config {
            message: format!("xAI authorization failed: {error}"),
        });
    }
    let code = callback.code.ok_or_else(|| AgentError::Config {
        message: "xAI authorization failed: no authorization code returned".into(),
    })?;

    let form_body = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
        urlenc(&code),
        urlenc(&pending.redirect_uri),
        urlenc(CLIENT_ID),
        urlenc(&pending.verifier),
    );
    let (status, body_text) = post_form(TOKEN_URL, &form_body, TOKEN_EXCHANGE_TIMEOUT)?;
    if status != 200 {
        return Err(AgentError::Config {
            message: format!("xAI token exchange failed ({status}): {body_text}"),
        });
    }
    let token_resp: TokenResponse = serde_json::from_str(&body_text)?;
    Ok(signed_in(into_oauth_tokens(token_resp, None)?))
}

#[derive(Debug)]
struct CallbackResult {
    code: Option<String>,
    error: Option<String>,
}

fn bind_callback() -> Result<TcpListener, AgentError> {
    TcpListener::bind((REDIRECT_HOST, REDIRECT_PORT))
        .or_else(|_| TcpListener::bind((REDIRECT_HOST, 0)))
        .and_then(|listener| {
            listener.set_nonblocking(true)?;
            Ok(listener)
        })
        .map_err(|e| AgentError::Config {
            message: format!("xAI OAuth callback server: {e}"),
        })
}

/// Waits for the browser's callback, or for the first pasted line, which
/// ends the wait whether it parses or not.
fn wait_for_callback(
    pending: &PendingBrowser,
    lines: Option<PastedLines>,
    cancel: &LoginCancel,
) -> Result<CallbackResult, AgentError> {
    loop {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        if Instant::now() >= pending.deadline {
            return Err(AgentError::Config {
                message: CALLBACK_TIMEOUT_MSG.into(),
            });
        }
        if let Some(pasted) = lines.as_ref().and_then(PastedLines::next) {
            return parse_callback_input(&pasted, &pending.state);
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
) -> Result<Option<CallbackResult>, AgentError> {
    let mut stream = match listener.accept() {
        Ok((stream, _)) => stream,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(e) => {
            return Err(AgentError::Config {
                message: format!("xAI OAuth callback: {e}"),
            });
        }
    };
    let mut buf = [0u8; 4096];
    stream.set_nonblocking(false).ok();
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let n = std::io::Read::read(&mut stream, &mut buf).unwrap_or(0);
    let request = String::from_utf8_lossy(&buf[..n]);
    let Some(target) = request.split_whitespace().nth(1) else {
        return Ok(None);
    };
    if !target.starts_with(REDIRECT_PATH) {
        let _ = write_http(&mut stream, 404, "text/plain; charset=utf-8", "Not found");
        return Ok(None);
    }
    match parse_callback_target(target, expected_state) {
        Ok(result) => {
            let html = if result.error.is_some() {
                "<html><body><h1>xAI authorization failed.</h1>You can close this tab.</body></html>"
            } else {
                "<html><body><h1>xAI authorization received.</h1>You can close this tab.</body></html>"
            };
            let _ = write_http(&mut stream, 200, "text/html; charset=utf-8", html);
            Ok(Some(result))
        }
        Err(_) => {
            let _ = write_http(
                &mut stream,
                400,
                "text/html; charset=utf-8",
                "<html><body><h1>xAI authorization state mismatch.</h1>Please return to caudra and try again.</body></html>",
            );
            Ok(None)
        }
    }
}

fn write_http(
    stream: &mut impl Write,
    status: u16,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} {}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        if status == 200 {
            "OK"
        } else if status == 404 {
            "Not Found"
        } else {
            "Bad Request"
        },
        body.len(),
    )
}

fn parse_callback_target(target: &str, expected_state: &str) -> Result<CallbackResult, AgentError> {
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    parse_callback_query(query, expected_state)
}

fn parse_callback_input(input: &str, expected_state: &str) -> Result<CallbackResult, AgentError> {
    let value = input.trim();
    if value.is_empty() {
        return Err(AgentError::Config {
            message: "empty xAI OAuth callback".into(),
        });
    }
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && value.len() >= 20
    {
        return Err(AgentError::Config {
            message: RAW_CODE_MSG.into(),
        });
    }
    let query = if let Some(idx) = value.find('?') {
        &value[idx + 1..]
    } else if value.contains('=') {
        value
    } else {
        return Err(AgentError::Config {
            message: "ignored pasted xAI OAuth input because it was not a complete redirect URL"
                .into(),
        });
    };
    parse_callback_query(query, expected_state)
}

fn parse_callback_query(query: &str, expected_state: &str) -> Result<CallbackResult, AgentError> {
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = percent_decode(value);
        match key {
            "code" => code = Some(decoded),
            "state" => state = Some(decoded),
            "error" => error = Some(decoded),
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Err(AgentError::Config {
            message: STATE_MISMATCH.into(),
        });
    }
    Ok(CallbackResult { code, error })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3).and_then(|b| str::from_utf8(b).ok())
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            out.push(value);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn pkce_pair() -> Result<(String, String), AgentError> {
    let verifier = random_token()?;
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    Ok((verifier, challenge))
}

fn random_token() -> Result<String, AgentError> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| AgentError::Config {
        message: format!("CSPRNG unavailable: {e}"),
    })?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

pub(crate) fn grok_cli_credentials() -> Option<OAuthTokens> {
    let path = grok_auth_path()?;
    let data: serde_json::Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    parse_grok_auth(&data)
}

fn grok_auth_path() -> Option<PathBuf> {
    Some(caudra_storage::paths::home()?.join(GROK_AUTH_REL))
}

pub(crate) fn parse_grok_auth(data: &serde_json::Value) -> Option<OAuthTokens> {
    let scoped_key = format!("{GROK_SCOPE_PREFIX}{CLIENT_ID}");
    if let Some(oidc) = data.get(&scoped_key).and_then(|v| v.as_object())
        && let Some(tokens) = tokens_from_grok_object(oidc)
    {
        return Some(tokens);
    }
    if let Some(legacy) = data.get(GROK_LEGACY_SCOPE).and_then(|v| v.as_object())
        && let Some(access) = first_string_field(legacy, &["key", "access_token", "token"])
    {
        return Some(OAuthTokens {
            access,
            refresh: String::new(),
            expires: now_millis() + GROK_CLI_DEFAULT_TTL_MS,
            account_id: None,
        });
    }
    if let Some(access) = data
        .get("access_token")
        .or_else(|| data.get("token"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Some(OAuthTokens {
            access: access.to_string(),
            refresh: data
                .get("refresh_token")
                .or_else(|| data.get("refresh"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            expires: parse_expiry(data.get("expires_at").or_else(|| data.get("expires")))
                .unwrap_or_else(|| now_millis() + GROK_CLI_DEFAULT_TTL_MS),
            account_id: None,
        });
    }
    None
}

fn tokens_from_grok_object(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<OAuthTokens> {
    let access = first_string_field(obj, &["key", "access_token", "token"])?;
    Some(OAuthTokens {
        access,
        refresh: first_string_field(obj, &["refresh_token", "refresh"]).unwrap_or_default(),
        expires: parse_expiry(obj.get("expires_at"))
            .unwrap_or_else(|| now_millis() + GROK_CLI_DEFAULT_TTL_MS),
        account_id: None,
    })
}

fn first_string_field(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_expiry(value: Option<&serde_json::Value>) -> Option<u64> {
    let value = value?;
    if let Some(n) = value.as_f64() {
        return Some(normalize_epoch_ms(n));
    }
    let s = value.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<f64>() {
        return Some(normalize_epoch_ms(n));
    }
    s.parse::<jiff::Timestamp>()
        .ok()
        .map(|ts| u64::try_from(ts.as_millisecond()).unwrap_or(0))
}

fn normalize_epoch_ms(value: f64) -> u64 {
    if value > MS_THRESHOLD {
        value as u64
    } else {
        (value * 1000.0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::oauth::unsigned_jwt;
    use test_case::test_case;

    const SUBJECT: &str = "user-42";
    const EMAIL: &str = "jane@example.com";
    const OPAQUE_ACCESS: &str = "opaque-access-token";
    const VERIFIER: &str = "verifier";
    const STATE: &str = "state";
    const REDIRECT_URI: &str = "http://127.0.0.1:56121/callback";
    const LIFETIME: Duration = Duration::from_secs(60);

    #[test]
    fn parse_grok_oidc_scope() {
        let data = serde_json::json!({
            "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
                "key": "access-1",
                "refresh_token": "refresh-1",
                "expires_at": 9_999_999_999_000u64
            }
        });
        let tokens = parse_grok_auth(&data).unwrap();
        assert_eq!(tokens.access, "access-1");
        assert_eq!(tokens.refresh, "refresh-1");
        assert_eq!(tokens.expires, 9_999_999_999_000);
    }

    #[test]
    fn parse_grok_legacy_scope() {
        let data = serde_json::json!({
            "https://accounts.x.ai/sign-in": { "key": "legacy-access" }
        });
        let tokens = parse_grok_auth(&data).unwrap();
        assert_eq!(tokens.access, "legacy-access");
        assert!(tokens.refresh.is_empty());
    }

    #[test]
    fn parse_grok_top_level_tokens() {
        let data = serde_json::json!({
            "access_token": "top-access",
            "refresh_token": "top-refresh",
            "expires": "2000000000"
        });
        let tokens = parse_grok_auth(&data).unwrap();
        assert_eq!(tokens.access, "top-access");
        assert_eq!(tokens.refresh, "top-refresh");
        assert_eq!(tokens.expires, 2_000_000_000_000);
    }

    #[test_case("https://auth.x.ai/device", "secret-code", true)]
    #[test_case("https://accounts.x.ai/device", "secret-code", true)]
    #[test_case("http://auth.x.ai/device", "secret-code", false)]
    #[test_case("https://evil.example/device", "secret-code", false)]
    #[test_case("https://auth.x.ai/device?code=secret-code", "secret-code", false)]
    #[test_case("https://auth.x.ai@evil.example/device", "secret-code", false ; "credentials_in_authority")]
    #[test_case(&format!("https://auth.x.ai/{}", "a".repeat(MAX_VERIFICATION_URI_LEN)), "secret-code", false ; "oversized")]
    fn verification_uri_validation(uri: &str, secret: &str, expected: bool) {
        assert_eq!(valid_verification_uri(uri, secret), expected);
    }

    #[test]
    fn callback_query_requires_matching_state() {
        let err = parse_callback_query("code=abc&state=other", "expected").unwrap_err();
        assert_eq!(err.to_string(), STATE_MISMATCH);
    }

    #[test]
    fn callback_query_accepts_code_and_state() {
        let result = parse_callback_query("code=abc%2Fdef&state=expected", "expected").unwrap();
        assert_eq!(result.code.as_deref(), Some("abc/def"));
        assert!(result.error.is_none());
    }

    #[test_case("a%20b", "a b" ; "decodes_percent_escape")]
    #[test_case("%41", "A" ; "decodes_escape_at_end")]
    #[test_case("%\u{20ac}", "%\u{20ac}" ; "keeps_multibyte_after_percent")]
    #[test_case("a+b", "a b" ; "decodes_plus_as_space")]
    fn percent_decode_handles_edge_cases(input: &str, expected: &str) {
        assert_eq!(percent_decode(input), expected);
    }

    #[test_case("Abcdefghijklmnopqrstuvwxyz0123", RAW_CODE_MSG ; "raw_code")]
    #[test_case("http://127.0.0.1:56121/callback?code=abc&state=other", STATE_MISMATCH ; "other_state")]
    fn a_pasted_redirect_is_checked_before_any_exchange(pasted: &str, expected: &str) {
        let pending = PendingBrowser {
            verifier: VERIFIER.into(),
            state: STATE.into(),
            redirect_uri: REDIRECT_URI.into(),
            listener: None,
            deadline: Instant::now() + LIFETIME,
        };

        let error = finish_browser(
            &pending,
            Redirect::Pasted(pasted.into()),
            &LoginCancel::default(),
        )
        .err()
        .unwrap();

        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn raw_authorization_codes_are_rejected() {
        let err = parse_callback_input("Abcdefghijklmnopqrstuvwxyz0123", "state").unwrap_err();
        assert_eq!(err.to_string(), RAW_CODE_MSG);
    }

    #[test_case("1.0.60", Some("1.0.60") ; "accepts_a_version")]
    #[test_case(" 1.0.60\n", Some("1.0.60") ; "trims_surrounding_whitespace")]
    #[test_case("", None ; "rejects_empty")]
    #[test_case("   ", None ; "rejects_blank")]
    #[test_case("1.0 60", None ; "rejects_an_inner_space")]
    #[test_case("1.0.60\u{7f}", None ; "rejects_a_control_character")]
    #[test_case("1.0.6\u{e9}", None ; "rejects_non_ascii")]
    fn client_version_override_is_one_printable_token(raw: &str, expected: Option<&str>) {
        assert_eq!(client_version_override(raw), expected);
    }

    #[test]
    fn proxy_headers_declare_the_grok_build_version() {
        let headers = oauth_headers("access");
        let version = headers
            .iter()
            .find_map(|(name, value)| (name == "x-grok-client-version").then_some(value.as_str()));
        assert_eq!(version, Some(client_version()));
    }

    #[test]
    fn login_identity_reads_the_subject_and_email_claims() {
        let tokens = OAuthTokens {
            access: unsigned_jwt(&serde_json::json!({SUBJECT_CLAIM: SUBJECT, EMAIL_CLAIM: EMAIL})),
            refresh: String::new(),
            expires: 0,
            account_id: None,
        };

        assert_eq!(
            login_identity(&tokens),
            AccountIdentity {
                subject: Some(SUBJECT.into()),
                email: Some(EMAIL.into()),
                ..AccountIdentity::default()
            }
        );
    }

    #[test]
    fn opaque_access_tokens_name_no_one() {
        let tokens = OAuthTokens {
            access: OPAQUE_ACCESS.into(),
            refresh: String::new(),
            expires: 0,
            account_id: None,
        };

        assert_eq!(login_identity(&tokens), AccountIdentity::default());
    }

    #[test]
    fn into_oauth_tokens_requires_refresh() {
        let err = into_oauth_tokens(
            TokenResponse {
                access_token: "a".into(),
                refresh_token: None,
                expires_in: Some(60),
            },
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains("refresh token"));
    }
}
