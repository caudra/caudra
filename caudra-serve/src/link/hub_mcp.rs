//! The hub's own remote MCP servers, which it lends to the nodes it
//! manages. A node gets a server's definition, read from the hub's global
//! `mcp.toml` as written, in memory only. What a server signs in with, the
//! values of its headers, their references read again on the hub for each
//! lease, or an access token of the hub's own OAuth sign-in, which the hub
//! renews, is leased per request and never written down. `GET /api/hub-mcp` lists every server with the nodes it is lent
//! to and whether the hub is signed in to it, and `/api/hub-assignments`
//! gives and takes them, in the file [`super::hub_accounts`] keeps. A stdio
//! server never leaves the hub.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_agent::mcp::config::{RawServerConfig, RawTransport};
use caudra_agent::mcp::file::{McpFile, McpFileError};
use caudra_agent::mcp::oauth::silent_refresh;
use caudra_config::global_config_dir;
use caudra_config::interpolation::{Lookup, expand_str, holds_reference};
use caudra_config::mcp::{MAX_TIMEOUT_MS, MCP_FILE};
use caudra_link::Acting;
use caudra_link::control::{
    HUB_MCP_VERSION, HubMcpAuth, HubMcpServer, LeaseGrant, LeaseOutcome, LeasedSecret,
    MAX_HUB_MCP_TIMEOUT_MS, REFUSED_DEFINITION, REFUSED_STALE_DEFINITION, header_value_takes,
};
use caudra_link::identity::Locator;
use caudra_providers::accounts::hub::Lease;
use caudra_storage::StateDir;
use caudra_storage::auth::{
    McpAuthData, McpServerName, OAuthTokens, hold_mcp_auth, load_mcp_auth, now_millis,
};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::hub_accounts::{
    Failure, Granted, LEASE_FAILED, LEASE_NOT_ASSIGNED, LEASE_NOT_LEASABLE, LEASE_NOT_MANAGING,
    LEASE_SIGNED_OUT, LEASE_TOO_LARGE, managed_in, tenures, unreadable,
};
use super::hub_leases::LEASE_TERM;
use super::lease_work::Lent;
use super::{LinkHub, blocking};
use crate::routes::AppState;

pub(crate) const HUB_MCP_PATH: &str = "/api/hub-mcp";
/// Why a node was not given an MCP server: the hub's global `mcp.toml`
/// names no such server, or it signs in otherwise than asked.
pub(crate) const UNKNOWN_MCP_KIND: &str = "unknown_mcp_server";
/// Why a server may not leave the hub: it runs as a process on the hub.
pub(crate) const STDIO_KIND: &str = "stdio";
/// Why a server may not leave the hub: `mcp.toml` turns it off.
pub(crate) const DISABLED_KIND: &str = "disabled";
/// Why a server may not leave the hub now: its URL reads a variable that is
/// not set on the hub, or a file it cannot read.
pub(crate) const URL_UNRESOLVED_KIND: &str = "url_unresolved";
/// Why the hub lends no header values now: one reads a variable that is not
/// set on the hub, or a file it cannot read.
pub(crate) const HEADER_UNRESOLVED_KIND: &str = "header_unresolved";
/// Why a server may not leave the hub: it sends headers and signs in with
/// OAuth too, where a node is lent one or the other.
pub(crate) const SIGNS_IN_TWICE_KIND: &str = "headers_and_oauth";
/// Why a server may not leave the hub: a header value is not one HTTP
/// carries, or its headers do not fit in one link message.
pub(crate) const HEADER_VALUES_KIND: &str = "header_values";
const STDIO: &str =
    "It runs as a process on the hub, which never leaves it. A hub lends only remote HTTP servers";
const URL_UNRESOLVED: &str = "Its URL reads a variable that is not set on the hub, or a file the hub cannot read. Set it, or write the URL out in mcp.toml, to lend it";
const DISABLED: &str = "It is turned off, so no node gets it until you turn it on";
const SIGNS_IN_TWICE: &str =
    "It sends headers and signs in with OAuth too. A hub lends a server that signs in one way only";
const HEADER_VALUES: &str = "A header value holds a line break or a character HTTP does not carry, or the headers are too long to lend";
const DEFINITION: &str = "Its timeout or header names are not ones a node takes. A lent server may not set a header such as Host or Content-Length, or one the MCP transport sets itself";
const UNSAFE: &str = "Its name or URL is not one a node takes: the URL must be http or https with no user name, password, query, or fragment";
/// Keys the hub's renewals of its MCP sign-ins apart from its accounts'
/// in the lends its lease work shares, as no provider is named so.
const MCP_LEND: &str = "mcp:";
/// Parts the server's name from its definition's digest in what a renewal
/// is shared by.
const LEND_SEPARATOR: char = '/';
/// What [`HubMcpServer::sign_in`] names a sign-in stored before Caudra
/// named them, so signing it out still moves it.
const UNNAMED_SIGN_IN: &str = "unnamed";
/// How long the hub leaves a sign-in be after its server refused to renew
/// it for now, as busy or failing, before it asks again.
const RENEWAL_BACKOFF: Duration = Duration::from_secs(30);
/// What the hub's keyed digest of a hidden URL is for, so it matches no
/// other digest the hub makes with its secret.
const URL_MARK_PURPOSE: &str = "hub-mcp-url";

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
/// of the headers it sends as written, whose references only a lease reads.
struct Exported {
    transport: &'static str,
    auth: Option<HubMcpAuth>,
    /// The URL as `mcp.toml` writes it, for a remote server.
    written_url: Option<String>,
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
/// in memory only: the last refusal of each server to renew one. A sign-in
/// refused for good is never spent again, and the hub answers signed out
/// until someone signs in on the hub again. One refused for now is left be
/// for [`RENEWAL_BACKOFF`].
#[derive(Default)]
pub(super) struct McpSignIns(Mutex<HashMap<String, Refusal>>);

/// How a server last refused to renew one of the hub's sign-ins.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Refusal {
    ForGood(Fingerprint),
    Until(Fingerprint, Instant),
}

/// Tells one stored sign-in from another without its secret: its name and
/// a digest of its refresh token, which a renewal may rotate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    sign_in: Option<String>,
    refresh: [u8; 32],
}

impl Fingerprint {
    fn of(stored: &McpAuthData) -> Option<Self> {
        let tokens = stored.tokens.as_ref()?;
        Some(Self {
            sign_in: stored.sign_in.clone(),
            refresh: Sha256::digest(tokens.refresh.as_bytes()).into(),
        })
    }
}

impl McpSignIns {
    fn refusals(&self) -> MutexGuard<'_, HashMap<String, Refusal>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether server `name` refused the sign-in `print` for good.
    fn refuses(&self, name: &str, print: &Fingerprint) -> bool {
        matches!(self.refusals().get(name), Some(Refusal::ForGood(refused)) if refused == print)
    }

    /// Whether server `name` refused the sign-in `print` for now, until
    /// after `now`.
    fn waits(&self, name: &str, print: &Fingerprint, now: Instant) -> bool {
        matches!(self.refusals().get(name), Some(Refusal::Until(refused, until)) if refused == print && now < *until)
    }

    fn note(&self, name: &str, refusal: Refusal) {
        self.refusals().insert(name.to_owned(), refusal);
    }

    fn renewed(&self, name: &str) {
        self.refusals().remove(name);
    }

    /// Where the hub's sign-in to server `name` at `url` stands now: signed
    /// out once its access token expired with nothing to renew it.
    fn state(&self, store: &StateDir, name: &str, url: &str) -> SignIn {
        let stored = McpServerName::new(name)
            .ok()
            .and_then(|server| load_mcp_auth(store, &server, url));
        let Some((print, tokens)) = stored
            .as_ref()
            .and_then(|stored| Some((Fingerprint::of(stored)?, stored.tokens.as_ref()?)))
        else {
            return SignIn::SignedOut;
        };
        if self.refuses(name, &print) {
            SignIn::Refused
        } else if tokens.refresh.is_empty() && tokens.is_hard_expired() {
            SignIn::SignedOut
        } else {
            SignIn::SignedIn
        }
    }
}

/// What [`HubMcpServer::sign_in`] names `stored`'s sign-in.
fn named(stored: &McpAuthData) -> String {
    stored
        .sign_in
        .clone()
        .unwrap_or_else(|| UNNAMED_SIGN_IN.to_owned())
}

/// The grant that lends the values `headers`.
fn headers_grant(headers: &BTreeMap<String, String>) -> LeaseGrant {
    LeaseGrant::Headers {
        headers: headers
            .iter()
            .map(|(header, value)| (header.clone(), LeasedSecret::new(value.as_str())))
            .collect(),
    }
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
/// global `mcp.toml` at `file` as written, so a reference is expanded only
/// into what a lease carries.
#[derive(Default)]
pub(super) struct McpExports {
    file: PathBuf,
    servers: BTreeMap<String, Exported>,
}

impl McpExports {
    pub(super) fn read(links: &LinkHub) -> Result<Self, McpFileError> {
        let Some(file) = hub_mcp_file() else {
            return Ok(Self::default());
        };
        let servers = McpFile::load(&file)?
            .servers()?
            .into_iter()
            .map(|(name, server)| {
                let exported = exported(&name, server, &file, links);
                (name, exported)
            })
            .collect();
        Ok(Self { file, servers })
    }

    /// The definition a node gets for `held`, while it may leave the hub
    /// and signs in as it did when it was assigned.
    pub(super) fn lendable(&self, held: &McpHeld) -> Option<&HubMcpServer> {
        let server = self.servers.get(&held.name)?.lent().ok()?;
        ((server.auth == HubMcpAuth::None) == held.keyless).then_some(server)
    }

    /// Whether server `name` may leave the hub, and without a sign-in, or
    /// why it stays; `None` when the hub defines no such server.
    pub(super) fn offered(&self, name: &str) -> Option<Result<bool, &'static str>> {
        let exported = self.servers.get(name)?;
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

/// Where a server whose URL `mcp.toml` at `file` writes as `written` sends
/// now, with the mark that stands in for it while a reference hides it, or
/// the code that says the hub cannot read the reference now.
fn resolved_url(
    written: &str,
    file: &Path,
    links: &LinkHub,
) -> Result<(String, Option<String>), &'static str> {
    if !holds_reference(written) {
        return Ok((written.to_owned(), None));
    }
    let sent = expand_str(written, Lookup::Global(file)).map_err(|_| URL_UNRESOLVED_KIND)?;
    let written_len = (written.len() as u64).to_be_bytes();
    let marked = [&written_len, written.as_bytes(), sent.as_bytes()].concat();
    let mark = URL_SAFE_NO_PAD.encode(links.auth.keyed_digest(URL_MARK_PURPOSE, &marked));
    Ok((sent, Some(mark)))
}

fn exported(name: &str, server: RawServerConfig, file: &Path, links: &LinkHub) -> Exported {
    let RawTransport::Http(http) = server.transport else {
        return Exported {
            transport: STDIO_KIND,
            auth: None,
            written_url: None,
            definition: Err(STDIO_KIND),
            header_values: BTreeMap::new(),
        };
    };
    let resolved = resolved_url(&http.url, file, links);
    let sent_url = resolved
        .as_ref()
        .map_or(http.url.as_str(), |(sent, _)| sent);
    let sign_in = McpServerName::new(name)
        .ok()
        .and_then(|server| load_mcp_auth(&links.store, &server, sent_url))
        .filter(|stored| stored.tokens.is_some())
        .map(|stored| named(&stored));
    let signs_in_with_oauth = http.oauth.is_some() || sign_in.is_some();
    let auth = if !http.headers.is_empty() {
        HubMcpAuth::Headers
    } else if signs_in_with_oauth {
        HubMcpAuth::Oauth
    } else {
        HubMcpAuth::None
    };
    let header_values: BTreeMap<String, String> = http.headers.into_iter().collect();
    let definition = if !server.enabled {
        Err(DISABLED_KIND)
    } else if auth == HubMcpAuth::Headers && signs_in_with_oauth {
        Err(SIGNS_IN_TWICE_KIND)
    } else if !header_values
        .values()
        .filter(|value| !holds_reference(value))
        .all(|value| header_value_takes(value))
        || !headers_grant(&header_values).fits()
    {
        Err(HEADER_VALUES_KIND)
    } else {
        resolved.and_then(|(sent, url_mark)| {
            let mut headers: Vec<String> = header_values.keys().cloned().collect();
            headers.sort_by_key(|header| header.to_ascii_lowercase());
            let lent = HubMcpServer {
                version: HUB_MCP_VERSION,
                name: name.to_owned(),
                url: sent,
                timeout: server.timeout,
                auth,
                allow_private: http.allow_private,
                headers,
                sign_in: sign_in.filter(|_| auth == HubMcpAuth::Oauth),
                url_hidden: url_mark.is_some(),
                url_mark,
                unknown: BTreeMap::new(),
            };
            match lent.problem() {
                Some(code) => Err(code),
                None => Ok(lent),
            }
        })
    };
    Exported {
        transport: caudra_agent::mcp::config::HTTP_TRANSPORT,
        auth: Some(auth),
        written_url: Some(http.url),
        definition,
        header_values,
    }
}

/// What a user reads of why the hub keeps a server to itself.
pub(super) fn unlendable_message(reason: &str) -> &'static str {
    match reason {
        STDIO_KIND => STDIO,
        URL_UNRESOLVED_KIND => URL_UNRESOLVED,
        DISABLED_KIND => DISABLED,
        SIGNS_IN_TWICE_KIND => SIGNS_IN_TWICE,
        HEADER_VALUES_KIND => HEADER_VALUES,
        REFUSED_DEFINITION => DEFINITION,
        _ => UNSAFE,
    }
}

/// What server `name` signs in with, as the hub lends it: header values as
/// `mcp.toml` at `file` writes them, or the hub's OAuth sign-in.
#[derive(PartialEq, Eq)]
enum SignsIn {
    Headers {
        written: BTreeMap<String, String>,
        file: PathBuf,
    },
    OAuth {
        url: String,
        sign_in: Option<String>,
    },
}

/// What node `id` may be lent of server `name` now: what it signs in
/// with, the tenure of this hub's management it is lent in, and the digest
/// of its definition.
struct Lending {
    signs_in: SignsIn,
    tenure: Locator,
    digest: String,
}

/// What the hub lends node `id` for its MCP server `name`, whose
/// definition the node holds by its digest `definition`: the values of its
/// headers, or an access token of the hub's own sign-in, renewed while it
/// is `rejected`, the one the server just turned away. Refused unless the
/// node may use the server now, signed in, with that definition, both when
/// asked and once what it lends is ready.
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
    let lending = match may_lend(links, id, name, definition) {
        Ok(lending) => lending,
        Err(code) => return refused(code),
    };
    let (grant, until_ms) = match &lending.signs_in {
        SignsIn::Headers { written, file } => match sent_headers(written, file) {
            Ok(sent) => (
                headers_grant(&sent),
                now_millis().saturating_add(LEASE_TERM.as_millis() as u64),
            ),
            Err(Unsent { header, code }) => {
                tracing::warn!(node = %id, server = %name, %header, code, "refused an MCP server lease, as a header has no value the hub can send");
                return LeaseOutcome::Refused {
                    code: code.to_owned(),
                };
            }
        },
        SignsIn::OAuth { url, sign_in } => {
            match lend_token(
                links,
                name,
                url,
                &lending.digest,
                sign_in.as_deref(),
                rejected,
            ) {
                Lent::Lease(Lease::Access(tokens)) => (
                    LeaseGrant::Access {
                        access: LeasedSecret::new(tokens.access),
                        expires_ms: tokens.expires,
                        account_id: None,
                    },
                    tokens.expires,
                ),
                Lent::SignedOut => return refused(LEASE_SIGNED_OUT),
                Lent::Lease(Lease::ApiKey { .. }) | Lent::Failed => return refused(LEASE_FAILED),
            }
        }
    };
    if !grant.fits() {
        return refused(LEASE_TOO_LARGE);
    }
    loop {
        match may_lend(links, id, name, definition) {
            Ok(still) if still.tenure != lending.tenure => return refused(LEASE_NOT_MANAGING),
            Ok(still) if still.signs_in != lending.signs_in => return refused(LEASE_FAILED),
            Ok(_) => {}
            Err(code) => return refused(code),
        }
        if links.hub_accounts.note_grant(
            id,
            generation,
            Granted::McpServer(name.to_owned()),
            lending.tenure.clone(),
            until_ms,
        ) {
            return LeaseOutcome::Granted {
                grant,
                tenure: lending.tenure,
            };
        }
        generation = links.hub_accounts.generation(id);
    }
}

/// What node `id` may be lent of server `name` now, or the code that
/// refuses it. It is lent only with the definition the node holds.
fn may_lend(
    links: &LinkHub,
    id: &str,
    name: &str,
    definition: Option<&str>,
) -> Result<Lending, &'static str> {
    let Some(tenure) = managed_in(links, id).ok().flatten() else {
        return Err(LEASE_NOT_MANAGING);
    };
    if !links.hub_accounts.allows_mcp(id, &tenure, name) {
        return Err(LEASE_NOT_ASSIGNED);
    }
    let mut exports = McpExports::read(links).map_err(|_| LEASE_FAILED)?;
    let Some(exported) = exports.servers.remove(name) else {
        return Err(LEASE_NOT_LEASABLE);
    };
    let server = exported.definition.map_err(|_| LEASE_NOT_LEASABLE)?;
    let digest = server.digest();
    if definition != Some(digest.as_str()) {
        return Err(REFUSED_STALE_DEFINITION);
    }
    let signs_in = match server.auth {
        HubMcpAuth::None => return Err(LEASE_NOT_LEASABLE),
        HubMcpAuth::Headers => SignsIn::Headers {
            written: exported.header_values,
            file: exports.file,
        },
        HubMcpAuth::Oauth => SignsIn::OAuth {
            url: server.url,
            sign_in: server.sign_in,
        },
    };
    Ok(Lending {
        signs_in,
        tenure,
        digest,
    })
}

/// A header whose value the hub cannot send now, and the code that says why.
struct Unsent<'a> {
    header: &'a str,
    code: &'static str,
}

/// The values the headers `written` in `mcp.toml` at `file` send now, each
/// reference read again on the hub, so a changed variable or file reaches
/// the next lease. Refused for the first header whose reference reads
/// nothing, or whose value HTTP does not carry.
fn sent_headers<'a>(
    written: &'a BTreeMap<String, String>,
    file: &Path,
) -> Result<BTreeMap<String, String>, Unsent<'a>> {
    written
        .iter()
        .map(|(header, value)| {
            let unsent = |code| Unsent { header, code };
            let sent = expand_str(value, Lookup::Global(file))
                .map_err(|_| unsent(HEADER_UNRESOLVED_KIND))?;
            if header_value_takes(&sent) {
                Ok((header.clone(), sent))
            } else {
                Err(unsent(HEADER_VALUES_KIND))
            }
        })
        .collect()
}

/// An access token of the hub's sign-in `sign_in` to server `name` at
/// `url`, renewed under the sign-in's lock while it expires or is
/// `rejected`, and one renewal for every request that asks the same of the
/// definition `digest` at once. Once the server refuses a renewal for good,
/// the hub answers signed out without asking it again until someone signs
/// in on the hub again. One it refuses for now is not asked again for
/// [`RENEWAL_BACKOFF`].
fn lend_token(
    links: &LinkHub,
    name: &str,
    url: &str,
    digest: &str,
    sign_in: Option<&str>,
    rejected: Option<&LeasedSecret>,
) -> Lent {
    let rejected = rejected.map(LeasedSecret::expose);
    let shared = format!("{name}{LEND_SEPARATOR}{digest}");
    links.lease_work.lend(MCP_LEND, &shared, rejected, || {
        let Ok(server) = McpServerName::new(name) else {
            return Lent::Failed;
        };
        let stored = || load_mcp_auth(&links.store, &server, url).filter(|data| data.tokens.is_some());
        let Some(before) = stored() else {
            return Lent::SignedOut;
        };
        let Some(print) = Fingerprint::of(&before).filter(|_| sign_in == Some(named(&before).as_str())) else {
            return Lent::Failed;
        };
        let sign_ins = &links.mcp_sign_ins;
        if sign_ins.refuses(name, &print) {
            return Lent::SignedOut;
        }
        if sign_ins.waits(name, &print, Instant::now()) {
            return Lent::Failed;
        }
        match future::block_on(silent_refresh(&links.store, name, url, None, rejected)) {
            Ok(Some(data)) if sign_in == Some(named(&data).as_str()) => {
                data.tokens.map_or(Lent::SignedOut, |tokens| {
                    sign_ins.renewed(name);
                    Lent::Lease(Lease::Access(OAuthTokens {
                        refresh: String::new(),
                        ..tokens
                    }))
                })
            }
            Ok(Some(_)) => Lent::Failed,
            Ok(None) => Lent::SignedOut,
            Err(error) if error.refused_for_good() => {
                let tried = hold_mcp_auth(&links.store, &server).is_ok_and(|_lock| {
                    stored().and_then(|after| Fingerprint::of(&after)).as_ref() == Some(&print)
                });
                if !tried {
                    return Lent::Failed;
                }
                sign_ins.note(name, Refusal::ForGood(print));
                tracing::warn!(server = %name, kind = error.kind(), "the server refused for good to renew the hub's MCP sign-in");
                Lent::SignedOut
            }
            Err(error) => {
                sign_ins.note(name, Refusal::Until(print, Instant::now() + RENEWAL_BACKOFF));
                tracing::warn!(server = %name, kind = error.kind(), "could not renew the hub's MCP sign-in to lend it");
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
    /// Whether its URL reads a reference, so only the hub's own
    /// `caudra mcp auth` signs in to it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub url_reference: bool,
    /// The headers whose `{env:NAME}` or `{file:PATH}` reads nothing on the
    /// hub now, so it lends no value for them until it does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<String>,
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
        let exports = McpExports::read(&links)?;
        let servers = exports
            .servers
            .iter()
            .map(|(name, exported)| {
                let definition = exported.definition.as_ref().ok();
                let sign_in = definition
                    .filter(|server| server.auth == HubMcpAuth::Oauth)
                    .map(|server| links.mcp_sign_ins.state(&links.store, name, &server.url));
                let unresolved = definition
                    .filter(|server| server.auth == HubMcpAuth::Headers)
                    .map_or_else(Vec::new, |_| {
                        unresolved(&exported.header_values, &exports.file)
                    });
                listed(name, exported, sign_in, unresolved, &lent)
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

/// The headers `written` in `mcp.toml` at `file` whose reference reads
/// nothing on the hub now.
fn unresolved(written: &BTreeMap<String, String>, file: &Path) -> Vec<String> {
    written
        .iter()
        .filter(|(_, value)| expand_str(value, Lookup::Global(file)).is_err())
        .map(|(header, _)| header.clone())
        .collect()
}

fn listed(
    name: &str,
    exported: &Exported,
    sign_in: Option<SignIn>,
    unresolved: Vec<String>,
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
        url: definition.and(exported.written_url.clone()),
        auth: exported.auth,
        allow_private: definition.is_some_and(|server| server.allow_private),
        lendable: unlendable.is_none(),
        unlendable: unlendable.map(str::to_owned),
        reason: unlendable.map(|code| unlendable_message(code).to_owned()),
        headers: definition.map_or_else(Vec::new, |server| server.headers.clone()),
        sign_in,
        url_reference: exported.written_url.as_deref().is_some_and(holds_reference),
        unresolved,
        nodes: holding(false).collect(),
        shared_identity: signed_in && holding(true).nth(1).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Instant;

    use caudra_agent::mcp::config::HTTP_TRANSPORT;
    use caudra_link::control::{HUB_MCP_VERSION, HubMcpAuth, HubMcpServer};
    use caudra_storage::StateDir;
    use caudra_storage::auth::{McpAuthData, McpServerName, OAuthTokens, save_mcp_auth};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Exported, Fingerprint, McpHeld, McpSignIns, RENEWAL_BACKOFF, Refusal, SignIn, listed,
    };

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
    const FIRST_SIGN_IN: &str = "first-sign-in";
    const SECOND_SIGN_IN: &str = "second-sign-in";

    fn exported(auth: HubMcpAuth) -> Exported {
        Exported {
            transport: HTTP_TRANSPORT,
            auth: Some(auth),
            written_url: Some(URL.to_owned()),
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
                sign_in: None,
                url_hidden: false,
                url_mark: None,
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

        let listed = listed(NAME, &exported(auth), sign_in, Vec::new(), &lent);

        assert_eq!(listed.shared_identity, shared);
        assert_eq!(listed.nodes, nodes);
    }

    fn signed_in(
        store: &StateDir,
        refresh: &str,
        sign_in: Option<&str>,
        expires: u64,
    ) -> McpAuthData {
        let data = McpAuthData {
            server_url: URL.to_owned(),
            tokens: Some(OAuthTokens {
                access: ACCESS.to_owned(),
                refresh: refresh.to_owned(),
                expires,
                account_id: None,
            }),
            client_id: CLIENT_ID.to_owned(),
            client_secret: None,
            client_secret_expires_at: None,
            redirect_uri: None,
            token_endpoint: None,
            issuer: None,
            sign_in: sign_in.map(str::to_owned),
        };
        save_mcp_auth(store, &McpServerName::new(NAME).unwrap(), &data).unwrap();
        data
    }

    /// A sign-in the server refused to renew for good stays refused until
    /// another replaces it, even one that the server gave the same refresh
    /// token.
    #[test_case(NEW_REFRESH, Some(FIRST_SIGN_IN) ; "a_new_refresh_token")]
    #[test_case(REFUSED_REFRESH, Some(SECOND_SIGN_IN) ; "the_same_refresh_token")]
    fn a_sign_in_whose_renewal_the_server_refused_stays_refused_until_another(
        refresh: &str,
        sign_in: Option<&str>,
    ) {
        let state = TempDir::new().unwrap();
        let store = StateDir::from_path(state.path().to_path_buf());
        let sign_ins = McpSignIns::default();
        let before = sign_ins.state(&store, NAME, URL);
        let refused = signed_in(&store, REFUSED_REFRESH, Some(FIRST_SIGN_IN), u64::MAX);
        sign_ins.note(NAME, Refusal::ForGood(Fingerprint::of(&refused).unwrap()));

        let after_refusal = sign_ins.state(&store, NAME, URL);
        signed_in(&store, refresh, sign_in, u64::MAX);
        let after_new_sign_in = sign_ins.state(&store, NAME, URL);

        assert_eq!(
            [before, after_refusal, after_new_sign_in],
            [SignIn::SignedOut, SignIn::Refused, SignIn::SignedIn]
        );
    }

    /// An access token that expired with no refresh token to renew it
    /// leaves the hub signed out.
    #[test_case("", 0, SignIn::SignedOut ; "expired_with_nothing_to_renew_it")]
    #[test_case("", u64::MAX, SignIn::SignedIn ; "unexpired_with_nothing_to_renew_it")]
    #[test_case(NEW_REFRESH, 0, SignIn::SignedIn ; "expired_and_renewable")]
    fn a_sign_in_stands_while_it_can_lend_a_token(refresh: &str, expires: u64, stands: SignIn) {
        let state = TempDir::new().unwrap();
        let store = StateDir::from_path(state.path().to_path_buf());
        signed_in(&store, refresh, Some(FIRST_SIGN_IN), expires);

        assert_eq!(McpSignIns::default().state(&store, NAME, URL), stands);
    }

    /// A sign-in a server refused for now is left be until the back-off
    /// ends, and another sign-in is asked at once.
    #[test]
    fn a_sign_in_refused_for_now_waits_out_the_backoff() {
        let state = TempDir::new().unwrap();
        let store = StateDir::from_path(state.path().to_path_buf());
        let sign_ins = McpSignIns::default();
        let print =
            Fingerprint::of(&signed_in(&store, REFUSED_REFRESH, Some(FIRST_SIGN_IN), 0)).unwrap();
        let other =
            Fingerprint::of(&signed_in(&store, REFUSED_REFRESH, Some(SECOND_SIGN_IN), 0)).unwrap();
        let now = Instant::now();
        sign_ins.note(NAME, Refusal::Until(print.clone(), now + RENEWAL_BACKOFF));

        assert_eq!(
            [
                sign_ins.waits(NAME, &print, now),
                sign_ins.waits(NAME, &print, now + RENEWAL_BACKOFF),
                sign_ins.waits(NAME, &other, now),
                sign_ins.refuses(NAME, &print),
            ],
            [true, false, false, false]
        );
    }
}
