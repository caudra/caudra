use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_storage::StateDir;
use caudra_storage::auth::{McpAuthData, load_mcp_auth, save_mcp_auth};
use tracing::info;

use super::callback::{CallbackResult, server_redirect_uri};
use super::discovery::{self, parse_www_authenticate};
use super::redirect::{RedirectError, read_redirect};
use super::registration::{self, ClientRegistration};
use super::{
    AUTH_TIMEOUT, ClientChoice, HTTP_TIMEOUT, OAuthError, build_authorization_url,
    build_http_client, check_response_issuer, choose_client, lock_tokens, pkce, probe_challenge,
    require_pkce, shown_issuer, stored_name, token,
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
    #[error("the server's sign-in changed while this one finished; start it again")]
    Superseded,
    #[error(transparent)]
    Failed(#[from] McpError),
}

/// Prepares a sign-in to `target` that returns to `redirect_uri`: discovers
/// its authorization server, picks the client (configured, stored, Caudra's
/// metadata document, then registration), and builds the PKCE authorization
/// URL. A stored or registered client gets a path of its own below
/// `redirect_uri`, which [`PendingAuth::redirect_uri`] names. Nothing opens a
/// browser or listens; the caller shows the URL and hands the redirect to
/// [`PendingAuth::finish`].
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

    let name = stored_name(&target.name).map_err(|e| target.failed(e))?;
    let stored = load_mcp_auth(storage, &name, &target.url);
    let own_redirect_uri = server_redirect_uri(&redirect_uri, &target.name, &target.url);
    let choice = choose_client(
        target.static_client.clone(),
        stored,
        &own_redirect_uri,
        &issuer,
        &auth_server,
    )
    .map_err(|e| target.failed(e))?;
    let (client, redirect_uri) = match choice {
        ClientChoice::Shared(client) => (client, redirect_uri),
        ClientChoice::Stored(client) => (client, own_redirect_uri),
        ClientChoice::Register(endpoint) => {
            let http = build_http_client(&endpoint, &target.url, addresses, HTTP_TIMEOUT)
                .map_err(|e| target.failed(e))?;
            let client = registration::register_client(&http, &endpoint, &own_redirect_uri)
                .await
                .map_err(|e| target.failed(e))?;
            (client, own_redirect_uri)
        }
    };
    info!(server = %target.name, issuer = shown_issuer(&issuer).as_deref(), client_id = %client.client_id, "using OAuth client");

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
    /// pasted from its address bar, and stores the tokens while `current`
    /// still holds.
    pub async fn finish(
        &self,
        pasted: &str,
        storage: &StateDir,
        current: impl FnOnce() -> bool,
    ) -> Result<McpAuthData, FinishError> {
        if self.expired() {
            return Err(FinishError::Expired);
        }
        let callback = read_redirect(pasted, &self.redirect_uri, &self.state)?;
        self.exchange(callback, storage, current).await
    }

    /// Trades the code `callback` carries for tokens and stores them, once:
    /// the first call spends the sign-in, whatever its outcome. `current`
    /// answers under the server's token lock, just before they are stored,
    /// whether this sign-in still speaks for the server; once it does not,
    /// they are dropped.
    pub(super) async fn exchange(
        &self,
        callback: CallbackResult,
        storage: &StateDir,
        current: impl FnOnce() -> bool,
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
            sign_in: Some(McpAuthData::new_sign_in()),
        };
        let name = stored_name(&target.name).map_err(|e| target.failed(e))?;
        let _lock = lock_tokens(storage, &name)
            .await
            .map_err(|e| target.failed(e))?;
        if !current() {
            info!(server = %target.name, "MCP sign-in superseded; dropping its tokens");
            return Err(FinishError::Superseded);
        }
        save_mcp_auth(storage, &name, &data).map_err(|e| target.failed(e))?;
        info!(server = %target.name, "OAuth authentication complete");
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{IpAddr, Ipv4Addr, TcpListener};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_storage::StateDir;
    use caudra_storage::auth::{McpAuthData, McpServerName, load_mcp_auth};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use test_case::test_case;
    use url::{Url, form_urlencoded};

    use super::{AuthTarget, FinishError, PendingAuth, begin};
    use crate::mcp::config::OauthClientConfig;
    use crate::mcp::error::McpError;
    use crate::mcp::oauth::tests::capture_logs;
    use crate::mcp::oauth::{RedirectError, paste_redirect_uri};

    const SERVER: &str = "srv";
    const STATE_PARAM: &str = "state";
    const CLIENT_ID: &str = "static-client";
    const CODE: &str = "the-code";
    const ACCESS: &str = "minted-access";
    const OTHER_ISSUER: &str = "https://evil.example.com";
    const TOKEN_PATH: &str = "/token";
    const REGISTER_PATH: &str = "/register";
    const REGISTERED_ID: &str = "registered-client";
    const OK: &str = "200 OK";
    const BAD_REQUEST: &str = "400 Bad Request";
    const BODY_CANARY: &str = "body-canary-9d41";
    const REQUEST_BODY: &str = "{request}";

    /// What the fake authorization server answers its token endpoint with.
    /// `REQUEST_BODY` in `body` repeats the request it answers.
    struct TokenAnswer {
        status: &'static str,
        body: String,
    }

    fn minted() -> TokenAnswer {
        TokenAnswer {
            status: OK,
            body: format!(r#"{{"access_token":"{ACCESS}","refresh_token":"r1","expires_in":60}}"#),
        }
    }

    /// A request the fake server received: its path and body.
    struct Seen {
        path: String,
        body: String,
    }

    /// An MCP origin that is its own authorization server, answering
    /// discovery and the token endpoint, and reporting every request.
    fn spawn_auth_server(
        issuer_advertised: bool,
        registration: bool,
        token: TokenAnswer,
    ) -> (String, Receiver<Seen>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen_tx, seen) = mpsc::channel();
        let origin = base.clone();
        let registration_endpoint = match registration {
            true => format!(r#","registration_endpoint":"{origin}{REGISTER_PATH}""#),
            false => String::new(),
        };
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
                let body = String::from_utf8(body).unwrap();
                let (status, answer) = if path.contains("oauth-protected-resource") {
                    (
                        OK,
                        format!(
                            r#"{{"authorization_servers":["{origin}"],"resource":"{origin}/mcp"}}"#
                        ),
                    )
                } else if path.contains("oauth-authorization-server") {
                    (
                        OK,
                        format!(
                            r#"{{"issuer":"{origin}","authorization_endpoint":"{origin}/authorize","token_endpoint":"{origin}{TOKEN_PATH}","code_challenge_methods_supported":["S256"],"authorization_response_iss_parameter_supported":{issuer_advertised}{registration_endpoint}}}"#
                        ),
                    )
                } else if path == REGISTER_PATH {
                    (OK, format!(r#"{{"client_id":"{REGISTERED_ID}"}}"#))
                } else if path == TOKEN_PATH {
                    (token.status, token.body.replace(REQUEST_BODY, &body))
                } else {
                    ("404 Not Found", String::new())
                };
                let _ = seen_tx.send(Seen { path, body });
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        (base, seen)
    }

    fn token_requests(seen: &Receiver<Seen>) -> Vec<String> {
        seen.try_iter()
            .filter(|seen| seen.path == TOKEN_PATH)
            .map(|seen| seen.body)
            .collect()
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

    fn begun(
        base: &str,
        storage: &StateDir,
        static_client: Option<OauthClientConfig>,
    ) -> PendingAuth {
        let redirect_uri = paste_redirect_uri(static_client.as_ref());
        let target = AuthTarget {
            name: SERVER.into(),
            url: format!("{base}/mcp"),
            static_client,
            addresses: Some(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
        };
        smol::block_on(begin(target, None, redirect_uri, storage)).unwrap()
    }

    fn stored(storage: &StateDir, base: &str) -> Option<McpAuthData> {
        load_mcp_auth(
            storage,
            &McpServerName::new(SERVER).unwrap(),
            &format!("{base}/mcp"),
        )
    }

    fn param(pairs: impl Iterator<Item = (String, String)>, name: &str) -> String {
        let mut values = pairs.filter(|(key, _)| key == name);
        let (_, value) = values.next().unwrap_or_else(|| panic!("no {name}"));
        assert!(values.next().is_none(), "{name} repeated");
        value
    }

    fn authorize_param(pending: &PendingAuth, name: &str) -> String {
        let url = Url::parse(pending.authorize_url()).unwrap();
        param(url.query_pairs().into_owned(), name)
    }

    fn form_param(body: &str, name: &str) -> String {
        param(form_urlencoded::parse(body.as_bytes()).into_owned(), name)
    }

    fn state_of(pending: &PendingAuth) -> String {
        authorize_param(pending, STATE_PARAM)
    }

    fn redirect(pending: &PendingAuth, state: &str, extra: &str) -> String {
        format!(
            "{}?code={CODE}&state={state}{extra}",
            pending.redirect_uri()
        )
    }

    #[test]
    fn a_pasted_redirect_finishes_the_sign_in_once() {
        let (base, seen) = spawn_auth_server(false, false, minted());
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let pending = begun(&base, &storage, Some(client()));
        let state = state_of(&pending);
        assert_eq!(pending.redirect_uri(), paste_redirect_uri(None));
        assert!(
            pending
                .authorize_url()
                .contains(&format!("client_id={CLIENT_ID}"))
        );

        let stray =
            smol::block_on(pending.finish(&redirect(&pending, "other", ""), &storage, || true));
        assert!(matches!(
            stray,
            Err(FinishError::Redirect(RedirectError::StateMismatch))
        ));
        assert!(token_requests(&seen).is_empty());

        let data =
            smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage, || true))
                .unwrap();
        assert_eq!(data.tokens.unwrap().access, ACCESS);
        let stored = stored(&storage, &base).unwrap();
        assert_eq!(stored.tokens.unwrap().access, ACCESS);
        assert_eq!(stored.client_id, CLIENT_ID);

        let again =
            smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage, || true));
        assert!(matches!(again, Err(FinishError::Spent)));
        let [exchange] = token_requests(&seen).try_into().unwrap();
        let verifier = form_param(&exchange, "code_verifier");
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier)),
            authorize_param(&pending, "code_challenge")
        );
        assert_eq!(authorize_param(&pending, "code_challenge_method"), "S256");
        for name in ["redirect_uri", "resource"] {
            assert_eq!(form_param(&exchange, name), authorize_param(&pending, name));
        }
        assert_eq!(
            form_param(&exchange, "redirect_uri"),
            pending.redirect_uri()
        );
        assert_eq!(form_param(&exchange, "resource"), format!("{base}/mcp"));
        assert_eq!(form_param(&exchange, "code"), CODE);
    }

    /// A sign-in that no longer speaks for the server, checked under its
    /// token lock, stores nothing.
    #[test]
    fn a_superseded_sign_in_stores_nothing() {
        let (base, seen) = spawn_auth_server(false, false, minted());
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let pending = begun(&base, &storage, Some(client()));
        let state = state_of(&pending);

        let result =
            smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage, || false));

        assert!(matches!(result, Err(FinishError::Superseded)), "{result:?}");
        assert_eq!(token_requests(&seen).len(), 1);
        assert!(stored(&storage, &base).is_none());
    }

    /// A client Caudra registers returns to a path of its own for this
    /// server, so a code pasted into another server's sign-in on the shared
    /// path misses it. The next sign-in reuses the client and the path.
    #[test]
    fn a_registered_client_returns_to_a_path_of_its_own() {
        let (base, seen) = spawn_auth_server(false, true, minted());
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let shared = paste_redirect_uri(None);

        let pending = begun(&base, &storage, None);

        let own = pending.redirect_uri().to_owned();
        assert!(own.starts_with(&format!("{shared}/")), "{own}");
        assert_eq!(authorize_param(&pending, "client_id"), REGISTERED_ID);
        assert_eq!(authorize_param(&pending, "redirect_uri"), own);
        let registration = seen
            .try_iter()
            .find(|seen| seen.path == REGISTER_PATH)
            .unwrap();
        let registration: Value = serde_json::from_str(&registration.body).unwrap();
        assert_eq!(registration["redirect_uris"], json!([own]));
        let state = state_of(&pending);
        let on_shared = format!("{shared}?code={CODE}&state={state}");
        assert!(matches!(
            smol::block_on(pending.finish(&on_shared, &storage, || true)),
            Err(FinishError::Redirect(RedirectError::Elsewhere { .. }))
        ));
        smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage, || true)).unwrap();

        let again = begun(&base, &storage, None);

        assert_eq!(again.redirect_uri(), own);
        assert_eq!(authorize_param(&again, "client_id"), REGISTERED_ID);
        assert!(seen.try_iter().all(|seen| seen.path != REGISTER_PATH));
    }

    /// RFC 9207: a code from another issuer, or none named where the server
    /// promised one, is never exchanged.
    #[test_case(false, &format!("&iss={}", urlencoding(OTHER_ISSUER)) ; "other_issuer")]
    #[test_case(true,  ""                                              ; "advertised_but_absent")]
    fn a_code_from_the_wrong_issuer_is_not_exchanged(issuer_advertised: bool, extra: &str) {
        let (base, seen) = spawn_auth_server(issuer_advertised, false, minted());
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let pending = begun(&base, &storage, Some(client()));
        let state = state_of(&pending);

        let result =
            smol::block_on(pending.finish(&redirect(&pending, &state, extra), &storage, || true));

        let Err(FinishError::Failed(error @ McpError::OAuthFailed { .. })) = result else {
            panic!("expected a failed sign-in, got {result:?}");
        };
        assert!(!error.to_string().contains(OTHER_ISSUER), "{error}");
        assert!(token_requests(&seen).is_empty());
        assert!(stored(&storage, &base).is_none());
    }

    /// A token endpoint that repeats what it was sent, and more, leaves no
    /// trace of it in the error or the logs: only the status, the RFC 6749
    /// code, and its description with the submitted values redacted.
    #[test]
    fn a_refused_exchange_repeats_no_secret() {
        let (base, seen) = spawn_auth_server(
            false,
            false,
            TokenAnswer {
                status: BAD_REQUEST,
                body: format!(
                    r#"{{"error":"invalid_grant","error_description":"got {REQUEST_BODY}","debug":"{BODY_CANARY}"}}"#
                ),
            },
        );
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let logs = capture_logs();
        let pending = begun(&base, &storage, Some(client()));
        let state = state_of(&pending);

        let result =
            smol::block_on(pending.finish(&redirect(&pending, &state, ""), &storage, || true));

        let Err(FinishError::Failed(error)) = result else {
            panic!("expected a failed exchange, got {result:?}");
        };
        let [request] = token_requests(&seen).try_into().unwrap();
        assert!(request.contains(&pending.verifier), "{request}");
        let shown = error.to_string();
        assert!(shown.contains("HTTP 400: invalid_grant (got "), "{shown}");
        let logged = logs.text();
        for secret in [CODE, pending.verifier.as_str(), BODY_CANARY] {
            assert!(!shown.contains(secret), "{shown}");
            assert!(!logged.contains(secret), "{logged}");
        }
    }

    fn urlencoding(value: &str) -> String {
        url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
    }
}
