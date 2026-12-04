//! The hub's own remote MCP servers, which it lends to the nodes it
//! manages. A node gets a server's definition, read from the hub's global
//! `mcp.toml` as written, in memory only. What a server signs in with, the
//! literal values of its headers or an access token of the hub's own OAuth
//! sign-in, which the hub renews, is leased per request and never written
//! down. `GET /api/hub-mcp` lists every server with the nodes it is lent
//! to and whether the hub is signed in to it, and `/api/hub-assignments`
//! gives and takes them, in the file [`super::hub_accounts`] keeps. A stdio
//! server never leaves the hub.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_agent::mcp::config::{RawServerConfig, RawTransport};
use caudra_agent::mcp::file::{McpFile, McpFileError};
use caudra_agent::mcp::oauth::{OAuthError, silent_refresh};
use caudra_config::global_config_dir;
use caudra_config::interpolation::holds_reference;
use caudra_config::mcp::{MAX_TIMEOUT_MS, MCP_FILE};
use caudra_link::Acting;
use caudra_link::control::{
    HUB_MCP_VERSION, HubMcpAuth, HubMcpServer, LeaseGrant, LeaseOutcome, LeasedSecret,
    MAX_HUB_MCP_TIMEOUT_MS, REFUSED_DEFINITION, REFUSED_STALE_DEFINITION,
};
use caudra_link::identity::Locator;
use caudra_providers::accounts::hub::Lease;
use caudra_storage::StateDir;
use caudra_storage::auth::{McpServerName, OAuthTokens, load_mcp_auth};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::hub_accounts::{
    Failure, LEASE_FAILED, LEASE_NOT_ASSIGNED, LEASE_NOT_LEASABLE, LEASE_NOT_MANAGING,
    LEASE_SIGNED_OUT, managed_in, tenures, unreadable,
};
use super::hub_providers::REFERENCE_KIND;
use super::lease_work::Lent;
use super::{LinkHub, blocking};
use crate::routes::AppState;

pub(crate) const HUB_MCP_PATH: &str = "/api/hub-mcp";
/// Why a node was not given an MCP server: the hub's global `mcp.toml`
/// names no such server, or it signs in otherwise than asked.
pub(crate) const UNKNOWN_MCP_KIND: &str = "unknown_mcp_server";
/// Why a server may not leave the hub: it runs as a process on the hub.
pub(crate) const STDIO_KIND: &str = "stdio";
/// Why a server may not leave the hub: a header value reads a variable or
/// a file.
pub(crate) const HEADER_REFERENCE_KIND: &str = "header_reference";
/// Why a server may not leave the hub: it sends headers and signs in with
/// OAuth too, where a node is lent one or the other.
pub(crate) const SIGNS_IN_TWICE_KIND: &str = "headers_and_oauth";
const STDIO: &str =
    "It runs as a process on the hub, which never leaves it. A hub lends only remote HTTP servers";
const REFERENCE: &str = "Its URL reads a variable or a file, which never leaves the hub. Write the URL out in mcp.toml to lend it";
const HEADER_REFERENCE: &str = "A header value reads a variable or a file, which never leaves the hub. Write the value out in mcp.toml to lend it";
const SIGNS_IN_TWICE: &str =
    "It sends headers and signs in with OAuth too. A hub lends a server that signs in one way only";
const DEFINITION: &str = "Its timeout or header names are not ones a node takes";
const UNSAFE: &str = "Its name or URL is not one a node takes: the URL must be http or https with no user name, password, query, or fragment";
/// Keys the hub's renewals of its MCP sign-ins apart from its accounts'
/// in the lends its lease work shares, as no provider is named so.
const MCP_LEND: &str = "mcp:";
/// The statuses with which a token endpoint refuses a renewal for good, as
/// a spent or revoked refresh token or a client it no longer knows.
const CLIENT_ERRORS: Range<u16> = 400..500;

const _: () = assert!(MAX_HUB_MCP_TIMEOUT_MS == MAX_TIMEOUT_MS);

#[cfg(test)]
pub(crate) static HUB_MCP_FILE: OnceLock<PathBuf> = OnceLock::new();

/// One of the hub's MCP servers a node may use, by name. `keyless` names a
/// server lent without a sign-in, so a sign-in the hub adds later is lent
/// only once it is assigned again.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpAssignment {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keyless: bool,
}

/// One of the hub's MCP servers a node was given, and who gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpHeld {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keyless: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Acting>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// One of the hub's MCP servers as `mcp.toml` writes it, and what a node
/// gets of it: its definition, or why it stays on the hub, and the values
/// of the headers it sends, which only a lease carries.
struct Exported {
    transport: &'static str,
    auth: Option<HubMcpAuth>,
    definition: Result<HubMcpServer, &'static str>,
    header_values: BTreeMap<String, String>,
}

impl Exported {
    /// The definition a node gets, or why it gets none.
    fn lent(&self) -> Result<&HubMcpServer, &'static str> {
        self.definition.as_ref().map_err(|code| *code)
    }
}

/// What the hub knows of its own OAuth sign-ins to the servers it lends,
/// in memory only: the digest of each refresh token a server refused, so
/// the hub never spends it again and answers signed out until someone
/// signs in on the hub again.
#[derive(Default)]
pub(super) struct McpSignIns(Mutex<HashMap<String, [u8; 32]>>);

impl McpSignIns {
    fn refused(&self) -> MutexGuard<'_, HashMap<String, [u8; 32]>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the server `name` refused `tokens`' refresh token.
    fn refuses(&self, name: &str, tokens: &OAuthTokens) -> bool {
        self.refused().get(name) == Some(&refresh_digest(tokens))
    }

    fn note_refused(&self, name: &str, tokens: &OAuthTokens) {
        self.refused()
            .insert(name.to_owned(), refresh_digest(tokens));
    }

    /// Where the hub's sign-in to server `name` at `url` stands now.
    fn state(&self, store: &StateDir, name: &str, url: &str) -> SignIn {
        let stored = McpServerName::new(name)
            .ok()
            .and_then(|server| load_mcp_auth(store, &server, url));
        match stored.and_then(|data| data.tokens) {
            Some(tokens) if self.refuses(name, &tokens) => SignIn::Refused,
            Some(_) => SignIn::SignedIn,
            None => SignIn::SignedOut,
        }
    }
}

fn refresh_digest(tokens: &OAuthTokens) -> [u8; 32] {
    Sha256::digest(tokens.refresh.as_bytes()).into()
}

/// Where the hub's own OAuth sign-in to a server it lends stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignIn {
    SignedIn,
    SignedOut,
    /// The server refused to renew the hub's sign-in, so the hub lends it
    /// to no node until someone signs in on the hub again.
    Refused,
}

/// What the hub may lend of each of its own MCP servers, read from its
/// global `mcp.toml` as written, so no reference is ever expanded.
#[derive(Default)]
pub(super) struct McpExports(BTreeMap<String, Exported>);

impl McpExports {
    pub(super) fn read(state_dir: &StateDir) -> Result<Self, McpFileError> {
        let Some(path) = hub_mcp_file() else {
            return Ok(Self::default());
        };
        let servers = McpFile::load(&path)?.servers()?;
        Ok(Self(
            servers
                .into_iter()
                .map(|(name, server)| {
                    let exported = exported(&name, server, state_dir);
                    (name, exported)
                })
                .collect(),
        ))
    }

    /// The definition a node gets for `held`, while it may leave the hub
    /// and signs in as it did when it was assigned.
    pub(super) fn lendable(&self, held: &McpHeld) -> Option<&HubMcpServer> {
        let server = self.0.get(&held.name)?.lent().ok()?;
        ((server.auth == HubMcpAuth::None) == held.keyless).then_some(server)
    }

    /// Whether server `name` may leave the hub, and without a sign-in, or
    /// why it stays; `None` when the hub defines no such server.
    pub(super) fn offered(&self, name: &str) -> Option<Result<bool, &'static str>> {
        let exported = self.0.get(name)?;
        Some(
            exported
                .lent()
                .map(|server| server.auth == HubMcpAuth::None),
        )
    }

    /// The definitions a node gets for each of `held` it may use now.
    pub(super) fn lendable_all(&self, held: &[McpHeld]) -> Vec<HubMcpServer> {
        held.iter()
            .filter_map(|held| self.lendable(held))
            .cloned()
            .collect()
    }
}

/// The hub's global `mcp.toml`, or in a test the file [`HUB_MCP_FILE`]
/// names, as a node of the same process reads the global one as its own.
fn hub_mcp_file() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(file) = HUB_MCP_FILE.get() {
        return Some(file.clone());
    }
    Some(global_config_dir()?.join(MCP_FILE))
}

fn exported(name: &str, server: RawServerConfig, state_dir: &StateDir) -> Exported {
    let RawTransport::Http(http) = server.transport else {
        return Exported {
            transport: STDIO_KIND,
            auth: None,
            definition: Err(STDIO_KIND),
            header_values: BTreeMap::new(),
        };
    };
    let signs_in_with_oauth = http.oauth.is_some()
        || McpServerName::new(name)
            .ok()
            .and_then(|server| load_mcp_auth(state_dir, &server, &http.url))
            .is_some_and(|auth| auth.tokens.is_some());
    let auth = if !http.headers.is_empty() {
        HubMcpAuth::Headers
    } else if signs_in_with_oauth {
        HubMcpAuth::Oauth
    } else {
        HubMcpAuth::None
    };
    let header_values: BTreeMap<String, String> = http.headers.into_iter().collect();
    let definition = if [name, http.url.as_str()].into_iter().any(holds_reference) {
        Err(REFERENCE_KIND)
    } else if header_values.values().any(|value| holds_reference(value)) {
        Err(HEADER_REFERENCE_KIND)
    } else if auth == HubMcpAuth::Headers && signs_in_with_oauth {
        Err(SIGNS_IN_TWICE_KIND)
    } else {
        let mut headers: Vec<String> = header_values.keys().cloned().collect();
        headers.sort_by_key(|header| header.to_ascii_lowercase());
        let server = HubMcpServer {
            version: HUB_MCP_VERSION,
            name: name.to_owned(),
            url: http.url,
            timeout: server.timeout,
            auth,
            allow_private: http.allow_private,
            headers,
            unknown: BTreeMap::new(),
        };
        match server.problem() {
            Some(code) => Err(code),
            None => Ok(server),
        }
    };
    Exported {
        transport: caudra_agent::mcp::config::HTTP_TRANSPORT,
        auth: Some(auth),
        definition,
        header_values,
    }
}

/// What a user reads of why the hub keeps a server to itself.
pub(super) fn unlendable_message(reason: &str) -> &'static str {
    match reason {
        STDIO_KIND => STDIO,
        REFERENCE_KIND => REFERENCE,
        HEADER_REFERENCE_KIND => HEADER_REFERENCE,
        SIGNS_IN_TWICE_KIND => SIGNS_IN_TWICE,
        REFUSED_DEFINITION => DEFINITION,
        _ => UNSAFE,
    }
}

/// What server `name` signs in with, as the hub lends it.
enum SignsIn {
    Headers(BTreeMap<String, String>),
    OAuth { url: String },
}

/// What the hub lends node `id` for its MCP server `name`, whose
/// definition the node holds by its digest `definition`: the values of its
/// headers, or an access token of the hub's own sign-in, renewed while it
/// is `rejected`, the one the server just turned away. Refused unless the
/// node may use the server now, signed in, with that definition.
pub(super) fn lend(
    links: &LinkHub,
    id: &str,
    name: &str,
    rejected: Option<&LeasedSecret>,
    definition: Option<&str>,
) -> LeaseOutcome {
    let refused = |code: &str| {
        tracing::warn!(node = %id, server = %name, code, "refused an MCP server lease");
        LeaseOutcome::Refused {
            code: code.to_owned(),
        }
    };
    let mut generation = links.hub_accounts.generation(id);
    let (signs_in, tenure) = match may_lend(links, id, name, definition) {
        Ok(lendable) => lendable,
        Err(code) => return refused(code),
    };
    let grant = match signs_in {
        SignsIn::Headers(headers) => LeaseGrant::Headers {
            headers: headers
                .into_iter()
                .map(|(header, value)| (header, LeasedSecret::new(value)))
                .collect(),
        },
        SignsIn::OAuth { url } => match lend_token(links, name, &url, rejected) {
            Lent::Lease(Lease::Access(tokens)) => LeaseGrant::Access {
                access: LeasedSecret::new(tokens.access),
                expires_ms: tokens.expires,
                account_id: None,
            },
            Lent::SignedOut => return refused(LEASE_SIGNED_OUT),
            Lent::Lease(Lease::ApiKey { .. }) | Lent::Failed => return refused(LEASE_FAILED),
        },
    };
    loop {
        if links.hub_accounts.unmoved(id, generation) {
            return LeaseOutcome::Granted { grant, tenure };
        }
        generation = links.hub_accounts.generation(id);
        let code = match may_lend(links, id, name, definition) {
            Ok((_, still)) if still == tenure => continue,
            Ok(_) => LEASE_NOT_MANAGING,
            Err(code) => code,
        };
        return refused(code);
    }
}

/// What server `name` signs in with when node `id` may be lent it now,
/// with the tenure of this hub's management it is lent in, or the code
/// that refuses it. It is lent only with the definition the node holds.
fn may_lend(
    links: &LinkHub,
    id: &str,
    name: &str,
    definition: Option<&str>,
) -> Result<(SignsIn, Locator), &'static str> {
    let Some(tenure) = managed_in(links, id).ok().flatten() else {
        return Err(LEASE_NOT_MANAGING);
    };
    if !links.hub_accounts.allows_mcp(id, &tenure, name) {
        return Err(LEASE_NOT_ASSIGNED);
    }
    let mut exports = McpExports::read(&links.store).map_err(|_| LEASE_FAILED)?;
    let Some(exported) = exports.0.remove(name) else {
        return Err(LEASE_NOT_LEASABLE);
    };
    let server = exported.definition.map_err(|_| LEASE_NOT_LEASABLE)?;
    if definition != Some(server.digest().as_str()) {
        return Err(REFUSED_STALE_DEFINITION);
    }
    match server.auth {
        HubMcpAuth::None => Err(LEASE_NOT_LEASABLE),
        HubMcpAuth::Headers => Ok((SignsIn::Headers(exported.header_values), tenure)),
        HubMcpAuth::Oauth => Ok((SignsIn::OAuth { url: server.url }, tenure)),
    }
}

/// An access token of the hub's own sign-in to server `name` at `url`,
/// renewed under the sign-in's lock while it expires or is `rejected`, and
/// one renewal for every request that asks the same at once. Once the
/// server refuses a renewal, the hub answers signed out without asking it
/// again until someone signs in on the hub again.
fn lend_token(links: &LinkHub, name: &str, url: &str, rejected: Option<&LeasedSecret>) -> Lent {
    let rejected = rejected.map(LeasedSecret::expose);
    links.lease_work.lend(MCP_LEND, name, rejected, || {
        let Ok(server) = McpServerName::new(name) else {
            return Lent::Failed;
        };
        let stored = || load_mcp_auth(&links.store, &server, url).and_then(|data| data.tokens);
        if stored().is_some_and(|tokens| links.mcp_sign_ins.refuses(name, &tokens)) {
            return Lent::SignedOut;
        }
        match future::block_on(silent_refresh(&links.store, name, url, None, rejected)) {
            Ok(Some(data)) => data.tokens.map_or(Lent::SignedOut, |tokens| {
                Lent::Lease(Lease::Access(OAuthTokens {
                    refresh: String::new(),
                    ..tokens
                }))
            }),
            Ok(None) => Lent::SignedOut,
            Err(OAuthError::ServerRejected { status, .. }) if CLIENT_ERRORS.contains(&status) => {
                if let Some(tokens) = stored() {
                    links.mcp_sign_ins.note_refused(name, &tokens);
                }
                tracing::warn!(server = %name, status, "the server refused to renew the hub's MCP sign-in");
                Lent::SignedOut
            }
            Err(error) => {
                tracing::warn!(server = %name, %error, "could not renew the hub's MCP sign-in to lend it");
                Lent::Failed
            }
        }
    })
}

/// One of the hub's MCP servers across the fleet, with the nodes it is
/// lent to.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetMcpServer {
    pub name: String,
    pub transport: String,
    /// Where it sends, only while its definition may leave the hub, as a
    /// URL it keeps otherwise may carry a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<HubMcpAuth>,
    pub allow_private: bool,
    pub lendable: bool,
    /// Why the hub keeps it to itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlendable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The names of the headers it sends, never their values, while its
    /// definition may leave the hub.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    /// Where the hub's own OAuth sign-in to it stands, for a server that
    /// signs in with OAuth.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<SignIn>,
    pub nodes: Vec<String>,
    /// Whether more than one node signs in as the hub, with its headers or
    /// its OAuth sign-in, as each is lent the hub's one identity.
    pub shared_identity: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetMcpReply {
    pub servers: Vec<FleetMcpServer>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(HUB_MCP_PATH, get(fleet))
}

/// `GET /api/hub-mcp`: every MCP server of the hub's global `mcp.toml`,
/// whether it may leave the hub, whether the hub is signed in to it, and
/// which nodes it is lent to.
async fn fleet(State(state): State<Arc<AppState>>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let answered = blocking(move || -> Result<FleetMcpReply, Failure> {
        let lent = links.hub_accounts.current_mcp(&tenures(&links)?)?;
        let exports = McpExports::read(&links.store)?;
        let servers = exports
            .0
            .iter()
            .map(|(name, exported)| {
                let sign_in = exported
                    .definition
                    .as_ref()
                    .ok()
                    .filter(|server| server.auth == HubMcpAuth::Oauth)
                    .map(|server| links.mcp_sign_ins.state(&links.store, name, &server.url));
                listed(name, exported, sign_in, &lent)
            })
            .collect();
        Ok(FleetMcpReply { servers })
    })
    .await;
    match answered {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

fn listed(
    name: &str,
    exported: &Exported,
    sign_in: Option<SignIn>,
    lent: &BTreeMap<String, Vec<McpHeld>>,
) -> FleetMcpServer {
    let definition = exported.definition.as_ref().ok();
    let unlendable = exported.lent().err();
    let holding = |keyed: bool| {
        lent.iter()
            .filter(move |(_, held)| {
                held.iter()
                    .any(|held| held.name == name && (!keyed || !held.keyless))
            })
            .map(|(node, _)| node.clone())
    };
    let signed_in = match definition.map(|server| server.auth) {
        Some(HubMcpAuth::Headers) => true,
        Some(HubMcpAuth::Oauth) => sign_in == Some(SignIn::SignedIn),
        Some(HubMcpAuth::None) | None => false,
    };
    FleetMcpServer {
        name: name.to_owned(),
        transport: exported.transport.to_owned(),
        url: definition.map(|server| server.url.clone()),
        auth: exported.auth,
        allow_private: definition.is_some_and(|server| server.allow_private),
        lendable: unlendable.is_none(),
        unlendable: unlendable.map(str::to_owned),
        reason: unlendable.map(|code| unlendable_message(code).to_owned()),
        headers: definition.map_or_else(Vec::new, |server| server.headers.clone()),
        sign_in,
        nodes: holding(false).collect(),
        shared_identity: signed_in && holding(true).nth(1).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use caudra_agent::mcp::config::HTTP_TRANSPORT;
    use caudra_link::control::{HUB_MCP_VERSION, HubMcpAuth, HubMcpServer};
    use caudra_storage::StateDir;
    use caudra_storage::auth::{McpAuthData, McpServerName, OAuthTokens, save_mcp_auth};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{Exported, McpHeld, McpSignIns, SignIn, listed};

    const NAME: &str = "manuals";
    const URL: &str = "https://manuals.example.com/mcp";
    const TIMEOUT_MS: u64 = 1_000;
    const AUTHORIZATION: &str = "Authorization";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const CLIENT_ID: &str = "caudra-test";
    const ACCESS: &str = "access-canary";
    const REFUSED_REFRESH: &str = "refresh-canary-refused";
    const NEW_REFRESH: &str = "refresh-canary-new";

    fn exported(auth: HubMcpAuth) -> Exported {
        Exported {
            transport: HTTP_TRANSPORT,
            auth: Some(auth),
            definition: Ok(HubMcpServer {
                version: HUB_MCP_VERSION,
                name: NAME.to_owned(),
                url: URL.to_owned(),
                timeout: TIMEOUT_MS,
                auth,
                allow_private: false,
                headers: match auth {
                    HubMcpAuth::Headers => vec![AUTHORIZATION.to_owned()],
                    HubMcpAuth::None | HubMcpAuth::Oauth => Vec::new(),
                },
                unknown: BTreeMap::new(),
            }),
            header_values: BTreeMap::new(),
        }
    }

    fn holding(nodes: &[&str], keyless: bool) -> BTreeMap<String, Vec<McpHeld>> {
        nodes
            .iter()
            .map(|node| {
                let held = McpHeld {
                    name: NAME.to_owned(),
                    keyless,
                    by: None,
                };
                ((*node).to_owned(), vec![held])
            })
            .collect()
    }

    /// A server shares the hub's one identity once more than one node may
    /// sign in to it as the hub: with its headers, or with its OAuth
    /// sign-in while the hub holds one the server takes.
    #[test_case(HubMcpAuth::Headers, None, &[FIRST, SECOND], true ; "headers_on_two_nodes")]
    #[test_case(HubMcpAuth::Oauth, Some(SignIn::SignedIn), &[FIRST, SECOND], true ; "a_sign_in_on_two_nodes")]
    #[test_case(HubMcpAuth::Oauth, Some(SignIn::SignedOut), &[FIRST, SECOND], false ; "signed_out")]
    #[test_case(HubMcpAuth::Oauth, Some(SignIn::Refused), &[FIRST, SECOND], false ; "a_refused_sign_in")]
    #[test_case(HubMcpAuth::Headers, None, &[FIRST], false ; "headers_on_one_node")]
    #[test_case(HubMcpAuth::None, None, &[FIRST, SECOND], false ; "keyless")]
    fn a_server_shares_the_hubs_identity_once_two_nodes_sign_in_as_the_hub(
        auth: HubMcpAuth,
        sign_in: Option<SignIn>,
        nodes: &[&str],
        shared: bool,
    ) {
        let lent = holding(nodes, auth == HubMcpAuth::None);

        let listed = listed(NAME, &exported(auth), sign_in, &lent);

        assert_eq!(listed.shared_identity, shared);
        assert_eq!(listed.nodes, nodes);
    }

    #[test]
    fn a_sign_in_whose_renewal_the_server_refused_stays_refused_until_another() {
        let state = TempDir::new().unwrap();
        let store = StateDir::from_path(state.path().to_path_buf());
        let sign_ins = McpSignIns::default();
        let sign_in = |refresh: &str| {
            let tokens = OAuthTokens {
                access: ACCESS.to_owned(),
                refresh: refresh.to_owned(),
                expires: 0,
                account_id: None,
            };
            let data = McpAuthData {
                server_url: URL.to_owned(),
                tokens: Some(tokens.clone()),
                client_id: CLIENT_ID.to_owned(),
                client_secret: None,
                client_secret_expires_at: None,
                redirect_uri: None,
                token_endpoint: None,
                issuer: None,
            };
            save_mcp_auth(&store, &McpServerName::new(NAME).unwrap(), &data).unwrap();
            tokens
        };
        let before = sign_ins.state(&store, NAME, URL);
        let refused = sign_in(REFUSED_REFRESH);
        sign_ins.note_refused(NAME, &refused);

        let after_refusal = sign_ins.state(&store, NAME, URL);
        sign_in(NEW_REFRESH);
        let after_new_sign_in = sign_ins.state(&store, NAME, URL);

        assert_eq!(
            [before, after_refusal, after_new_sign_in],
            [SignIn::SignedOut, SignIn::Refused, SignIn::SignedIn]
        );
    }
}
