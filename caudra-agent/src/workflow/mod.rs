//! Workflow support around the `caudra-workflow` engine: discovering scripts,
//! persisting runs for one session, and the runtime that executes them.

pub mod catalog;
mod handle;
mod manager;
mod run;
mod settled;
mod skill;
mod state;
pub mod store;

pub use handle::{KeepRecord, Progress, WorkflowHandle, WorkflowTransition, WorkspaceRebind};
pub use manager::{RuntimeDeps, WorkflowRuntime};
pub use settled::SettledRuns;
pub use skill::workflow_dev_skill;

/// Holds `workflow` still, through `held` when that already holds it, and binds it to
/// `workspace` for the move to commit.
pub async fn prepare_workspace_transition(
    workflow: Option<&WorkflowHandle>,
    active_agents: usize,
    workspace: WorkspaceRebind,
    held: Option<WorkflowTransition>,
) -> Result<Option<WorkflowTransition>, String> {
    if active_agents != 0 {
        return Err("background agents must be quiescent before changing workspace context".into());
    }
    caudra_workspace::WorkspacePath::new(&workspace.cwd).map_err(|error| error.to_string())?;
    let Some(workflow) = workflow else {
        return Ok(None);
    };
    let transition = match held.filter(|held| held.holds(workflow)) {
        Some(held) => held,
        None => workflow
            .suspend()
            .await
            .map_err(|error| error.to_string())?,
    };
    transition
        .rebind(workspace)
        .await
        .map_err(|error| error.to_string())?;
    Ok(Some(transition))
}
