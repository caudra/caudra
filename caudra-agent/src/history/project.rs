//! Which sessions count as one project's history, shared by the `history` module and the UI.

use std::path::Path;

use caudra_storage::history_search::{ProjectScope, WorkspaceIdentity};
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_workspace::WorkspaceSession;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryProject {
    /// What prompts, rules and result rows name the project by.
    pub label: String,
    pub scope: ProjectScope,
}

impl HistoryProject {
    /// A local project: its main checkout and every verified linked worktree, named by the main
    /// checkout. Outside a repository, the directory alone. Reads the filesystem.
    pub fn local(cwd: &Path) -> Self {
        let (root, scope) = ProjectScope::local(cwd);
        Self {
            label: root.display().to_string(),
            scope,
        }
    }

    /// The project a session works in: its remote workspace's, or the local one `cwd` is in.
    pub fn of_session(cwd: &Path, workspace: Option<&WorkspaceSession>) -> Self {
        workspace
            .and_then(remote_identity)
            .map_or_else(|| Self::local(cwd), Self::workspace)
    }

    /// A remote workspace's project, every directory of it.
    pub fn workspace(identity: WorkspaceIdentity) -> Self {
        Self {
            label: identity.project.clone(),
            scope: ProjectScope::Workspace(identity),
        }
    }
}

/// The identity of the remote workspace a session works in, or `None` on this machine.
pub fn remote_identity(workspace: &WorkspaceSession) -> Option<WorkspaceIdentity> {
    StoredWorkspaceBinding::new_with_cursor(
        workspace.binding().clone(),
        workspace.cursor().clone(),
        None,
    )
    .ok()
    .filter(|binding| !binding.is_local())
    .map(|binding| WorkspaceIdentity::from(&binding))
}
