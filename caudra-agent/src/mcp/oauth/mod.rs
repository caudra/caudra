pub mod callback;
pub mod discovery;
pub mod manual;
mod pending;
pub mod pkce;
mod redirect;
pub mod registration;
mod rejection;
pub mod token;

use std::fs::File;
use std::net::IpAddr;
use std::time::Duration;

use caudra_config::client;
use caudra_storage::StateDir;
use caudra_storage::auth::{
    McpAuthData, McpServerName, hold_mcp_auth, load_mcp_auth, save_mcp_auth,
};
use futures_lite::future;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use tracing::{debug, info, warn};
use url::Url;

pub use self::callback::paste_redirect_uri;
use self::callback::{CallbackResult, CallbackServer};
pub use self::pending::{AuthTarget, FinishError, PendingAuth, begin};
pub use self::redirect::RedirectError;
use self::rejection::Rejection;
use super::config::{OauthClientConfig, resolve_url_addresses, risky_ip};
use super::error::McpError;
use super::http::{ACCEPT_VALUE, CT_JSON};
use super::protocol::{INITIALIZE_METHOD, JsonRpcRequest, initialize_params};

/// Caudra's OAuth Client ID Metadata Document. Authorization servers that
/// advertise `client_id_metadata_document_supported` fetch it to learn the
/// redirect URIs, so this URL is Caudra's client ID everywhere and must stay.
const CLIENT_METADATA_URL: &str = "https://caudra.ai/oauth/client-metadata.json";
const OAUTH_DOCS_URL: &str = "https://caudra.ai/docs/mcp/#oauth";
const PKCE_METHOD: &str = "S256";
const PROBE_REQUEST_ID: u64 = 0;
pub(super) const BEARER_PREFIX: &str = "Bearer ";
/// Why a server that still answers 401 to a fresh token is not asked to sign
/// in again: the account signed in, and the server turned it away.
pub const REFUSED_ACCESS: &str = "the account signed in, but the server refused it. On Home Assistant, /api/mcp may need an administrator account, and /api/mcp/assist does not";
const AUTH_TIMEOUT: Duration = Duration::from_secs(600);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// In-band refresh blocks requests waiting on the transport's auth lock, so it
/// gets a much tighter budget than the interactive flow.
const SILENT_REFRESH_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const RENEWAL_LOST: &str = "the token renewal stopped before it answered";
const MAX_RESPONSE_BODY: usize = 1_048_576;
/// The RFC 6749 error codes with which a token endpoint refuses a renewal
/// for good: the refresh token or the client is no longer valid.
const REFUSED_FOR_GOOD: [&str; 3] = ["invalid_grant", "invalid_client", "unauthorized_client"];

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("network error: {0}")]
    Network(String),
    #[error("server rejected the request: HTTP {status}{rejection}")]
    ServerRejected { status: u16, rejection: Rejection },
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    #[error("{0}")]
    Other(String),
}

impl OAuthError {
    /// What went wrong, as a log names it, with nothing a server said.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Network(_) => "network",
            Self::ServerRejected { .. } => "server_rejected",
            Self::InvalidResponse(_) => "invalid_response",
            Self::Other(_) => "other",
        }
    }

    /// Whether the token endpoint refused for good, as a renewal with a
    /// refresh token it no longer takes, rather than for now.
    pub fn refused_for_good(&self) -> bool {
        matches!(self, Self::ServerRejected { rejection, .. }
            if rejection.code().is_some_and(|code| REFUSED_FOR_GOOD.contains(&code)))
    }
}

#[derive(Clone, Copy)]
pub enum Interaction {
    Cli,
    Background,
}

pub async fn authenticate(
    server_name: &str,
    server_url: &str,
    www_authenticate: Option<&str>,
    storage: &StateDir,
    interaction: Interaction,
    static_client: Option<OauthClientConfig>,
    server_addresses: Option<&[IpAddr]>,
) -> Result<McpAuthData, McpError> {
    let wrap = |e: OAuthError| McpError::OAuthFailed {
        server: server_name.into(),
        reason: e.to_string(),
    };
    let stored_name = stored_name(server_name).map_err(wrap)?;
    if let Some(existing) = load_mcp_auth(storage, &stored_name, server_url)
        && let Some(ref tokens) = existing.tokens
        && !tokens.is_expired()
    {
        return Ok(existing);
    }

    match silent_refresh(storage, server_name, server_url, server_addresses, None).await {
        Ok(Some(data)) => return Ok(data),
        Ok(None) => {}
        Err(e) => {
            warn!(server = server_name, error = %e, "token refresh failed, starting full flow");
        }
    }

    let callback = CallbackServer::bind(
        static_client.as_ref().and_then(|c| c.callback_port),
        static_client
            .as_ref()
            .and_then(|c| c.callback_path.as_deref()),
        static_client
            .as_ref()
            .and_then(|c| c.callback_hostname.as_deref()),
    )
    .await
    .map_err(|e| wrap(OAuthError::Other(e)))?;
    let redirect_uri = callback.redirect_uri();
    let target = AuthTarget {
        name: server_name.into(),
        url: server_url.into(),
        static_client,
        addresses: server_addresses.map(ToOwned::to_owned),
    };
    let pending = begin(target, www_authenticate, redirect_uri, storage).await?;
    let (auth_url, redirect_uri, state) = (
        pending.authorize_url(),
        pending.redirect_uri(),
        pending.state(),
    );

    let result = match interaction {
        Interaction::Cli => {
            eprintln!("\nOpen this URL in your browser:\n\n  {auth_url}\n");

            if is_headless() {
                info!(
                    server = server_name,
                    "no display detected, skipping browser open"
                );
            } else if let Err(e) = open::that(auth_url) {
                warn!(server = server_name, error = %e, "failed to open browser");
            }

            eprintln!("Waiting for callback on {redirect_uri}...");
            eprintln!("If this machine has no browser, log in on another device and paste");
            eprintln!("the full redirect URL ({redirect_uri}?...) here:");

            let callback_or_paste = future::race(
                callback.wait_for_callback(redirect_uri, state),
                manual::wait_for_paste(redirect_uri, state),
            );

            future::race(callback_or_paste, auth_timeout()).await
        }
        Interaction::Background => {
            let cause = if is_headless() {
                Some("no display to open a browser".to_string())
            } else {
                open::that(auth_url)
                    .err()
                    .map(|e| format!("failed to open browser: {e}"))
            };
            match cause {
                Some(cause) => Err(format!("{cause}; run 'caudra mcp auth {server_name}'")),
                None => {
                    future::race(
                        callback.wait_for_callback(redirect_uri, state),
                        auth_timeout(),
                    )
                    .await
                }
            }
        }
    }
    .map_err(|e| wrap(OAuthError::Other(e)))?;

    pending
        .exchange(result, storage, || true)
        .await
        .map_err(|error| match error {
            FinishError::Failed(error) => error,
            other => wrap(OAuthError::Other(other.to_string())),
        })
}

/// Refreshes stored tokens without any user interaction, holding the
/// server's token lock so no other process spends the same refresh token.
/// Tokens another holder renewed meanwhile are taken as they are: tokens
/// that have not expired, unless they are the `rejected` access token the
/// server just turned away. `Ok(None)` means an interactive flow is required
/// (no stored auth or no refresh token).
///
/// Once the refresh request goes out, a task of its own holds the lock
/// until the answer is stored, so dropping this future never loses a
/// rotated refresh token. The request's timeout bounds that task.
pub async fn silent_refresh(
    storage: &StateDir,
    server_name: &str,
    server_url: &str,
    server_addresses: Option<&[IpAddr]>,
    rejected: Option<&str>,
) -> Result<Option<McpAuthData>, OAuthError> {
    let server_name = stored_name(server_name)?;
    if load_mcp_auth(storage, &server_name, server_url).is_none_or(|data| data.tokens.is_none()) {
        return Ok(None);
    }
    let lock = lock_tokens(storage, &server_name).await?;
    let Some(existing) = load_mcp_auth(storage, &server_name, server_url) else {
        return Ok(None);
    };

    let Some(ref tokens) = existing.tokens else {
        return Ok(None);
    };

    if !tokens.is_expired() && rejected != Some(tokens.access.as_str()) {
        return Ok(Some(existing));
    }

    if tokens.refresh.is_empty() {
        return Ok(None);
    }

    // Trust the endpoint pinned at interactive auth over fresh discovery: a
    // later-compromised server must not redirect the refresh token (and any
    // static client secret) elsewhere. Pre-pin records fall back to discovery.
    let token_endpoint = match existing.token_endpoint.clone() {
        Some(pinned) => pinned,
        None => {
            discover_auth_server_for(server_url, None, server_addresses)
                .await?
                .token_endpoint
        }
    };
    let client = build_http_client(
        &token_endpoint,
        server_url,
        server_addresses,
        SILENT_REFRESH_HTTP_TIMEOUT,
    )?;

    let renewal = Renewal {
        _lock: lock,
        storage: storage.clone(),
        server_name,
        client,
        token_endpoint,
        refresh_token: tokens.refresh.clone(),
        existing,
    };
    let (answer, answered) = flume::bounded(1);
    smol::spawn(async move {
        let _ = answer.send(renewal.run().await);
    })
    .detach();
    answered
        .recv_async()
        .await
        .map_err(|_| OAuthError::Other(RENEWAL_LOST.into()))?
}

/// A refresh under way, holding the server's token lock until its answer is
/// stored or dropped.
struct Renewal {
    _lock: File,
    storage: StateDir,
    server_name: McpServerName,
    client: Client,
    token_endpoint: String,
    refresh_token: String,
    existing: McpAuthData,
}

impl Renewal {
    /// Spends the refresh token and stores what it buys, unless the stored
    /// sign-in was removed meanwhile, which signing out did.
    async fn run(self) -> Result<Option<McpAuthData>, OAuthError> {
        let server_url = &self.existing.server_url;
        let new_tokens = token::refresh_token(
            &self.client,
            &self.token_endpoint,
            &self.refresh_token,
            &self.existing.client_id,
            self.existing.client_secret.as_deref(),
            server_url,
        )
        .await?;
        if load_mcp_auth(&self.storage, &self.server_name, server_url).is_none() {
            info!(server = %self.server_name, "MCP sign-in removed during a token refresh; dropping the new tokens");
            return Ok(None);
        }
        let data = McpAuthData {
            tokens: Some(new_tokens),
            ..self.existing
        };
        save_mcp_auth(&self.storage, &self.server_name, &data)
            .map_err(|e| OAuthError::Other(e.to_string()))?;
        info!(server = %self.server_name, "MCP OAuth tokens refreshed");
        Ok(Some(data))
    }
}

/// Clears `server_name`'s stored tokens if they are still `rejected`, under
/// its token lock, and keeps its client for the next sign-in. Tokens another
/// holder stored meanwhile stay.
pub async fn forget_refused_tokens(
    storage: &StateDir,
    server_name: &str,
    server_url: &str,
    rejected: &str,
) -> Result<(), OAuthError> {
    let server_name = stored_name(server_name)?;
    let _lock = lock_tokens(storage, &server_name).await?;
    let Some(data) = load_mcp_auth(storage, &server_name, server_url) else {
        return Ok(());
    };
    if data
        .tokens
        .as_ref()
        .is_none_or(|tokens| tokens.access != rejected)
    {
        return Ok(());
    }
    save_mcp_auth(
        storage,
        &server_name,
        &McpAuthData {
            tokens: None,
            ..data
        },
    )
    .map_err(|e| OAuthError::Other(e.to_string()))
}

/// `issuer` as logs and screens show it: its scheme, host, port and path,
/// never what its query, fragment or user info could carry. `None` when it
/// is no URL.
pub fn shown_issuer(issuer: &str) -> Option<String> {
    let mut url = Url::parse(issuer).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some(url.into())
}

/// `server_name` as the files its tokens and lock live in are keyed by.
fn stored_name(server_name: &str) -> Result<McpServerName, OAuthError> {
    McpServerName::new(server_name).map_err(|error| OAuthError::Other(error.to_string()))
}

/// Takes `server_name`'s token lock, waiting off the async runtime.
async fn lock_tokens(storage: &StateDir, server_name: &McpServerName) -> Result<File, OAuthError> {
    let (storage, server_name) = (storage.clone(), server_name.clone());
    smol::unblock(move || hold_mcp_auth(&storage, &server_name))
        .await
        .map_err(|error| OAuthError::Other(error.to_string()))
}

async fn discover_auth_server_for(
    server_url: &str,
    www_auth: Option<&discovery::WwwAuthenticateInfo>,
    server_addresses: Option<&[IpAddr]>,
) -> Result<discovery::AuthServerMetadata, OAuthError> {
    let resource_meta =
        discovery::discover_resource_metadata(server_url, www_auth, server_addresses).await?;
    let auth_server_url = resource_meta
        .authorization_servers
        .first()
        .cloned()
        .unwrap_or_else(|| discovery::server_origin(server_url));
    discovery::discover_auth_server(&auth_server_url, server_url, server_addresses).await
}

enum ClientChoice {
    /// A client registered for the redirect URI every server's sign-in
    /// shares: a configured one, or Caudra's metadata document.
    Shared(registration::ClientRegistration),
    /// The client this issuer gave us for this server's own redirect URI.
    Stored(registration::ClientRegistration),
    /// Register one for this server's own redirect URI at this endpoint.
    Register(String),
}

/// MCP client registration order: a configured client, then the client this
/// issuer already gave us, then Caudra's Client ID Metadata Document, then
/// dynamic registration. A stored client is bound to its issuer and to
/// `server_redirect_uri`, since client IDs are unique per authorization
/// server.
fn choose_client(
    static_client: Option<OauthClientConfig>,
    stored: Option<McpAuthData>,
    server_redirect_uri: &str,
    issuer: &str,
    auth_server: &discovery::AuthServerMetadata,
) -> Result<ClientChoice, OAuthError> {
    if let Some(client) = static_client {
        return Ok(ClientChoice::Shared(registration::ClientRegistration {
            client_id: client.client_id,
            client_secret: client.client_secret,
            client_secret_expires_at: None,
        }));
    }
    if let Some(existing) = stored
        && existing.redirect_uri.as_deref() == Some(server_redirect_uri)
        && existing.issuer.as_deref() == Some(issuer)
    {
        return Ok(ClientChoice::Stored(registration::ClientRegistration {
            client_id: existing.client_id,
            client_secret: existing.client_secret,
            client_secret_expires_at: existing.client_secret_expires_at,
        }));
    }
    if auth_server.client_id_metadata_document_supported {
        return Ok(ClientChoice::Shared(registration::ClientRegistration {
            client_id: CLIENT_METADATA_URL.into(),
            client_secret: None,
            client_secret_expires_at: None,
        }));
    }
    match &auth_server.registration_endpoint {
        Some(endpoint) => Ok(ClientChoice::Register(endpoint.clone())),
        None => Err(OAuthError::Other(format!(
            "authorization server {} offers neither client ID metadata documents nor dynamic client registration; register a client with it and set `oauth = {{ client_id = \"...\" }}` for this server (see {OAUTH_DOCS_URL})",
            shown_issuer(issuer).unwrap_or_default()
        ))),
    }
}

/// OAuth 2.1 and the MCP spec: without advertised S256, refuse rather than
/// send a code that an intercepting app could redeem.
fn require_pkce(auth_server: &discovery::AuthServerMetadata) -> Result<(), OAuthError> {
    if auth_server
        .code_challenge_methods_supported
        .iter()
        .any(|method| method == PKCE_METHOD)
    {
        Ok(())
    } else {
        Err(OAuthError::Other(
            "authorization server does not advertise S256 PKCE (code_challenge_methods_supported)"
                .into(),
        ))
    }
}

/// RFC 9207: a code must come from the issuer the flow started with, named
/// exactly. `iss` is mandatory only when the server advertises it.
fn check_response_issuer(
    expected: &str,
    advertised: bool,
    received: Option<&str>,
) -> Result<(), OAuthError> {
    match received {
        Some(found) if found != expected => Err(OAuthError::Other(format!(
            "the authorization response names another issuer than {expected}"
        ))),
        None if advertised => Err(OAuthError::Other(
            "authorization response lacks the iss parameter its server advertises".into(),
        )),
        _ => Ok(()),
    }
}

/// An unauthenticated `initialize` draws the server's 401 challenge, which
/// names its resource metadata and the scope to request. Any other outcome
/// leaves discovery to the well-known URLs.
async fn probe_challenge(server_url: &str, server_addresses: Option<&[IpAddr]>) -> Option<String> {
    probe(server_url, None, server_addresses).await?.challenge
}

/// Whether the server still answers 401 to a request carrying `access_token`,
/// as Home Assistant's `/api/mcp` does for a user who is not an administrator.
/// A probe that gets no answer counts as accepted, so the call that follows
/// reports the real failure.
pub async fn token_refused(
    server_url: &str,
    access_token: &str,
    server_addresses: Option<&[IpAddr]>,
) -> bool {
    probe(server_url, Some(access_token), server_addresses)
        .await
        .is_some()
}

/// A 401 the server answered a probe with.
struct Unauthorized {
    challenge: Option<String>,
}

/// Sends `initialize` as the server's first request, with `bearer` when one is
/// given. `None` unless the server answered 401.
async fn probe(
    server_url: &str,
    bearer: Option<&str>,
    server_addresses: Option<&[IpAddr]>,
) -> Option<Unauthorized> {
    let client = build_http_client(server_url, server_url, server_addresses, HTTP_TIMEOUT).ok()?;
    let body = serde_json::to_vec(&JsonRpcRequest::new(
        PROBE_REQUEST_ID,
        INITIALIZE_METHOD,
        Some(initialize_params()),
    ))
    .ok()?;
    let mut request = client
        .post(server_url)
        .header(CONTENT_TYPE, CT_JSON)
        .header(ACCEPT, ACCEPT_VALUE);
    if let Some(token) = bearer {
        request = request.header(AUTHORIZATION, format!("{BEARER_PREFIX}{token}"));
    }
    let answer = client::on_runtime(async move {
        let response = request.body(body).send().await?;
        let challenge = response
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .map(String::from);
        Ok::<_, reqwest::Error>((response.status(), challenge))
    })
    .await;
    let (status, challenge) = match answer {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => {
            debug!(error = %client::describe(error), "OAuth probe failed");
            return None;
        }
        Err(error) => {
            debug!(%error, "OAuth probe failed");
            return None;
        }
    };
    if status != StatusCode::UNAUTHORIZED {
        debug!(%status, "OAuth probe got no 401");
        return None;
    }
    Some(Unauthorized { challenge })
}

/// Sends `request` and reads its answer, up to `MAX_RESPONSE_BODY`. An answer
/// that is not a success is `ServerRejected`, which keeps none of the body
/// but a known error code and a description with `submitted` redacted.
async fn send(request: RequestBuilder, submitted: &[&str]) -> Result<String, OAuthError> {
    let (status, body) = client::on_runtime(async move {
        let response = request.send().await.map_err(network_error)?;
        let status = response.status();
        Ok::<_, OAuthError>((status, read_bounded(response).await))
    })
    .await
    .map_err(|error| OAuthError::Network(error.to_string()))??;
    if !status.is_success() {
        return Err(OAuthError::ServerRejected {
            status: status.as_u16(),
            rejection: Rejection::from_body(&body.unwrap_or_default(), submitted),
        });
    }
    body.map_err(network_error)
}

fn network_error(error: reqwest::Error) -> OAuthError {
    OAuthError::Network(client::describe(error))
}

async fn read_bounded(mut response: Response) -> Result<String, reqwest::Error> {
    let mut bytes = Vec::new();
    while bytes.len() < MAX_RESPONSE_BODY
        && let Some(chunk) = response.chunk().await?
    {
        bytes.extend_from_slice(&chunk);
    }
    bytes.truncate(MAX_RESPONSE_BODY);
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn auth_timeout() -> Result<CallbackResult, String> {
    smol::Timer::after(AUTH_TIMEOUT).await;
    Err(format!(
        "OAuth flow timed out after {} minutes",
        AUTH_TIMEOUT.as_secs() / 60
    ))
}

fn is_headless() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
}

fn build_http_client(
    endpoint: &str,
    server_url: &str,
    server_addresses: Option<&[IpAddr]>,
    timeout: Duration,
) -> Result<Client, OAuthError> {
    let endpoint_url =
        Url::parse(endpoint).map_err(|error| OAuthError::Other(error.to_string()))?;
    if !endpoint_url.username().is_empty() || endpoint_url.password().is_some() {
        return Err(OAuthError::Other(
            "OAuth endpoint must not contain URL credentials".into(),
        ));
    }
    let same_server_origin = same_origin(&endpoint_url, server_url);
    if endpoint_url.scheme() != "https" && !same_server_origin {
        return Err(OAuthError::Other(
            "OAuth endpoint must use HTTPS or the reviewed MCP origin".into(),
        ));
    }
    let addresses = if same_server_origin {
        server_addresses
            .filter(|addresses| !addresses.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| resolve_url_addresses(endpoint).unwrap_or_default())
    } else {
        resolve_url_addresses(endpoint).map_err(OAuthError::Other)?
    };
    if addresses.is_empty() {
        return Err(OAuthError::Other(
            "OAuth endpoint resolved to no addresses".into(),
        ));
    }
    if !same_server_origin && addresses.iter().copied().any(risky_ip) {
        return Err(OAuthError::Other(
            "OAuth endpoint resolves to a private or reserved address".into(),
        ));
    }
    let other = |error: client::ClientError| OAuthError::Other(error.to_string());
    let builder = client::builder(&caudra_config::proxy_route(&endpoint_url))
        .map_err(other)?
        // Same pin as mcp::http, so oauth and data traffic match.
        .http1_only()
        .timeout(timeout);
    client::pin(builder, &endpoint_url, &addresses)
        .map_err(other)?
        .build()
        .map_err(|error| OAuthError::Other(client::describe(error)))
}

fn same_origin(endpoint: &Url, server_url: &str) -> bool {
    let Ok(server) = Url::parse(server_url) else {
        return false;
    };
    endpoint.scheme() == server.scheme()
        && endpoint.host() == server.host()
        && endpoint.port_or_known_default() == server.port_or_known_default()
}

fn build_authorization_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    scope: Option<&str>,
    resource: &str,
) -> Result<String, OAuthError> {
    let parsed = Url::parse(authorization_endpoint).map_err(|e| {
        OAuthError::InvalidResponse(format!(
            "invalid authorization endpoint {authorization_endpoint}: {e}"
        ))
    })?;
    let sep = if parsed.query().is_some() { '&' } else { '?' };
    let mut url = format!(
        "{authorization_endpoint}{sep}response_type=code&client_id={}&redirect_uri={}&state={state}&code_challenge={code_challenge}&code_challenge_method=S256&resource={}",
        token::url_encode(client_id),
        token::url_encode(redirect_uri),
        token::url_encode(resource),
    );
    if let Some(s) = scope {
        url.push_str("&scope=");
        url.push_str(&token::url_encode(s));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{IpAddr, Ipv4Addr, TcpListener};
    use std::sync::{Mutex, MutexGuard, Once, PoisonError};
    use std::thread;
    use std::time::Duration;

    use caudra_storage::StateDir;
    use caudra_storage::auth::{
        McpAuthData, McpServerName, OAuthTokens, delete_mcp_auth, hold_mcp_auth, load_mcp_auth,
        lock_mcp_auth, save_mcp_auth,
    };
    use futures_lite::future;
    use test_case::test_case;
    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;
    use url::Url;

    use super::discovery::AuthServerMetadata;
    use super::rejection::Rejection;
    use super::{
        CLIENT_METADATA_URL, ClientChoice, OAuthError, build_authorization_url, build_http_client,
        check_response_issuer, choose_client, require_pkce, shown_issuer, silent_refresh,
        token_refused,
    };
    use crate::mcp::config::OauthClientConfig;

    const CLIENT_ID: &str = "client-id";
    const REDIRECT_URI: &str = "http://127.0.0.1:8080/callback";
    const STATE: &str = "state-value";
    const CHALLENGE: &str = "challenge-value";
    const SCOPE: &str = "offline#access";
    const RESOURCE: &str = "https://example.com/resource a b";
    const ISSUER: &str = "https://auth.example.com";
    const OTHER_ISSUER: &str = "https://other.example.com";
    const REGISTRATION_ENDPOINT: &str = "https://auth.example.com/register";
    const STATIC_ID: &str = "static-client";
    const STORED_ID: &str = "stored-client";
    const REGISTER: &str = "register";
    const REFUSED_TOKEN: &str = "refused";
    const ACCEPTED_TOKEN: &str = "accepted";
    const UNAUTHORIZED_STATUS: &str = "401 Unauthorized";
    const OK_STATUS: &str = "200 OK";
    const SERVER_NAME: &str = "srv";
    const ROTATED_REFRESH: &str = "r2";
    const ROTATED: &str = r#"{"access_token":"renewed","refresh_token":"r2","expires_in":3600}"#;
    const LOOPBACK: [IpAddr; 1] = [IpAddr::V4(Ipv4Addr::LOCALHOST)];

    static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    static CAPTURING: Mutex<()> = Mutex::new(());
    static INSTALLED: Once = Once::new();

    /// Only a token endpoint that names a refresh token or client it no
    /// longer takes refuses for good; a busy or failing one refuses for now.
    #[test_case(400, r#"{"error":"invalid_grant"}"#, true ; "invalid_grant")]
    #[test_case(401, r#"{"error":"invalid_client"}"#, true ; "invalid_client")]
    #[test_case(429, r#"{"error":"temporarily_unavailable"}"#, false ; "too_many_requests")]
    #[test_case(503, "", false ; "unavailable")]
    #[test_case(400, r#"{"error":"made_up"}"#, false ; "an_unknown_code")]
    fn a_renewal_is_refused_for_good_only_by_a_definitive_code(
        status: u16,
        body: &str,
        for_good: bool,
    ) {
        let error = OAuthError::ServerRejected {
            status,
            rejection: Rejection::from_body(body, &[]),
        };

        assert_eq!(error.refused_for_good(), for_good);
    }

    fn stored_server() -> McpServerName {
        McpServerName::new(SERVER_NAME).unwrap()
    }

    /// What the process logged, from any thread, while it lives. Captures
    /// run one at a time.
    pub(super) struct LogCapture {
        _turn: MutexGuard<'static, ()>,
        start: usize,
    }

    impl LogCapture {
        pub(super) fn text(&self) -> String {
            String::from_utf8_lossy(&logs()[self.start..]).into_owned()
        }
    }

    pub(super) fn capture_logs() -> LogCapture {
        INSTALLED.call_once(|| {
            let _ = tracing::subscriber::set_global_default(
                tracing_subscriber::fmt()
                    .with_max_level(Level::TRACE)
                    .with_ansi(false)
                    .with_writer(|| LOGS.make_writer())
                    .finish(),
            );
        });
        LogCapture {
            _turn: CAPTURING.lock().unwrap_or_else(PoisonError::into_inner),
            start: logs().len(),
        }
    }

    fn logs() -> MutexGuard<'static, Vec<u8>> {
        LOGS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn auth_server(metadata_documents: bool, registration: bool) -> AuthServerMetadata {
        AuthServerMetadata {
            issuer: Some(ISSUER.into()),
            authorization_endpoint: format!("{ISSUER}/authorize"),
            token_endpoint: format!("{ISSUER}/token"),
            registration_endpoint: registration.then(|| REGISTRATION_ENDPOINT.into()),
            code_challenge_methods_supported: vec!["S256".into()],
            client_id_metadata_document_supported: metadata_documents,
            authorization_response_iss_parameter_supported: false,
        }
    }

    fn stored(redirect_uri: &str, issuer: Option<&str>) -> McpAuthData {
        McpAuthData {
            server_url: "https://mcp.example.com/mcp".into(),
            tokens: None,
            client_id: STORED_ID.into(),
            client_secret: None,
            client_secret_expires_at: None,
            redirect_uri: Some(redirect_uri.into()),
            token_endpoint: None,
            issuer: issuer.map(String::from),
            sign_in: None,
        }
    }

    fn static_client() -> OauthClientConfig {
        OauthClientConfig {
            client_id: STATIC_ID.into(),
            client_secret: None,
            callback_port: None,
            callback_path: None,
            callback_hostname: None,
        }
    }

    fn chosen(choice: ClientChoice) -> String {
        match choice {
            ClientChoice::Shared(reg) | ClientChoice::Stored(reg) => reg.client_id,
            ClientChoice::Register(endpoint) => {
                assert_eq!(endpoint, REGISTRATION_ENDPOINT);
                REGISTER.into()
            }
        }
    }

    #[test_case(true,  Some(stored(REDIRECT_URI, Some(ISSUER))),       true,  true,  STATIC_ID           ; "static_client_wins")]
    #[test_case(false, Some(stored(REDIRECT_URI, Some(ISSUER))),       true,  true,  STORED_ID           ; "stored_client_of_same_issuer")]
    #[test_case(false, Some(stored(REDIRECT_URI, Some(OTHER_ISSUER))), false, true,  REGISTER            ; "stored_client_of_other_issuer_dropped")]
    #[test_case(false, Some(stored(REDIRECT_URI, None)),               true,  false, CLIENT_METADATA_URL ; "stored_client_without_issuer_dropped")]
    #[test_case(false, Some(stored(REDIRECT_URI, Some("https://auth.example.com/"))), false, true, REGISTER ; "stored_client_of_slashed_issuer_dropped")]
    #[test_case(false, Some(stored("http://127.0.0.1:1/cb", Some(ISSUER))), false, true, REGISTER        ; "stored_client_of_other_redirect_dropped")]
    #[test_case(false, None,                                           true,  true,  CLIENT_METADATA_URL ; "metadata_document_before_registration")]
    #[test_case(false, None,                                           false, true,  REGISTER            ; "registration_without_metadata_document")]
    fn chooses_client(
        has_static: bool,
        stored: Option<McpAuthData>,
        metadata_documents: bool,
        registration: bool,
        expected: &str,
    ) {
        let choice = choose_client(
            has_static.then(static_client),
            stored,
            REDIRECT_URI,
            ISSUER,
            &auth_server(metadata_documents, registration),
        )
        .unwrap_or_else(|e| panic!("expected a client, got {e}"));
        assert_eq!(chosen(choice), expected);
    }

    #[test]
    fn no_way_to_get_a_client_names_static_config() {
        let Err(error) =
            choose_client(None, None, REDIRECT_URI, ISSUER, &auth_server(false, false))
        else {
            panic!("expected an error");
        };
        let message = error.to_string();
        assert!(message.contains(ISSUER));
        assert!(message.contains("oauth = {"));
    }

    #[test_case(&[],                 false ; "absent_refused")]
    #[test_case(&["plain"],          false ; "plain_only_refused")]
    #[test_case(&["plain", "S256"],  true  ; "s256_accepted")]
    fn pkce_support(methods: &[&str], should_pass: bool) {
        let meta = AuthServerMetadata {
            code_challenge_methods_supported: methods.iter().map(|m| m.to_string()).collect(),
            ..auth_server(false, true)
        };
        assert_eq!(require_pkce(&meta).is_ok(), should_pass);
    }

    #[test_case(false, None,                         true  ; "not_advertised_absent")]
    #[test_case(true,  None,                         false ; "advertised_absent")]
    #[test_case(true,  Some(ISSUER),                 true  ; "advertised_matching")]
    #[test_case(false, Some("https://auth.example.com/"), false ; "trailing_slash_refused")]
    #[test_case(false, Some(OTHER_ISSUER),           false ; "mismatch_refused_even_unadvertised")]
    fn response_issuer(advertised: bool, received: Option<&str>, should_pass: bool) {
        assert_eq!(
            check_response_issuer(ISSUER, advertised, received).is_ok(),
            should_pass
        );
    }

    #[test_case("https://user:pass@auth.example.com/tenant?key=k#frag", Some("https://auth.example.com/tenant") ; "credentials_dropped")]
    #[test_case(ISSUER, Some("https://auth.example.com/") ; "plain")]
    #[test_case("not a url", None ; "unparsable")]
    fn issuers_show_without_what_could_be_secret(issuer: &str, shown: Option<&str>) {
        assert_eq!(shown_issuer(issuer).as_deref(), shown);
    }

    fn query_pairs(url: &str) -> Vec<(String, String)> {
        let parsed = Url::parse(url).expect("built authorization URL should parse");
        parsed
            .query_pairs()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn has(pairs: &[(String, String)], key: &str, value: &str) -> bool {
        pairs.iter().any(|(k, v)| k == key && v == value)
    }

    #[test_case("https://example.com/authorize", None; "plain_endpoint")]
    #[test_case("https://mcp-slack.example.com/dcr/authorize?provider=slack", Some("slack"); "slack_provider")]
    fn builds_authorization_url(endpoint: &str, provider: Option<&str>) {
        let url = build_authorization_url(
            endpoint,
            CLIENT_ID,
            REDIRECT_URI,
            STATE,
            CHALLENGE,
            Some(SCOPE),
            RESOURCE,
        )
        .expect("endpoint should parse");

        assert!(url.contains("resource=https%3A%2F%2Fexample.com%2Fresource%20a%20b"));
        assert!(url.contains("scope=offline%23access"));

        let pairs = query_pairs(&url);
        assert!(has(&pairs, "response_type", "code"));
        assert!(has(&pairs, "client_id", CLIENT_ID));
        assert!(has(&pairs, "resource", RESOURCE));
        assert!(has(&pairs, "scope", SCOPE));
        if let Some(expected) = provider {
            assert!(has(&pairs, "provider", expected));
        }
    }

    #[test_case("not a url"; "invalid_endpoint")]
    fn invalid_endpoint_returns_error(endpoint: &str) {
        assert!(matches!(
            build_authorization_url(
                endpoint,
                CLIENT_ID,
                REDIRECT_URI,
                STATE,
                CHALLENGE,
                None,
                RESOURCE
            ),
            Err(OAuthError::InvalidResponse(_))
        ));
    }

    #[test]
    fn oauth_http_client_rejects_unreviewed_private_origin() {
        assert!(
            build_http_client(
                "https://10.0.0.2/token",
                "https://8.8.8.8/mcp",
                Some(&[IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))]),
                Duration::from_secs(1),
            )
            .is_err()
        );
    }

    #[test]
    fn oauth_http_client_allows_and_pins_reviewed_origin() {
        let reviewed = [IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))];
        assert!(
            build_http_client(
                "https://private.example/token",
                "https://private.example/mcp",
                Some(&reviewed),
                Duration::from_secs(1),
            )
            .is_ok()
        );
    }

    /// A server that answers one request: 401 when it carries `refused` as
    /// its bearer token, 200 otherwise.
    fn serve_once() -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut refused = false;
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                refused |= line.to_ascii_lowercase()
                    == format!("authorization: bearer {REFUSED_TOKEN}\r\n");
                line.clear();
            }
            let status = if refused {
                UNAUTHORIZED_STATUS
            } else {
                OK_STATUS
            };
            write!(
                &stream,
                "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            )
            .unwrap();
        });
        url
    }

    #[test_case(REFUSED_TOKEN, true ; "still_401")]
    #[test_case(ACCEPTED_TOKEN, false ; "accepted")]
    fn a_token_the_server_turns_away_is_refused(token: &str, refused: bool) {
        let url = serve_once();
        let addresses = [IpAddr::V4(Ipv4Addr::LOCALHOST)];

        assert_eq!(
            smol::block_on(token_refused(&url, token, Some(&addresses))),
            refused
        );
    }

    /// A token endpoint that reports each request as it arrives and answers
    /// it with rotated tokens only once `release` sends.
    fn gated_token_endpoint() -> (String, flume::Receiver<()>, flume::Sender<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (arrived_tx, arrived) = flume::unbounded();
        let (release, released) = flume::unbounded();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                    line.clear();
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                arrived_tx.send(()).unwrap();
                if released.recv().is_err() {
                    return;
                }
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {OK_STATUS}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{ROTATED}",
                    ROTATED.len()
                );
            }
        });
        (base, arrived, release)
    }

    /// Expired tokens whose refresh goes to `base`'s token endpoint.
    fn signed_in(storage: &StateDir, base: &str) -> String {
        let url = format!("{base}/mcp");
        let data = McpAuthData {
            server_url: url.clone(),
            tokens: Some(OAuthTokens {
                access: "old".into(),
                refresh: "r1".into(),
                expires: 0,
                refresh_expires: None,
                account_id: None,
            }),
            client_id: CLIENT_ID.into(),
            client_secret: None,
            client_secret_expires_at: None,
            redirect_uri: None,
            token_endpoint: Some(format!("{base}/token")),
            issuer: None,
            sign_in: None,
        };
        save_mcp_auth(storage, &stored_server(), &data).unwrap();
        url
    }

    /// Signing out waits for a refresh already sent, so the refresh cannot
    /// store its tokens again after the sign-out.
    #[test]
    fn signing_out_during_a_refresh_stays_signed_out() {
        let (base, arrived, release) = gated_token_endpoint();
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let url = signed_in(&storage, &base);
        let refreshing = {
            let (storage, url) = (storage.clone(), url.clone());
            thread::spawn(move || {
                smol::block_on(silent_refresh(
                    &storage,
                    SERVER_NAME,
                    &url,
                    Some(&LOOPBACK),
                    None,
                ))
            })
        };
        arrived.recv().unwrap();
        assert!(
            lock_mcp_auth(&storage, &stored_server(), Duration::ZERO)
                .unwrap()
                .is_none()
        );

        let signing_out = {
            let storage = storage.clone();
            thread::spawn(move || delete_mcp_auth(&storage, &stored_server()))
        };
        release.send(()).unwrap();

        refreshing.join().unwrap().unwrap();
        assert!(signing_out.join().unwrap().unwrap());
        assert!(load_mcp_auth(&storage, &stored_server(), &url).is_none());
    }

    /// A caller that stops waiting once the refresh went out does not lose
    /// the rotated refresh token the server answers with.
    #[test]
    fn a_refresh_outlives_its_dropped_caller() {
        let (base, arrived, release) = gated_token_endpoint();
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let url = signed_in(&storage, &base);

        smol::block_on(future::or(
            async {
                let _ = silent_refresh(&storage, SERVER_NAME, &url, Some(&LOOPBACK), None).await;
                panic!("the refresh answered while its request was held");
            },
            async { arrived.recv_async().await.unwrap() },
        ));
        release.send(()).unwrap();

        let _stored = hold_mcp_auth(&storage, &stored_server()).unwrap();
        let tokens = load_mcp_auth(&storage, &stored_server(), &url)
            .unwrap()
            .tokens
            .unwrap();
        assert_eq!(tokens.refresh, ROTATED_REFRESH);
    }
}
