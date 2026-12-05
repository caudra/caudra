//! Which sessions count as one project's history, shared by the `history` module and the UI.

use std::path::Path;

use caudra_storage::history_search::ProjectScope;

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
}
