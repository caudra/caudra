//! What a hub answers a `native` channel that names no session: every session the linked
//! process that opened it may attach to through the hub, by the node that runs it. The hub
//! sends it as the channel's one frame, then ends the channel.

use caudra_storage::id::CaudraId;
use caudra_terminal_host::status::PaneState;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDirectory {
    pub nodes: Vec<WireDirectoryNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDirectoryNode {
    /// The key a session address names the node by.
    pub node: String,
    /// What the hub calls the node, `None` for the hub itself, which the process that asked
    /// names as it paired with it.
    pub label: Option<String>,
    pub sessions: Vec<WireDirectorySession>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDirectorySession {
    pub session: CaudraId,
    /// Empty until the session's store saved a title.
    pub title: String,
    /// `None` where the node does not say what the session does.
    pub state: Option<PaneState>,
}
