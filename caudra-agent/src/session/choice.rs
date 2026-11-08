use std::path::Path;
use std::sync::Arc;

use caudra_config::ModelPolicy;
use caudra_providers::model::Model;
use caudra_providers::provider;
use caudra_providers::{ThinkingConfig, Timeouts};
use caudra_storage::StateDir;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::plans::new_plan_path;
use caudra_storage::sessions::StoredMode;
use caudra_storage::thinking::StoredThinking;
use caudra_workspace::WorkspaceSession;

use crate::AgentMode;
use crate::agent::SettingsChange;
use crate::tools::native::plan::PlanTarget;

pub const MODEL_NOT_ALLOWED: &str = "Model is not allowed by policy";
pub const INVALID_MODEL: &str = "Invalid model";
pub const THINKING_UNSUPPORTED: &str = "Thinking requires a model that supports it";
pub const FAST_UNSUPPORTED: &str = "Fast mode needs a model that sells a fast tier (API only)";
pub const PLAN_UNAVAILABLE: &str = "The session's plan could not be created";

/// The models a session may move to, as its policy allows them.
#[derive(Clone, Default)]
pub struct ModelChoice {
    policy: Arc<ModelPolicy>,
    timeouts: Timeouts,
}

impl ModelChoice {
    pub fn new(policy: Arc<ModelPolicy>, timeouts: Timeouts) -> Self {
        Self { policy, timeouts }
    }

    pub fn resolve(&self, spec: &str) -> Result<Model, String> {
        if !self.policy.allows(spec) {
            return Err(format!("{MODEL_NOT_ALLOWED}: {spec}"));
        }
        Model::from_spec(spec).map_err(|error| format!("{INVALID_MODEL}: {error}"))
    }

    /// The switch a running conversation takes: the model with its provider
    /// built, and the thinking setting as typed.
    pub async fn change(
        &self,
        model: Option<String>,
        thinking: Option<String>,
    ) -> Result<SettingsChange, String> {
        let route = match model {
            Some(spec) => {
                let mut model = self.resolve(&spec)?;
                let provider = provider::from_model_async(&mut model, self.timeouts)
                    .await
                    .map_err(|error| error.user_message())?;
                Some((Arc::from(provider), model))
            }
            None => None,
        };
        let thinking = thinking
            .map(|thinking| {
                StoredThinking::parse_setting(&thinking)
                    .map(ThinkingConfig::from)
                    .map_err(|error| error.to_string())
            })
            .transpose()?;
        Ok(SettingsChange { route, thinking })
    }
}

/// The reasoning a session's prompts run with.
#[derive(Clone, Debug, PartialEq)]
pub struct Reasoning {
    pub thinking: ThinkingConfig,
    pub fast: bool,
}

impl Reasoning {
    pub fn fitted(thinking: ThinkingConfig, fast: bool, model: &Model) -> Self {
        let mut reasoning = Self { thinking, fast };
        reasoning.fit(model);
        reasoning
    }

    /// As the TUI reconciles a model switch: what `model` cannot honour turns
    /// off, and a level it can stays as asked, snapped on each turn.
    pub fn fit(&mut self, model: &Model) {
        if !model.supports_thinking() {
            self.thinking = ThinkingConfig::Off;
        }
        if !model.supports_fast() {
            self.fast = false;
        }
    }

    pub fn select_thinking(&mut self, model: &Model, input: &str) -> Result<(), &'static str> {
        self.thinking = parse_thinking(model, &self.thinking, input)?;
        Ok(())
    }

    pub fn select_fast(&mut self, model: &Model, fast: bool) -> Result<(), &'static str> {
        check_fast(model, fast)?;
        self.fast = fast;
        Ok(())
    }
}

/// The thinking `input` asks `model` for; empty toggles `current`.
pub fn parse_thinking(
    model: &Model,
    current: &ThinkingConfig,
    input: &str,
) -> Result<ThinkingConfig, &'static str> {
    if !model.supports_thinking() {
        return Err(THINKING_UNSUPPORTED);
    }
    ThinkingConfig::parse(input.trim(), current)
}

pub fn check_fast(model: &Model, fast: bool) -> Result<(), &'static str> {
    if fast && !model.supports_fast() {
        return Err(FAST_UNSUPPORTED);
    }
    Ok(())
}

/// Where plan mode keeps a session's plan: the one it has, else a new one
/// among a remote workspace's documents or in the state directory.
pub struct PlanPlace<'a> {
    pub cwd: &'a Path,
    pub state_dir: &'a StateDir,
    pub remote: Option<(&'a WorkspaceSession, &'a LocalDocumentStore)>,
    pub session_id: &'a str,
}

impl PlanPlace<'_> {
    /// The agent mode `mode` runs in. Plan revises `plan` when the session has
    /// one, so each return to plan mode keeps working on the same plan.
    pub fn mode(&self, mode: StoredMode, plan: Option<&PlanTarget>) -> Result<AgentMode, String> {
        match (mode, plan, self.remote) {
            (StoredMode::Build, _, _) => Ok(AgentMode::Build),
            (StoredMode::Plan, Some(plan), _) => Ok(AgentMode::planning(plan.clone())),
            (StoredMode::Plan, None, Some((workspace, documents))) => documents
                .create_plan(workspace.binding().project().key(), self.session_id)
                .map(AgentMode::RemotePlan)
                .map_err(|error| format!("{PLAN_UNAVAILABLE}: {error}")),
            (StoredMode::Plan, None, None) => new_plan_path(self.state_dir, self.cwd)
                .map(AgentMode::Plan)
                .map_err(|error| format!("{PLAN_UNAVAILABLE}: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const CWD: &str = "/project";
    const SESSION: &str = "session";
    const PLAN_FILE: &str = "/plans/kept.md";
    const DISALLOWED: &str = "openai/not-in-policy";
    const PLAIN_MODEL: &str = "openai/gpt-4o";
    #[cfg(unix)]
    const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

    fn place(state_dir: &StateDir) -> PlanPlace<'_> {
        PlanPlace {
            cwd: Path::new(CWD),
            state_dir,
            remote: None,
            session_id: SESSION,
        }
    }

    #[test_case(StoredMode::Build, false; "build_needs_no_plan")]
    #[test_case(StoredMode::Plan, true; "plan_revises_the_plan_it_has")]
    fn a_session_keeps_its_plan(mode: StoredMode, planning: bool) {
        let dir = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(dir.path().to_path_buf());
        let plan = PlanTarget::Local(PathBuf::from(PLAN_FILE));

        let selected = place(&state_dir).mode(mode, Some(&plan)).unwrap();

        assert_eq!(selected.is_planning(), planning);
        if planning {
            assert_eq!(selected, AgentMode::planning(plan));
        }
    }

    #[cfg(unix)]
    #[test]
    fn plan_without_a_plan_creates_one_in_the_state_directory() {
        let dir = TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), Permissions::from_mode(PRIVATE_DIRECTORY_MODE))
            .unwrap();
        let state_dir = StateDir::from_path(dir.path().to_path_buf());

        let AgentMode::Plan(path) = place(&state_dir).mode(StoredMode::Plan, None).unwrap() else {
            panic!("a local session plans in a file");
        };

        assert!(path.starts_with(state_dir.persistent_path()));
    }

    #[test]
    fn a_model_the_policy_refuses_is_not_resolved() {
        let policy = ModelPolicy::new(&[PLAIN_MODEL.into()], &[]).unwrap();
        let choice = ModelChoice::new(Arc::new(policy), Timeouts::default());

        let error = choice.resolve(DISALLOWED).unwrap_err();

        assert!(error.starts_with(MODEL_NOT_ALLOWED), "{error}");
    }

    #[test]
    fn fast_needs_a_model_that_sells_it() {
        let model = Model::from_spec(PLAIN_MODEL).unwrap();
        let mut reasoning = Reasoning::fitted(ThinkingConfig::Off, true, &model);
        assert!(!reasoning.fast, "fitting turns off what the model lacks");

        assert_eq!(reasoning.select_fast(&model, true), Err(FAST_UNSUPPORTED));
    }
}
