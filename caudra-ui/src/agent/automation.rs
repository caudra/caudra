//! What a TUI session's automation runtime starts from. The session's
//! [`SessionRuntimes`](caudra_agent::session::SessionRuntimes) runs it beside the workflow runtime.

use std::env;
use std::path::PathBuf;
use std::sync::Arc;

use caudra_agent::automation::catalog::Frontend;
use caudra_agent::automation::clock::SystemClock;
use caudra_agent::automation::frontend::launch_armings;
use caudra_agent::automation::manager::RuntimeDeps;
use caudra_agent::prompt::profile::SystemPromptProfile;
use caudra_automation::event::SessionView;
use caudra_automation::request::ProfileArming;
use caudra_config::{AutomationsConfig, Feature, FeatureFlags};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::StoredAutomationControls;
use caudra_workcell::automation_http_client;
use caudra_workspace::WorkspaceSession;
use tracing::warn;

/// What a session's runtime starts from, read from the session as it opens.
pub(crate) struct AutomationSpawn<'a> {
    pub(crate) state_dir: StateDir,
    pub(crate) session_id: CaudraId,
    pub(crate) workspace_session: Option<&'a WorkspaceSession>,
    /// The session runs in a sandbox, so the project's scripts are not this machine's.
    pub(crate) sandbox: bool,
    /// Where a local session works when the process directory cannot be read.
    pub(crate) project_cwd: PathBuf,
    pub(crate) features: FeatureFlags,
    pub(crate) config: AutomationsConfig,
    pub(crate) controls: Option<StoredAutomationControls>,
    pub(crate) profile: Option<&'a SystemPromptProfile>,
    /// `--automation` entries, which only the session focused at launch takes.
    pub(crate) cli: Vec<ProfileArming>,
    pub(crate) facts: SessionView,
}

impl AutomationSpawn<'_> {
    /// `None` when automations are off or a remote session's directory cannot be read.
    pub(crate) fn deps(self) -> Option<RuntimeDeps> {
        if !self.features.enabled(Feature::Automations) {
            return None;
        }
        let session_id = self.session_id;
        let cwd = match self.workspace_session {
            Some(workspace) => match smol::block_on(caudra_agent::workspace_logical_cwd(workspace))
            {
                Ok(cwd) => cwd.into(),
                Err(error) => {
                    warn!(%error, %session_id, "remote automation cwd unavailable");
                    return None;
                }
            },
            None => env::current_dir().unwrap_or(self.project_cwd),
        };
        Some(RuntimeDeps {
            state_dir: self.state_dir,
            session_id,
            cwd,
            user_config_dir: None,
            bundled: None,
            remote: self.workspace_session.is_some() || self.sandbox,
            features: self.features,
            frontend: Frontend::Tui,
            config: self.config,
            controls: self.controls,
            launch: launch_armings(self.profile, self.cli),
            facts: self.facts,
            clock: Arc::new(SystemClock::new()),
            http: automation_http_client(),
            workflows: None,
        })
    }
}
