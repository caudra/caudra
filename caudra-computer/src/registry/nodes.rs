//! Updates of the Caudra node inside enrolled computers, which are independent of the package
//! updates of the same computers.

use caudra_storage::computers::{ComputerKind, ComputerNode};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};

use super::{Computer, ComputerState, Computers, RegistryError};
use crate::backend::Cancel;

const OTHER_HUB: &str = "another machine runs its sessions, so update Caudra from there";
const NO_BUILD: &str = "this machine has no verified Caudra build for it yet";
const BUSY: &str = "it is answering or being changed. Try again once it is idle";
const NOT_ENROLLED: &str = "Caudra was turned off in it since you agreed";

/// How the build chosen for an enrolled computer compares with the one its hub needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeBuild {
    /// It has this machine's newest build. A stopped computer installs it when it next starts.
    Current,
    /// A newer verified build is on this machine, ready to install.
    Ready,
    /// The last restart of its node was never confirmed, so it is installed again.
    Repair,
    /// No verified build this hub can use is on this machine.
    Missing,
    /// It is enrolled with the hub on another machine, which updates it.
    OtherHub,
}

/// An enrolled computer whose Caudra node an update looks at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeUpdate {
    pub id: ComputerId,
    pub name: String,
    pub running: bool,
    pub build: NodeBuild,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum NodeUpdateResult {
    UpToDate,
    /// The node runs the new build. The computer kept running.
    Restarted,
    /// The new build installs when the computer next starts.
    Staged,
    Skipped {
        reason: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
}

impl NodeUpdateResult {
    fn skipped(reason: &str) -> Self {
        Self::Skipped {
            reason: reason.to_owned(),
        }
    }
}

impl NodeBuild {
    fn of(node: &ComputerNode, builds: &[[u8; 32]]) -> Self {
        if node.host != node.hub {
            Self::OtherHub
        } else if builds.is_empty() {
            Self::Missing
        } else if builds.first() != Some(&node.archive_sha256) {
            Self::Ready
        } else if node.restart_revision.is_some() && !node.restart_verified {
            Self::Repair
        } else {
            Self::Current
        }
    }
}

impl Computers {
    /// The digests of the archives on this machine that hold the build its nodes need, newest
    /// first.
    pub async fn node_builds(&self) -> Result<Vec<[u8; 32]>, RegistryError> {
        Ok(self.backend.node_builds().await?)
    }

    /// The enrolled ones of `chosen`. Temporary computers install their build when they launch.
    pub(super) async fn node_updates(
        &self,
        chosen: &[&Computer],
    ) -> Result<Vec<NodeUpdate>, RegistryError> {
        let ids: Vec<_> = chosen
            .iter()
            .filter(|computer| computer.lifecycle.kind != ComputerKind::Disposable)
            .map(|computer| computer.record.id)
            .collect();
        let nodes = self
            .with_store(move |store| {
                ids.into_iter()
                    .filter_map(|id| store.node_enrollment(id).transpose())
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let builds = self.node_builds().await?;
        Ok(chosen
            .iter()
            .filter_map(|computer| {
                let node = nodes
                    .iter()
                    .find(|node| node.computer == computer.record.id)?;
                Some(NodeUpdate {
                    id: node.computer,
                    name: computer.record.name.clone(),
                    running: computer.state == Some(ComputerState::Running),
                    build: NodeBuild::of(node, &builds),
                })
            })
            .collect())
    }

    /// Updates the Caudra node of each of `nodes` in turn. A running computer keeps running
    /// while its node restarts, and a stopped one installs the build when it next starts.
    /// `report` hears each result by its index.
    pub async fn update_nodes(
        &self,
        nodes: &[NodeUpdate],
        report: &(dyn Fn(usize, &NodeUpdateResult) + Send + Sync),
        cancel: &Cancel,
    ) -> Vec<NodeUpdateResult> {
        let mut results = Vec::with_capacity(nodes.len());
        for (index, node) in nodes.iter().enumerate() {
            let result = if cancel.is_cancelled() {
                NodeUpdateResult::Cancelled
            } else {
                self.update_node(node.id)
                    .await
                    .unwrap_or_else(|error| match error {
                        RegistryError::Busy(_) => NodeUpdateResult::skipped(BUSY),
                        error => NodeUpdateResult::Failed {
                            error: error.to_string(),
                        },
                    })
            };
            report(index, &result);
            results.push(result);
        }
        results
    }

    async fn update_node(&self, id: ComputerId) -> Result<NodeUpdateResult, RegistryError> {
        let record = self.record_of(id).await?;
        let Some(node) = self
            .with_store(move |store| store.node_enrollment(id))
            .await?
        else {
            return Ok(NodeUpdateResult::skipped(NOT_ENROLLED));
        };
        let builds = self.node_builds().await?;
        let digest = match (NodeBuild::of(&node, &builds), builds.first()) {
            (NodeBuild::OtherHub, _) => return Ok(NodeUpdateResult::skipped(OTHER_HUB)),
            (NodeBuild::Current, _) => return Ok(NodeUpdateResult::UpToDate),
            (NodeBuild::Repair, _) => node.archive_sha256,
            (NodeBuild::Ready, Some(newest)) => *newest,
            _ => return Ok(NodeUpdateResult::skipped(NO_BUILD)),
        };
        let computer = self.get(&record.name).await?;
        if computer.record.id != id {
            return Err(RegistryError::Replaced(record.name));
        }
        if computer.state == Some(ComputerState::Running) {
            let expected = node.revision;
            self.restart_node(id, computer.lifecycle.revision, digest, move |node, _| {
                node.host == node.hub && node.revision == expected
            })
            .await?;
            return Ok(NodeUpdateResult::Restarted);
        }
        self.set_local_node_archive(id, Some(node.revision), digest)
            .await?;
        Ok(NodeUpdateResult::Staged)
    }
}
