use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_storage::StateDir;
use caudra_storage::auth::{McpAuthData, load_mcp_auth, save_mcp_auth};
use tracing::info;

use super::callback::CallbackResult;
use super::discovery::{self, parse_www_authenticate};
use super::redirect::{RedirectError, read_redirect};
use super::registration::{self, ClientRegistration};
use super::{
    AUTH_TIMEOUT, ClientChoice, HTTP_TIMEOUT, OAuthError, build_authorization_url,
    build_http_client, check_response_issuer, choose_client, lock_tokens, pkce, probe_challenge,
    require_pkce, token,
};
use crate::mcp::config::OauthClientConfig;
use crate::mcp::error::McpError;

const STATE_BYTES: usize = 16;

/// The MCP server a sign-in is for.
pub struct AuthTarget {
    pub name: String,
    pub url: String,
    pub static_client: Option<OauthClientConfig>,
    /// The addresses the server's URL was reviewed at, which requests to its
    /// origin stay pinned to.
    pub addresses: Option<Vec<IpAddr>>,
}

impl AuthTarget {
    fn failed(&self, error: impl ToString) -> McpError {
        McpError::OAuthFailed {
            server: self.name.clone(),
            reason: error.to_string(),
        }
    }
}

/// A begun sign-in waiting for its redirect. It lives in memory only, so the
/// PKCE verifier and any client secret reach disk only with the tokens, and
/// it exchanges one code at most.
pub struct PendingAuth {
    target: AuthTarget,
    authorize_url: String,
    redirect_uri: String,
    state: String,
    verifier: String,
    client: ClientRegistration,
    issuer: String,
    issuer_advertised: bool,
    token_endpoint: String,
    deadline: Instant,
    spent: AtomicBool,
}

/// Why a redirect did not finish a sign-in. Only `Redirect` leaves it
/// pending for another try.
#[derive(Debug, thiserror::Error)]
pub enum FinishError {
    #[error(transparent)]
    Redirect(#[from] RedirectError),
    #[error("the sign-in expired; start it again")]
    Expired,
    #[error("the sign-in already used its code; start it again")]
    Spent,
    #[error(transparent)]
    Failed(#[from] McpError),
}

/// Prepares a sign-in to `target` that returns to `redirect_uri`: discovers
/// its authorization server, picks the client (configured, stored, Caudra's
/// metadata document, then registration), and builds the PKCE authorization
/// URL. Nothing opens a browser or listens; the caller shows the URL and
/// hands the redirect to [`PendingAuth::finish`].
pub async fn begin(
    target: AuthTarget,
    www_authenticate: Option<&str>,
    redirect_uri: String,
    storage: &StateDir,
) -> Result<PendingAuth, McpError> {
    let addresses = target.addresses.as_deref();
    let probed = match www_authenticate {
        Some(_) => None,
        None => probe_challenge(&target.url, addresses).await,
    };
    let www_auth = www_authenticate
        .or(probed.as_deref())
        .and_then(parse_www_authenticate);

    let resource_meta =
        discovery::discover_resource_metadata(&target.url, www_auth.as_ref(), addresses)
            .await
            .map_err(|e| target.failed(e))?;
    let auth_server_url = resource_meta
        .authorization_servers
        .first()
        .cloned()
        .unwrap_or_else(|| discovery::server_origin(&target.url));
    let auth_server = discovery::discover_auth_server(&auth_server_url, &target.url, addresses)
        .await
        .map_err(|e| target.failed(e))?;
    require_pkce(&auth_server).map_err(|e| target.failed(e))?;
    let issuer = auth_server
        .issuer
        .clone()
        .unwrap_or_else(|| auth_server_url.clone());
    build_http_client(
        &auth_server.authorization_endpoint,
        &target.url,
        addresses,
        HTTP_TIMEOUT,
    )
    .map_err(|e| target.failed(e))?;

    let stored = load_mcp_auth(storage, &target.name, &target.url);
    let choice = choose_client(
        target.static_client.clone(),
        stored,
        &redirect_uri,
        &issuer,
        &auth_server,
    )
    .map_err(|e| target.failed(e))?;
    let client = match choice {
        ClientChoice::Known(client) => client,
        ClientChoice::Register(endpoint) => {
            let http = build_http_client(&endpoint, &target.url, addresses, HTTP_TIMEOUT)
                .map_err(|e| target.failed(e))?;
            registration::register_client(&http, &endpoint, &redirect_uri)
                .await
                .map_err(|e| target.failed(e))?
        }
    };
    info!(server = %target.name, %issuer, client_id = %client.client_id, "using OAuth client");

    let pkce = pkce::generate().map_err(|e| target.failed(e))?;
    let state = random_state().map_err(|e| target.failed(e))?;
    let scope = www_auth
        .as_ref()
        .and_then(|w| w.scope.clone())
        .or_else(|| resource_meta.scopes_supported.as_ref().map(|s| s.join(" ")));
    let authorize_url = build_authorization_url(
        &auth_server.authorization_endpoint,
        &client.client_id,
        &redirect_uri,
        &state,
        &pkce.challenge,
        scope.as_deref(),
        &target.url,
    )
    .map_err(|e| target.failed(e))?;
    info!(server = %target.name, endpoint = %auth_server.authorization_endpoint, "starting OAuth authorization");

    Ok(PendingAuth {
        target,
        authorize_url,
        redirect_uri,
        state,
        verifier: pkce.verifier,
        client,
        issuer,
        issuer_advertised: auth_server.authorization_response_iss_parameter_supported,
        token_endpoint: auth_server.token_endpoint,
        deadline: Instant::now() + AUTH_TIMEOUT,
        spent: AtomicBool::new(false),
    })
}

fn random_state() -> Result<String, OAuthError> {
    let mut bytes = [0u8; STATE_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|e| OAuthError::Other(format!("CSPRNG unavailable: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

impl PendingAuth {
    /// Where the user signs in.
    pub fn authorize_url(&self) -> &str {
        &self.authorize_url
    }

    /// Where the authorization server sends the browser back to.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub(super) fn state(&self) -> &str {
        &self.state
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// Finishes the sign-in with the URL the browser was sent back to,
    /// pasted from its address bar, and stores the tokens.
    pub async fn finish(
        &self,
        pasted: &str,
        storage: &StateDir,
    ) -> Result<McpAuthData, FinishError> {
        if self.expired() {
            return Err(FinishError::Expired);
        }
        let callback = read_redirect(pasted, &self.redirect_uri, &self.state)?;
        self.exchange(callback, storage).await
    }

    /// Trades the code `callback` carries for tokens and stores them, once:
    /// the first call spends the sign-in, whatever its outcome.
    pub(super) async fn exchange(
        &self,
        callback: CallbackResult,
        storage: &StateDir,
    ) -> Result<McpAuthData, FinishError> {
        if self.spent.swap(true, Ordering::AcqRel) {
            return Err(FinishError::Spent);
        }
        let target = &self.target;
        check_response_issuer(
            &self.issuer,
            self.issuer_advertised,
            callback.issuer.as_deref(),
        )
        .map_err(|e| target.failed(e))?;
        let http = build_http_client(
            &self.token_endpoint,
            &target.url,
            target.addresses.as_deref(),
            HTTP_TIMEOUT,
        )
        .map_err(|e| target.failed(e))?;
        let tokens = token::exchange_code(
            &http,
            &self.token_endpoint,
            &callback.code,
            &self.redirect_uri,
            &self.verifier,
            &self.client.client_id,
            self.client.client_secret.as_deref(),
            &target.url,
        )
        .await
        .map_err(|e| target.failed(e))?;

        let data = McpAuthData {
            server_url: target.url.clone(),
            tokens: Some(tokens),
            client_id: self.client.client_id.clone(),
            client_secret: self.client.client_secret.clone(),
            client_secret_expires_at: self.client.client_secret_expires_at,
            redirect_uri: Some(self.redirect_uri.clone()),
            token_endpoint: Some(self.token_endpoint.clone()),
            issuer: Some(self.issuer.clone()),
        };
        let _lock = lock_tokens(storage, &target.name)
            .await
            .map_err(|e| target.failed(e))?;
        save_mcp_auth(storage, &target.name, &data).map_err(|e| target.failed(e))?;
        info!(server = %target.name, "OAuth authentication complete");
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{IpAddr, Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use caudra_storage::StateDir;
    use caudra_storage::auth::load_mcp_auth;
    use test_case::test_case;
    use url::Url;

    use super::{AuthTarget, FinishError, PendingAuth, begin};
    use crate::mcp::config::OauthClientConfig;
    use crate::mcp::error::McpError;
    use crate::mcp::oauth::{RedirectError, paste_redirect_uri};

    const SERVER: &str = "srv";
    const CLIENT_ID: &str = "static-client";
    const ACCESS: &str = "minted-access";
    const OTHER_ISSUER: &str = "https://evil.example.com";

    /// An MCP origin that is its own authorization server, answering
    /// discovery and the token endpoint, and counting code exchanges.
    fn spawn_auth_server(issuer_advertised: bool) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let exchanges = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&exchanges);
        let origin = base.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let answer = if path.contains("oauth-protected-resource") {
                    format!(r#"{{"authorization_servers":["{origin}"],"resource":"{origin}/mcp"}}"#)
                } else if path.contains("oauth-authorization-server") {
                    format!(
                        r#"{{"issuer":"{origin}","authorization_endpoint":"{origin}/authorize","token_endpoint":"{origin}/token","code_challenge_methods_supported":["S256"],"authorization_response_iss_parameter_supported":{issuer_advertised}}}"#
                    )
                } else if path == "/token" {
                    counted.fetch_add(1, Ordering::SeqCst);
                    format!(r#"{{"access_token":"{ACCESS}","refresh_token":"r1","expires_in":60}}"#)
                } else {
                    String::new()
                };
                let status = if answer.is_empty() {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        (base, exchanges)
    }

    fn client() -> OauthClientConfig {
        OauthClientConfig {
            client_id: CLIENT_ID.into(),
            client_secret: None,
            callback_port: None,
            callback_path: None,
            callback_hostname: None,
        }
    }

    fn begun(base: &str, storage: &StateDir) -> PendingAuth {
        let target = AuthTarget {
            name: SERVER.into(),
            url: format!("{base}/mcp"),
            static_client: Some(client()),
            addresses: Some(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
        };
        smol::block_on(begin(
            target,
            None,
            paste_redirect_uri(Some(&client())),
            storage,
        ))
        .unwrap()
    }

    fn state_of(pending: &PendingAuth) -> String {
        Url::parse(pending.authorize_url())
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned()
    }

    fn redirect(pending: &PendingAuth, state: &str, extra: &str) -> String {
        format!(
            "{}?code=the-code&state={state}{extra}",
            pending.redirect_uri()
        )
    }

    #[test]
    fn a_pasted_redirect_finishes_the_sign_in_once() {
        let (base, exchanges) = spawn_auth_server(false);
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let pending = begun(&base, &storage);
        let state = state_of(&pending);
        assert_eq!(pending.redirect_uri(), paste_redirect_uri(None));
        assert!(
            pending
                .authorize_url()
                .contains(&format!("client_id={CLIENT_ID}"))
        );

        let stray = smol::block_on(pending.finish(&redirect(&pending, "other", ""), &storage));
        assert!(matches!(
            stray,
            Err(FinishError::Redirect(RedirectError::StateMismatch))
        ));
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);

        let data =
            smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage)).unwrap();
        assert_eq!(data.tokens.unwrap().access, ACCESS);
        let stored = load_mcp_auth(&storage, SERVER, &format!("{base}/mcp")).unwrap();
        assert_eq!(stored.tokens.unwrap().access, ACCESS);
        assert_eq!(stored.client_id, CLIENT_ID);

        let again = smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage));
        assert!(matches!(again, Err(FinishError::Spent)));
        assert_eq!(exchanges.load(Ordering::SeqCst), 1);
    }

    /// RFC 9207: a code from another issuer, or none named where the server
    /// promised one, is never exchanged.
    #[test_case(false, &format!("&iss={}", urlencoding(OTHER_ISSUER)) ; "other_issuer")]
    #[test_case(true,  ""                                              ; "advertised_but_absent")]
    fn a_code_from_the_wrong_issuer_is_not_exchanged(issuer_advertised: bool, extra: &str) {
        let (base, exchanges) = spawn_auth_server(issuer_advertised);
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let pending = begun(&base, &storage);
        let state = state_of(&pending);

        let result = smol::block_on(pending.finish(&redirect(&pending, &state, extra), &storage));

        assert!(
            matches!(
                result,
                Err(FinishError::Failed(McpError::OAuthFailed { .. }))
            ),
            "{result:?}"
        );
        assert_eq!(exchanges.load(Ordering::SeqCst), 0);
        assert!(load_mcp_auth(&storage, SERVER, &format!("{base}/mcp")).is_none());
    }

    fn urlencoding(value: &str) -> String {
        url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
    }
}
