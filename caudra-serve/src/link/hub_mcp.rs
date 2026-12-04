//! The hub's own remote MCP servers, which it lends to the nodes it
//! manages. A node gets a server's definition, read from the hub's global
//! `mcp.toml` as written, in memory only, and never a header value or a
//! token. `GET /api/hub-mcp` lists every server with the nodes it is lent
//! to, and `/api/hub-assignments` gives and takes them, in the file
//! [`super::hub_accounts`] keeps. A stdio server never leaves the hub.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_agent::mcp::config::{RawServerConfig, RawTransport};
use caudra_agent::mcp::file::{McpFile, McpFileError};
use caudra_config::global_config_dir;
use caudra_config::interpolation::holds_reference;
use caudra_config::mcp::{MAX_TIMEOUT_MS, MCP_FILE};
use caudra_link::Acting;
use caudra_link::control::{
    HUB_MCP_VERSION, HubMcpAuth, HubMcpServer, LeaseOutcome, MAX_HUB_MCP_TIMEOUT_MS,
    REFUSED_DEFINITION,
};
use caudra_storage::StateDir;
use caudra_storage::auth::{McpServerName, load_mcp_auth};
use serde::{Deserialize, Serialize};

use super::blocking;
use super::hub_accounts::{Failure, LEASE_NOT_LEASABLE, tenures, unreadable};
use super::hub_providers::REFERENCE_KIND;
use crate::routes::AppState;

pub(crate) const HUB_MCP_PATH: &str = "/api/hub-mcp";
/// Why a node was not given an MCP server: the hub's global `mcp.toml`
/// names no such server, or it signs in otherwise than asked.
pub(crate) const UNKNOWN_MCP_KIND: &str = "unknown_mcp_server";
/// Why a server may not leave the hub: it runs as a process on the hub.
pub(crate) const STDIO_KIND: &str = "stdio";
/// Why a server may not leave the hub yet: it signs in with headers or
/// OAuth, which the hub does not lend.
pub(crate) const SIGNS_IN_KIND: &str = "signs_in";
const STDIO: &str =
    "It runs as a process on the hub, which never leaves it. A hub lends only remote HTTP servers";
const SIGNS_IN: &str = "It signs in with headers or OAuth, which the hub does not lend yet. Only a server that needs neither can be lent";
const REFERENCE: &str = "Its URL reads a variable or a file, which never leaves the hub. Write the URL out in mcp.toml to lend it";
const DEFINITION: &str = "Its timeout is not one a node takes";
const UNSAFE: &str = "Its name or URL is not one a node takes: the URL must be http or https with no user name, password, query, or fragment";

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
/// gets of it: its definition, or why it stays on the hub.
struct Exported {
    transport: &'static str,
    auth: Option<HubMcpAuth>,
    definition: Result<HubMcpServer, &'static str>,
}

impl Exported {
    /// The definition a node gets, or why it gets none.
    fn lent(&self) -> Result<&HubMcpServer, &'static str> {
        let server = self.definition.as_ref().map_err(|code| *code)?;
        match server.auth {
            HubMcpAuth::None => Ok(server),
            HubMcpAuth::Headers | HubMcpAuth::Oauth => Err(SIGNS_IN_KIND),
        }
    }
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
        };
    };
    let signed_in = || {
        McpServerName::new(name)
            .ok()
            .and_then(|server| load_mcp_auth(state_dir, &server, &http.url))
            .is_some_and(|auth| auth.tokens.is_some())
    };
    let auth = if !http.headers.is_empty() {
        HubMcpAuth::Headers
    } else if http.oauth.is_some() || signed_in() {
        HubMcpAuth::Oauth
    } else {
        HubMcpAuth::None
    };
    let definition = if [name, http.url.as_str()].into_iter().any(holds_reference) {
        Err(REFERENCE_KIND)
    } else {
        let mut headers: Vec<String> = http.headers.into_keys().collect();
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
    }
}

/// What a user reads of why the hub keeps a server to itself.
pub(super) fn unlendable_message(reason: &str) -> &'static str {
    match reason {
        STDIO_KIND => STDIO,
        SIGNS_IN_KIND => SIGNS_IN,
        REFERENCE_KIND => REFERENCE,
        REFUSED_DEFINITION => DEFINITION,
        _ => UNSAFE,
    }
}

/// What the hub lends node `id` for MCP server `name`: nothing yet, as a
/// server is lent only without a sign-in.
pub(super) fn lend(id: &str, name: &str) -> LeaseOutcome {
    tracing::warn!(node = %id, server = %name, code = LEASE_NOT_LEASABLE, "refused an MCP server lease");
    LeaseOutcome::Refused {
        code: LEASE_NOT_LEASABLE.to_owned(),
    }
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
    pub nodes: Vec<String>,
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
/// whether it may leave the hub, and which nodes it is lent to.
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
            .map(|(name, exported)| listed(name, exported, &lent))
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
    lent: &BTreeMap<String, Vec<McpHeld>>,
) -> FleetMcpServer {
    let definition = exported.definition.as_ref().ok();
    let unlendable = exported.lent().err();
    FleetMcpServer {
        name: name.to_owned(),
        transport: exported.transport.to_owned(),
        url: definition.map(|server| server.url.clone()),
        auth: exported.auth,
        allow_private: definition.is_some_and(|server| server.allow_private),
        lendable: unlendable.is_none(),
        unlendable: unlendable.map(str::to_owned),
        reason: unlendable.map(|code| unlendable_message(code).to_owned()),
        nodes: lent
            .iter()
            .filter(|(_, held)| held.iter().any(|held| held.name == name))
            .map(|(node, _)| node.clone())
            .collect(),
    }
}
