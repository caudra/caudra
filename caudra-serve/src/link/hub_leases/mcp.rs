//! The node's end of the remote MCP servers its managing hub lends: their
//! definitions, in memory only and bound to the tenure the hub told them
//! in, screened against the names the node's own global `mcp.toml` takes.
//! Each change to what the node takes wakes [`HubLeases::mcp_changes`], so
//! running sessions read their MCP servers again.

use std::collections::HashSet;
use std::fs;

use caudra_agent::mcp::file::McpFile;
use caudra_config::global_config_dir;
use caudra_config::mcp::MCP_FILE;
use caudra_link::control::{
    HubMcpAuth, HubMcpServer, MAX_HUB_MCP_SERVERS, Message, REFUSED_DEFINITION, REFUSED_NAME_TAKEN,
    REFUSED_TOO_MANY, RefusedMcpServer,
};
use caudra_link::identity::Locator;
use caudra_providers::accounts::hub::{LentMcp, LentMcpAuth, LentMcpServer, RefusedMcp};
use tokio::sync::watch;

use super::{FileStamp, HubLeases, Leasing};

/// The servers a hub lends, screened against `mcp.toml` as `stamp` found
/// it: all it told, those the node took, and those it refused.
#[derive(Default)]
pub(super) struct McpScreen {
    all: Vec<HubMcpServer>,
    stamp: Option<FileStamp>,
    servers: Vec<LentMcpServer>,
    pub(super) refused: Vec<RefusedMcpServer>,
}

impl McpScreen {
    pub(super) fn of(all: Vec<HubMcpServer>) -> Self {
        let stamp = mcp_stamp();
        let (servers, refused) = screen_mcp(&all);
        Self {
            all,
            stamp,
            servers,
            refused,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

/// What a hub lends of MCP and the tenure it told it in.
pub(super) struct McpFrom {
    pub(super) hub: String,
    pub(super) tenure: Locator,
    pub(super) screen: McpScreen,
}

impl Leasing {
    pub(super) fn mcp_by(&self, hub: &str) -> Option<&McpFrom> {
        self.mcp.as_ref().filter(|mcp| mcp.hub == hub)
    }

    /// The servers the node takes now, whichever hub lends them.
    pub(super) fn mcp_servers(&self) -> &[LentMcpServer] {
        self.mcp
            .as_ref()
            .map_or(&[], |mcp| mcp.screen.servers.as_slice())
    }

    /// The servers of `hub`'s the node refuses now.
    pub(super) fn refused_mcp(&self, hub: &str) -> Vec<RefusedMcpServer> {
        self.mcp_by(hub)
            .map(|mcp| mcp.screen.refused.clone())
            .unwrap_or_default()
    }

    /// Takes `screen` as what `hub` lends in `tenure`, or drops what it lent
    /// without one or once it lends nothing.
    pub(super) fn keep_mcp(&mut self, hub: &str, tenure: Option<&Locator>, screen: McpScreen) {
        match tenure {
            Some(tenure) if !screen.is_empty() => {
                self.mcp = Some(McpFrom {
                    hub: hub.to_owned(),
                    tenure: tenure.clone(),
                    screen,
                });
            }
            _ if self.mcp_by(hub).is_some() => {
                tracing::info!(%hub, "dropped the MCP servers a hub no longer lends");
                self.mcp = None;
            }
            _ => {}
        }
    }
}

impl HubLeases {
    /// Wakes each time the MCP servers the node takes from its hub change.
    pub(crate) fn mcp_changes(&self) -> watch::Receiver<()> {
        self.mcp_changed.subscribe()
    }

    /// Wakes [`Self::mcp_changes`] when the servers `leasing` takes differ
    /// from `before`.
    pub(super) fn note_mcp(&self, before: &[LentMcpServer], leasing: &Leasing) {
        if leasing.mcp_servers() != before {
            self.mcp_changed.send_modify(|_| {});
        }
    }

    /// Screens the servers the hub lends again once `mcp.toml` changed
    /// since they were screened: one whose name a server of the node's own
    /// took since is dropped, one whose name was freed is taken, and the hub
    /// hears what the node refuses now.
    pub(super) fn rescreen_mcp(&self) {
        let stamp = mcp_stamp();
        let all = match &self.leasing().mcp {
            Some(mcp) if mcp.screen.stamp != stamp => mcp.screen.all.clone(),
            _ => return,
        };
        let screen = McpScreen::of(all);
        let (hub, control, message) = {
            let mut leasing = self.leasing();
            let before = leasing.mcp_servers().to_vec();
            let Some(mcp) = leasing
                .mcp
                .as_mut()
                .filter(|mcp| mcp.screen.all == screen.all)
            else {
                return;
            };
            let refused_moved = mcp.screen.refused != screen.refused;
            mcp.screen = screen;
            let hub = mcp.hub.clone();
            self.note_mcp(&before, &leasing);
            if !refused_moved {
                return;
            }
            tracing::info!(%hub, refused = leasing.refused_mcp(&hub).len(), "screened the hub's MCP servers again as mcp.toml changed");
            let message = Message::HubProvidersRefused {
                refused: leasing.refused_providers.clone(),
                endpoints: leasing
                    .lent_by(&hub)
                    .map(|lent| lent.refused.clone())
                    .unwrap_or_default(),
                mcp: leasing.refused_mcp(&hub),
            };
            let control = leasing.links.get(&hub).map(|(_, control)| control.clone());
            (hub, control, message)
        };
        if let Some(control) = control
            && let Err(error) = control.send(message)
        {
            tracing::debug!(%hub, %error, "could not tell a hub which MCP servers this node refuses now");
        }
    }

    /// What the hub that manages the node now lends of MCP, while it does
    /// so in the tenure it told it in.
    pub(super) fn lent_mcp_now(&self) -> LentMcp {
        self.rescreen_mcp();
        let Some(hub) = self.leasing().mcp.as_ref().map(|mcp| mcp.hub.clone()) else {
            return LentMcp::default();
        };
        let tenure = self.tenure(&hub);
        let leasing = self.leasing();
        leasing
            .mcp_by(&hub)
            .filter(|mcp| tenure.as_ref() == Some(&mcp.tenure))
            .map(|mcp| LentMcp {
                hub: hub.clone(),
                servers: mcp
                    .screen
                    .servers
                    .iter()
                    .map(|server| LentMcpServer {
                        definition: format!("{}/{}", mcp.tenure, server.definition),
                        ..server.clone()
                    })
                    .collect(),
                refused: mcp
                    .screen
                    .refused
                    .iter()
                    .map(|refused| RefusedMcp {
                        name: refused.name.clone(),
                        code: refused.code.clone(),
                    })
                    .collect(),
            })
            .unwrap_or_default()
    }
}

/// The servers among `told` this node takes from its managing hub, and why
/// it refuses each other: over the bounds, out of shape, signing in, which
/// no hub lends yet, or under a name a server of its own global `mcp.toml`
/// already answers to.
fn screen_mcp(told: &[HubMcpServer]) -> (Vec<LentMcpServer>, Vec<RefusedMcpServer>) {
    let own = if told.is_empty() {
        Some(HashSet::new())
    } else {
        own_mcp_names()
    };
    let mut taken: Vec<LentMcpServer> = Vec::new();
    let mut refused = Vec::new();
    for (position, server) in told.iter().enumerate() {
        let code = if position >= MAX_HUB_MCP_SERVERS {
            Some(REFUSED_TOO_MANY)
        } else if let Some(code) = server.problem() {
            Some(code)
        } else if server.auth != HubMcpAuth::None {
            Some(REFUSED_DEFINITION)
        } else if own.as_ref().is_none_or(|own| own.contains(&server.name))
            || taken.iter().any(|kept| kept.name == server.name)
        {
            Some(REFUSED_NAME_TAKEN)
        } else {
            None
        };
        match code {
            None => taken.push(lent(server)),
            Some(code) => {
                tracing::warn!(server = %server.name, code, "refused an MCP server the hub lends");
                refused.push(RefusedMcpServer {
                    name: server.name.clone(),
                    code: code.to_owned(),
                });
            }
        }
    }
    (taken, refused)
}

fn lent(server: &HubMcpServer) -> LentMcpServer {
    LentMcpServer {
        name: server.name.clone(),
        url: server.url.clone(),
        timeout_ms: server.timeout,
        allow_private: server.allow_private,
        auth: match server.auth {
            HubMcpAuth::None => LentMcpAuth::None,
            HubMcpAuth::Headers => LentMcpAuth::Headers,
            HubMcpAuth::Oauth => LentMcpAuth::OAuth,
        },
        definition: server.digest(),
    }
}

/// The names of the servers of this node's own global `mcp.toml`, as it
/// writes them. `None` when it cannot be read, so no lent server is taken
/// under a name the node might use.
fn own_mcp_names() -> Option<HashSet<String>> {
    let Some(directory) = global_config_dir() else {
        return Some(HashSet::new());
    };
    match McpFile::load(&directory.join(MCP_FILE)).and_then(|file| file.servers()) {
        Ok(servers) => Some(servers.into_keys().collect()),
        Err(error) => {
            tracing::warn!(%error, "refused the hub's MCP servers as mcp.toml could not be read");
            None
        }
    }
}

/// When the global `mcp.toml` last changed and its length, `None` while it
/// cannot be read.
fn mcp_stamp() -> Option<FileStamp> {
    let metadata = fs::metadata(global_config_dir()?.join(MCP_FILE)).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}
