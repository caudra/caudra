//! What a TUI session's workflow runtime starts from. The session's
//! [`SessionRuntimes`](caudra_agent::session::SessionRuntimes) runs it: agent
//! loops come and go with every respawn, and the runtime outlives them all.

use caudra_agent::AnswerBroker;
use caudra_agent::session::{EnvelopeSender, WorkflowStart};
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use caudra_agent::agent::change_recording::ChangeRecorder;
use caudra_agent::agent::task_runner::{
    HostExtras, ModeResolver, ModelResolver, SubagentTaskRunner, WorkflowHostContext,
};
use caudra_agent::background::BackgroundTasks;
use caudra_agent::context::ContextPublisher;
use caudra_agent::mcp::McpSession;
use caudra_agent::mcp::elicitor::QuestionForms;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::secrets::SecretVaults;
use caudra_agent::tools::{FileReadTracker, PathLocks, ToolAudience, ToolFilter, ToolRegistry};
use caudra_agent::workflow::RuntimeDeps;
use caudra_agent::{
    AgentConfig, AgentMode, AgentParams, CancelMap, McpHandle, SubagentHistoryStore,
    ToolOutputLines, agent,
};
use caudra_config::{Feature, ModelPolicy};
use caudra_lua::EventHandle;
use caudra_providers::{CacheKey, Timeouts};
use caudra_storage::StateDir;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_workspace::WorkspaceSession;
use tracing::{info, warn};

use super::ModelSlot;

/// The mode the agent loop last committed to a turn. Workflow agents read it
/// when they start, so a run that outlives the turn which launched it is
/// capped by what the user allows now.
pub(crate) type SharedMode = Arc<ArcSwap<AgentMode>>;

/// What the workflow host captures once, drawn from the same inputs the
/// session's first agent loop starts with.
pub(crate) struct WorkflowSpawn<'a> {
    pub(crate) background: Option<BackgroundTasks>,
    pub(crate) state_dir: StateDir,
    pub(crate) session_id: CaudraId,
    pub(crate) effective_model_slot: &'a Arc<ArcSwap<ModelSlot>>,
    pub(crate) execution_mode: &'a SharedMode,
    pub(crate) config: &'a AgentConfig,
    pub(crate) tool_output_lines: ToolOutputLines,
    pub(crate) permissions: &'a Arc<PermissionManager>,
    pub(crate) mcp_handle: Option<&'a McpHandle>,
    pub(crate) timeouts: Timeouts,
    pub(crate) lua_handle: &'a EventHandle,
    pub(crate) model_policy: &'a Arc<ModelPolicy>,
    pub(crate) subagent_history: &'a SubagentHistoryStore,
    pub(crate) prompt_profiles: &'a Arc<PromptProfileCatalog>,
    pub(crate) task_prompt_profile_name: Arc<str>,
    pub(crate) context_publisher: ContextPublisher,
    pub(crate) answer: AnswerChannel,
    pub(crate) events: EnvelopeSender,
    /// The agent loop's own, or a workflow agent and the user's run could
    /// both edit one file at once and the later write would drop the other.
    pub(crate) path_locks: Arc<PathLocks>,
    /// The session's recorder when the runtime starts, so a workflow agent's
    /// write reverts with the user's own run. A workspace change restarts the
    /// runtime, which picks up the rebound one.
    pub(crate) changes: Option<ChangeRecorder>,
    pub(crate) workspace_session: Option<WorkspaceSession>,
    pub(crate) remote_project_context:
        Option<Arc<caudra_agent::remote_project_context::RemoteProjectContext>>,
    /// The directory Caudra itself runs in. Set only in a sandbox session,
    /// where `{cwd}` names a path inside the VM and this one does not.
    pub(crate) host_cwd: Option<PathBuf>,
    pub(crate) local_documents: Option<Arc<LocalDocumentStore>>,
}

/// The channel a `question` is answered on. Workflow agents ask through the
/// same one as the main loop, so it belongs to the session, and a respawned
/// loop inherits it rather than leaving the runtime's questions unanswerable.
pub(crate) type AnswerChannel = Arc<AnswerBroker>;

pub(crate) fn answer_channel() -> AnswerChannel {
    Arc::default()
}

impl WorkflowSpawn<'_> {
    /// `None` when workflows are off or the session's directory cannot be
    /// read: the session then runs without workflows rather than not at all.
    pub(crate) fn start(self) -> Option<WorkflowStart> {
        if !self.config.features.enabled(Feature::Workflows) {
            return None;
        }
        let cwd = match &self.workspace_session {
            Some(workspace) => match smol::block_on(caudra_agent::workspace_logical_cwd(workspace))
            {
                Ok(cwd) => cwd.into(),
                Err(error) => {
                    warn!(%error, "remote workflow cwd unavailable");
                    return None;
                }
            },
            None => env::current_dir().unwrap_or_else(|_| self.permissions.project_cwd()),
        };
        let slot = self.effective_model_slot.load();
        let tool_filter = ToolFilter::from_config(self.config, &slot.model, &[]);
        let tool_ceiling = ToolFilter::ceiling_from_config(self.config, &[]);
        let profile = match self
            .prompt_profiles
            .resolve(Some(&self.task_prompt_profile_name))
        {
            Ok(profile) => profile,
            Err(error) => {
                warn!(%error, "workflow prompt profile unavailable");
                return None;
            }
        };
        let profile_tool_policy = Arc::new(
            profile
                .as_ref()
                .map(|profile| profile.tools().clone())
                .unwrap_or_default(),
        );
        let session_ref = SessionRef::from(self.session_id);
        let base = AgentParams {
            provider: Arc::clone(&slot.provider),
            model: slot.model.clone(),
            chat_provider: Arc::clone(&slot.provider),
            chat_model: slot.model.clone(),
            config: self.config.clone(),
            tool_output_lines: self.tool_output_lines,
            tool_output_store: Some(Arc::new(ToolOutputStore::new(self.state_dir.clone()))),
            permissions: Arc::clone(self.permissions),
            session_id: Some(session_ref.clone()),
            secrets: Some(SecretVaults::for_session(&self.state_dir, self.session_id)),
            cache_key: Some(CacheKey::session(&session_ref)),
            workspace_session: self.workspace_session,
            remote_project_context: self.remote_project_context.clone(),
            host_cwd: self.host_cwd.clone(),
            local_documents: self.local_documents,
            task_environment: caudra_agent::template::env_vars()
                .set("{cwd}", cwd.to_string_lossy().into_owned()),
            root_tool_use_id: None,
            mailbox: None,
            context_publisher: Some(self.context_publisher),
            timeouts: self.timeouts,
            file_tracker: FileReadTracker::fresh(),
            path_locks: self.path_locks,
            changes: self.changes,
            prompt_slots: Arc::new(self.lua_handle.collect_prompt_slots(self.config)),
            prompt_profiles: Arc::clone(self.prompt_profiles),
            default_task_prompt_profile_name: Arc::clone(&self.task_prompt_profile_name),
            active_prompt_profile_name: Some(self.task_prompt_profile_name),
            subagent_cancels: Arc::new(CancelMap::new()),
            subagent_history: self.subagent_history.clone(),
            registry: Arc::clone(ToolRegistry::global_arc()),
            audience: ToolAudience::MAIN,
            tool_ceiling,
            profile_tool_policy,
            tool_filter,
            model_policy: Arc::clone(self.model_policy),
            workflow: None,
            background: None,
            jobs: self.background.as_ref().map(BackgroundTasks::main_scope),
            task_id: None,
        };
        drop(slot);
        let mode_resolver: ModeResolver = Arc::new({
            let mode = Arc::clone(self.execution_mode);
            move || AgentMode::clone(&mode.load())
        });
        let model_resolver: ModelResolver = Arc::new({
            let model_slot = Arc::clone(self.effective_model_slot);
            move || {
                let slot = model_slot.load();
                (Arc::clone(&slot.provider), Arc::new(slot.model.clone()))
            }
        });
        // The runtime's own registrations, separate from the per-generation
        // map the agent loop's cancel sweep clears.
        let subagent_cancels = Arc::new(CancelMap::new());
        let mcp = self.mcp_handle.map(|handle| {
            McpSession::new(handle.clone())
                .with_disabled_tools(&self.config.disabled_tools)
                .with_elicitors(Some(Arc::new(QuestionForms)))
        });
        let started = Instant::now();
        let loaded_instructions = self.remote_project_context.as_ref().map_or_else(
            || agent::load_instructions(&cwd.to_string_lossy()).loaded,
            |context| agent::load_remote_instructions(context, self.host_cwd.as_deref()).loaded,
        );
        let instructions_ms = started.elapsed().as_millis() as u64;
        let runtime_start = Instant::now();
        let host = WorkflowHostContext::from_agent_params(
            &base,
            HostExtras {
                mcp,
                loaded_instructions,
                answers: Some(Arc::clone(&self.answer)),
            },
            model_resolver,
            Arc::clone(&mode_resolver),
            Arc::clone(&subagent_cancels),
        );
        info!(
            session_id = %self.session_id,
            instructions_ms,
            host_ms = runtime_start.elapsed().as_millis() as u64,
            "workflow runtime prepared"
        );
        Some(WorkflowStart {
            deps: RuntimeDeps {
                state_dir: self.state_dir,
                session_id: self.session_id,
                cwd,
                user_config_dir: None,
                remote_project_context: self.remote_project_context,
                runner: Arc::new(SubagentTaskRunner::new(Arc::new(host))),
                events: self.events,
                mode: mode_resolver,
                subagent_cancels,
                features: self.config.features,
            },
            decisions: self.permissions.decisions(),
        })
    }
}
