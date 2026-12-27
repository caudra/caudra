//! What a hub answers a `native` channel that names no session: every session the linked
//! process that opened it may attach to through the hub, by the node that runs it. The hub
//! sends it as the channel's one frame, then ends the channel.

use caudra_storage::id::SessionId;
use caudra_terminal_host::status::{BlockKind, PaneState};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use strum::VariantNames;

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
    pub session: SessionId,
    /// Empty until the session's store saved a title.
    pub title: String,
    /// `None` where the node does not say what the session does.
    pub state: Option<WirePaneState>,
}

/// What a session does, as the terminal host's [`PaneState`] says it, owned by the native wire
/// so a change to the terminal host's states never changes v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WirePaneState {
    Idle,
    Working,
    Blocked(Option<WireBlockKind>),
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireBlockKind {
    Permission,
    Question,
    Auth,
}

impl From<PaneState> for WirePaneState {
    fn from(state: PaneState) -> Self {
        match state {
            PaneState::Idle => Self::Idle,
            PaneState::Working => Self::Working,
            PaneState::Blocked(kind) => Self::Blocked(kind.map(WireBlockKind::from)),
            PaneState::Done => Self::Done,
            PaneState::Error => Self::Error,
        }
    }
}

impl From<WirePaneState> for PaneState {
    fn from(state: WirePaneState) -> Self {
        match state {
            WirePaneState::Idle => Self::Idle,
            WirePaneState::Working => Self::Working,
            WirePaneState::Blocked(kind) => Self::Blocked(kind.map(BlockKind::from)),
            WirePaneState::Done => Self::Done,
            WirePaneState::Error => Self::Error,
        }
    }
}

/// v1 is frozen, so a plan, a secret or a stalled provider waiting on the user reads as the
/// question it is to an older reader.
impl From<BlockKind> for WireBlockKind {
    fn from(kind: BlockKind) -> Self {
        match kind {
            BlockKind::Permission => Self::Permission,
            BlockKind::Question | BlockKind::Plan | BlockKind::Secret | BlockKind::Provider => {
                Self::Question
            }
            BlockKind::Auth => Self::Auth,
        }
    }
}

impl From<WireBlockKind> for BlockKind {
    fn from(kind: WireBlockKind) -> Self {
        match kind {
            WireBlockKind::Permission => Self::Permission,
            WireBlockKind::Question => Self::Question,
            WireBlockKind::Auth => Self::Auth,
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(BlockKind::Plan ; "plan")]
    #[test_case(BlockKind::Secret ; "secret")]
    #[test_case(BlockKind::Provider ; "provider")]
    fn a_newer_wait_crosses_v1_as_a_question(kind: BlockKind) {
        assert_eq!(
            WirePaneState::from(PaneState::Blocked(Some(kind))),
            WirePaneState::Blocked(Some(WireBlockKind::Question))
        );
    }
}
