//! Builds every turn of a main conversation, whichever front end runs it.

use std::borrow::Cow;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use caudra_config::{AgentConfig, CompactionBuffer, FeatureFlags, ProfileToolPolicy};
use caudra_providers::provider::Provider;
use caudra_providers::{AgentError, Message, Model, ModelPurpose, RequestOptions, ThinkingConfig};
use caudra_storage::id::SessionRef;
use caudra_storage::media::MediaStore;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_workspace::WorkspaceSession;
use serde_json::Value;
use tracing::{info, warn};

use super::settings::LiveSettings;
use crate::agent::cache_warming::CacheWarmer;
use crate::agent::{
    self, ActiveContext, ContextRefresh, InstructionBaseline, Instructions, LiveSwitch, PrefixKey,
    RefreshedContext, Surface, SurfaceBaseline,
};
use crate::autopilot::AutopilotHandle;
use crate::background::BackgroundTasks;
use crate::cancel::{CancelMap, CancelToken};
use crate::code::CodeSession;
use crate::context::{
    BuiltinToolsInput, ContextCapture, ContextInventory, ContextMemoryInventory, ContextPublisher,
    ContextReadiness, ContextSnapshot, MainPrefix,
};
use crate::headless::{prepare_background_transition, stop_session_work};
use crate::mcp::config::McpServerStatus;
use crate::mcp::elicitor::ElicitorFactory;
use crate::mcp::prompt_preamble;
use crate::memory::baseline::MemoryBaseline;
use crate::nudge::Nudge;
use crate::permissions::PermissionManager;
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::{BUILTIN_PROFILE_NAME, SystemPromptProfile, TaskProfileBindings};
use crate::remote_project_context::{RemoteProjectContext, load_remote_project_context};
use crate::session::control::SessionSettings;
use crate::template::{self, Vars};
use crate::tools::execution::{configure_declared, execution_slots};
use crate::tools::native::plan::PlanTarget;
use crate::tools::{
    DescriptionContext, FileReadTracker, LocalTools, ToolAudience, ToolDefinitions, ToolFilter,
    ToolRegistry,
};
use crate::workflow::{WorkflowHandle, WorkspaceRebind, prepare_workspace_transition};
use crate::{
    Agent, AgentInput, AgentMode, AgentParams, AgentRunParams, AnswerBroker, DoneReason,
    EventSender, GoalHandle, History, InterruptSource, McpCommand, McpHandle, McpSession,
};

const BUILTIN_TASK_PROMPT: &str = "Caudra's built-in task prompt";
const CWD_VAR: &str = "{cwd}";
const DATE_VAR: &str = "{date}";
const REMOTE_CONTEXT_UNAVAILABLE: &str = "Remote project context unavailable";
const REMOTE_POLICY_UNAVAILABLE: &str = "Remote permission policy unavailable";

/// The request the next turn would send, taken from the assembler as it
/// stands between runs. Counting it is the slow part, so the caller decides
/// where that happens.
pub struct PreparedContext<'a> {
    publisher: ContextPublisher,
    mode: AgentMode,
    model: Model,
    compaction_buffer: Option<CompactionBuffer>,
    system: Cow<'a, str>,
    tools: Cow<'a, Value>,
    messages: Cow<'a, [Message]>,
    cwd: PathBuf,
    inventory: ContextInventory,
}

impl PreparedContext<'_> {
    pub fn into_owned(self) -> PreparedContext<'static> {
        PreparedContext {
            publisher: self.publisher,
            mode: self.mode,
            model: self.model,
            compaction_buffer: self.compaction_buffer,
            system: Cow::Owned(self.system.into_owned()),
            tools: Cow::Owned(self.tools.into_owned()),
            messages: Cow::Owned(self.messages.into_owned()),
            cwd: self.cwd,
            inventory: self.inventory,
        }
    }

    pub fn publish(self) {
        let (publisher, snapshot) = self.counted();
        publisher.publish(snapshot);
    }

    /// [`Self::publish`], unless something newer described the session while
    /// this was being counted.
    pub fn publish_if_absent(self) {
        let (publisher, snapshot) = self.counted();
        publisher.publish_if_absent(snapshot);
    }

    /// Reads the project's memory and counts the request.
    fn counted(self) -> (ContextPublisher, ContextSnapshot) {
        let mut inventory = self.inventory;
        inventory.memory = ContextMemoryInventory::at(&self.cwd);
        let snapshot = ContextSnapshot::capture(ContextCapture {
            readiness: ContextReadiness::PreparedNextRequest,
            mode: &self.mode,
            audience: ToolAudience::MAIN,
            model: &self.model,
            auto_compact: agent::auto_compact_enabled(),
            compaction_buffer: self.compaction_buffer,
            system: &self.system,
            tools: &self.tools,
            projected_messages: &self.messages,
            // Published between runs, when nothing the provider billed
            // describes this transcript: startup has yet to send a request,
            // and a manual compaction just replaced the one it had.
            measured: None,
            inventory,
        });
        (self.publisher, snapshot)
    }
}

/// A route a conversation runs on.
pub struct ModelSlot {
    pub model: Model,
    pub provider: Arc<dyn Provider>,
    /// The model the user chose, while their subscriptions ran out and the
    /// conversation moved to `model` on another provider. A pick replaces the
    /// slot, which drops it.
    pub home: Option<Model>,
}

/// The routes one turn binds: the one the user selected and the one its
/// requests go to, which differ while planning routes elsewhere.
#[derive(Clone)]
pub struct TurnRoute {
    pub selected: Arc<ModelSlot>,
    pub effective: Arc<ModelSlot>,
}

/// The session a [`PromptSlotSource`] fills slots for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotContext {
    /// The selected model as `provider/model`, the form `-m` takes.
    pub model: String,
    pub mode: AgentMode,
}

impl SlotContext {
    pub fn new(model: &Model, mode: &AgentMode) -> Self {
        Self {
            model: model.spec(),
            mode: mode.clone(),
        }
    }
}

/// Where a session's per-turn prompt slots come from.
pub trait PromptSlotSource: Send + Sync {
    fn collect<'a>(
        &'a self,
        config: &'a AgentConfig,
        context: &'a SlotContext,
    ) -> Pin<Box<dyn Future<Output = ResolvedSlots> + Send + 'a>>;
}

impl PromptSlotSource for ResolvedSlots {
    fn collect<'a>(
        &'a self,
        _: &'a AgentConfig,
        _: &'a SlotContext,
    ) -> Pin<Box<dyn Future<Output = ResolvedSlots> + Send + 'a>> {
        Box::pin(std::future::ready(self.clone()))
    }
}

/// How `{cwd}` moves between turns.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionCwd {
    /// Follows the remote workspace's cursor.
    Follow,
    /// Stays where the session opened until its host rebinds it.
    Pinned,
}

/// The prefix a refresh bound, for a front end that reuses it.
pub struct BoundPrefix {
    pub provider: Arc<dyn Provider>,
    pub model: Model,
    pub system: String,
    pub tools: Value,
    pub opts: RequestOptions,
    pub profile: Option<Arc<SystemPromptProfile>>,
}

pub type PrefixHook = Arc<dyn Fn(BoundPrefix) + Send + Sync>;

/// The session-lifetime parts of a [`TurnAssembler`].
pub struct TurnSession {
    /// What every main agent of the session shares; a turn swaps in its
    /// route, slots and filter.
    pub base: AgentParams,
    pub cwd: SessionCwd,
    pub profile: Option<Arc<SystemPromptProfile>>,
    pub mcp: Option<McpSession>,
    /// Asked for an MCP server's questions once settings bring MCP in.
    pub elicitors: Option<Arc<dyn ElicitorFactory>>,
    pub slots: Arc<dyn PromptSlotSource>,
    pub settings: LiveSettings,
    pub model_slot: Arc<ArcSwap<ModelSlot>>,
    pub effective_model_slot: Arc<ArcSwap<ModelSlot>>,
    pub mode: Arc<ArcSwap<AgentMode>>,
    pub excluded_tools: Vec<&'static str>,
    pub system_override: Option<String>,
    pub append_system: Option<String>,
    pub local_tools: LocalTools,
    pub main_prefix: Option<MainPrefix>,
    pub workflows_available: bool,
    pub prefix_hook: Option<PrefixHook>,
}

/// What a front end hands one run besides its prefix.
pub struct TurnWiring {
    pub event_tx: EventSender,
    pub answers: Option<Arc<AnswerBroker>>,
    pub interrupts: Option<Arc<dyn InterruptSource>>,
    pub cancel: CancelToken,
    pub goal: GoalHandle,
    pub code: CodeSession,
    pub cache_warmer: CacheWarmer,
    pub autopilot: Option<AutopilotHandle>,
    pub retry_now: Option<Nudge>,
    pub live: Option<LiveSwitch>,
    pub peer_checkpoint: bool,
}

/// How a run takes its inputs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    Queued,
    /// A batch whose first input interrupted the conversation.
    Initial,
    /// Wakes the conversation for its peers' messages, with nothing of its own.
    PeerWake,
}

/// A turn's prefix, ready for [`TurnAssembler::build_agent`].
pub struct PreparedTurn {
    pub route: TurnRoute,
    pub system: String,
    pub options: RequestOptions,
    /// The session moved to another directory, whose instructions and memory
    /// it adopted.
    pub relocated: bool,
    instructions: Option<String>,
    memory: Option<String>,
    configuration: Option<String>,
    tool_filter: ToolFilter,
    slots: ResolvedSlots,
}

/// The tools a main agent may be described, under one configuration.
pub struct ToolSurface<'a> {
    pub registry: &'a ToolRegistry,
    pub config: &'a AgentConfig,
    pub excluded: &'a [&'static str],
    pub profile: &'a ProfileToolPolicy,
    pub workflows_available: bool,
    pub background_available: bool,
    /// Whose approved `read_only` vouches admit a plugin tool in read-only mode.
    pub permissions: Option<&'a PermissionManager>,
}

impl ToolSurface<'_> {
    pub fn definitions(
        &self,
        model: &Model,
        vars: &Vars,
        mode: &AgentMode,
        session_plan: bool,
        bindings: &TaskProfileBindings,
    ) -> ToolDefinitions {
        let filter = ToolFilter::from_config(self.config, model, self.excluded).for_mode(mode);
        let vars = vars.clone().set(
            "{task_system_prompt_profiles}",
            bindings.task_tool_summary(BUILTIN_TASK_PROMPT),
        );
        let mut definitions = self.registry.definitions_split_with_policy(
            &vars,
            &DescriptionContext {
                filter: &filter,
                audience: ToolAudience::MAIN,
                workflows_available: self.workflows_available,
                permissions: self.permissions,
            },
            model.supports_tool_examples(),
            self.profile,
            session_plan,
        );
        configure_declared(
            &mut definitions.declared,
            self.config,
            self.background_available,
            self.background_available,
        );
        definitions
    }
}

/// Reloads a remote session's project context, moving the session's work
/// over when its manifest changed. Any failure leaves remote permissions
/// invalid.
pub struct RemoteRefresh<'a> {
    pub workspace: &'a WorkspaceSession,
    pub previous: Option<&'a RemoteProjectContext>,
    /// `None` follows the workspace cursor.
    pub cwd: Option<&'a str>,
    pub permissions: &'a PermissionManager,
    pub background: Option<&'a BackgroundTasks>,
    pub workflow: Option<&'a WorkflowHandle>,
    pub subagents: &'a CancelMap<String>,
    pub features: FeatureFlags,
}

impl RemoteRefresh<'_> {
    pub async fn load(self) -> Result<(Arc<RemoteProjectContext>, String), AgentError> {
        let permissions = self.permissions;
        self.reload()
            .await
            .inspect_err(|_| permissions.invalidate_remote_permission_asset())
    }

    async fn reload(self) -> Result<(Arc<RemoteProjectContext>, String), AgentError> {
        let context = load_remote_project_context(self.workspace, self.features)
            .await
            .map_err(|error| config_error(format!("{REMOTE_CONTEXT_UNAVAILABLE}: {error}")))?;
        let cwd = match self.cwd {
            Some(cwd) => cwd.to_owned(),
            None => crate::workspace_logical_cwd(self.workspace)
                .await
                .map_err(config_error)?,
        };
        let changed = self
            .previous
            .is_none_or(|old| old.manifest_revision() != context.manifest_revision());
        if !changed {
            self.replace_permissions(&context)?;
            return Ok((context, cwd));
        }
        let _background = prepare_background_transition(self.background, None)
            .await
            .map_err(config_error)?;
        let transition = prepare_workspace_transition(
            self.workflow,
            self.subagents.active_count(),
            WorkspaceRebind {
                workspace: self.workspace.clone(),
                context: Arc::clone(&context),
                cwd: cwd.clone(),
            },
            None,
        )
        .await
        .map_err(config_error)?;
        self.replace_permissions(&context)?;
        if let Some(transition) = transition {
            transition
                .commit()
                .await
                .map_err(|error| config_error(error.to_string()))?;
        }
        Ok((context, cwd))
    }

    fn replace_permissions(&self, context: &RemoteProjectContext) -> Result<(), AgentError> {
        self.permissions
            .replace_remote_permission_asset(context.permissions())
            .map_err(|error| config_error(format!("{REMOTE_POLICY_UNAVAILABLE}: {error}")))
    }
}

/// Owns what a session's turns carry from one to the next, and builds each
/// turn's agent from it.
pub struct TurnAssembler {
    base: AgentParams,
    cwd: SessionCwd,
    instructions: InstructionBaseline,
    memory: MemoryBaseline,
    /// The tools and system prompt every request of the conversation shares,
    /// kept while the configuration changes under them.
    surface: SurfaceBaseline,
    tools: Value,
    /// Tools a `code` module dispatches, absent from `tools` yet available.
    hosted: Vec<String>,
    profile: Option<Arc<SystemPromptProfile>>,
    /// The profile the fixed system prompt was built from, which only a
    /// rebuild moves on.
    bound_profile: Option<Arc<SystemPromptProfile>>,
    context_system: String,
    context_options: RequestOptions,
    mcp: Option<McpSession>,
    elicitors: Option<Arc<dyn ElicitorFactory>>,
    slots: Arc<dyn PromptSlotSource>,
    settings: LiveSettings,
    model_slot: Arc<ArcSwap<ModelSlot>>,
    effective_model_slot: Arc<ArcSwap<ModelSlot>>,
    mode: Arc<ArcSwap<AgentMode>>,
    /// The session plan binding the latest run carried, which keeps `plan`
    /// in the tools prepared between runs.
    plan: Option<PlanTarget>,
    excluded_tools: Vec<&'static str>,
    system_override: Option<String>,
    append_system: Option<String>,
    local_tools: LocalTools,
    main_prefix: Option<MainPrefix>,
    workflows_available: bool,
    prefix_hook: Option<PrefixHook>,
    /// The chat model of the run in flight, which a refresh binds tasks to.
    chat_model: Model,
}

impl TurnAssembler {
    pub fn new(session: TurnSession) -> Self {
        let chat_model = session.model_slot.load().model.clone();
        session.settings.adopt_profile(session.profile.as_ref());
        Self {
            bound_profile: session.profile.clone(),
            base: session.base,
            cwd: session.cwd,
            instructions: InstructionBaseline::default(),
            memory: MemoryBaseline::default(),
            surface: SurfaceBaseline::default(),
            tools: Value::Null,
            hosted: Vec::new(),
            profile: session.profile,
            context_system: String::new(),
            context_options: RequestOptions::default(),
            mcp: session.mcp,
            elicitors: session.elicitors,
            slots: session.slots,
            settings: session.settings,
            model_slot: session.model_slot,
            effective_model_slot: session.effective_model_slot,
            mode: session.mode,
            plan: None,
            excluded_tools: session.excluded_tools,
            system_override: session.system_override,
            append_system: session.append_system,
            local_tools: session.local_tools,
            main_prefix: session.main_prefix,
            workflows_available: session.workflows_available,
            prefix_hook: session.prefix_hook,
            chat_model,
        }
    }

    pub fn base(&self) -> &AgentParams {
        &self.base
    }

    pub fn base_mut(&mut self) -> &mut AgentParams {
        &mut self.base
    }

    pub fn vars(&self) -> &Vars {
        &self.base.task_environment
    }

    pub fn cwd(&self) -> String {
        self.vars().apply(CWD_VAR).into_owned()
    }

    pub fn tools(&self) -> &Value {
        &self.tools
    }

    pub fn tool_names(&self) -> Vec<String> {
        tool_names(&self.tools)
    }

    pub fn mcp(&self) -> Option<&McpSession> {
        self.mcp.as_ref()
    }

    pub fn profile(&self) -> Option<&Arc<SystemPromptProfile>> {
        self.profile.as_ref()
    }

    pub fn profile_name(&self) -> &str {
        self.profile
            .as_deref()
            .map_or(BUILTIN_PROFILE_NAME, SystemPromptProfile::name)
    }

    pub fn profile_tool_policy(&self) -> ProfileToolPolicy {
        self.profile
            .as_ref()
            .map(|profile| profile.tools().clone())
            .unwrap_or_default()
    }

    pub fn bound_profile(&self) -> Option<&Arc<SystemPromptProfile>> {
        self.bound_profile.as_ref()
    }

    pub fn context_system(&self) -> &str {
        &self.context_system
    }

    pub fn context_options(&self) -> &RequestOptions {
        &self.context_options
    }

    pub fn loaded_instructions(&self) -> &agent::LoadedInstructions {
        self.instructions.loaded()
    }

    pub fn memory_store(&self) -> Option<&Arc<crate::memory::store::MemoryStore>> {
        self.memory.store()
    }

    pub fn mode(&self) -> Arc<AgentMode> {
        self.mode.load_full()
    }

    pub fn shared_mode(&self) -> Arc<ArcSwap<AgentMode>> {
        Arc::clone(&self.mode)
    }

    pub fn plan(&self) -> Option<&PlanTarget> {
        self.plan.as_ref()
    }

    /// The prompt slots the session's source holds now, for its selected
    /// model and mode.
    pub async fn prompt_slots(&self) -> ResolvedSlots {
        let context = SlotContext::new(&self.model_slot.load().model, &self.mode.load());
        self.slots.collect(&self.base.config, &context).await
    }

    pub fn has_session_plan(&self) -> bool {
        self.mode.load().has_session_plan(self.plan.as_ref())
    }

    pub fn model_slot(&self) -> &Arc<ArcSwap<ModelSlot>> {
        &self.model_slot
    }

    pub fn effective_model_slot(&self) -> &Arc<ArcSwap<ModelSlot>> {
        &self.effective_model_slot
    }

    pub fn workflows_available(&self) -> bool {
        self.workflows_available
    }

    /// The workflow runtime the session's turns reach from now on.
    pub fn set_workflow(&mut self, workflow: Option<WorkflowHandle>) {
        self.workflows_available = workflow.is_some();
        self.base.workflow = workflow;
    }

    pub fn excluded_tools(&self) -> &[&'static str] {
        &self.excluded_tools
    }

    pub fn tool_surface<'a>(&'a self, profile: &'a ProfileToolPolicy) -> ToolSurface<'a> {
        ToolSurface {
            registry: &self.base.registry,
            config: &self.base.config,
            excluded: &self.excluded_tools,
            profile,
            workflows_available: self.workflows_available,
            background_available: self.base.background.is_some(),
            permissions: Some(&self.base.permissions),
        }
    }

    /// The tools a run may call: the declared ones and those its `code`
    /// modules dispatch.
    pub fn effective_tool_filter(&self) -> ToolFilter {
        session_tool_filter(&self.tools, &self.hosted, &self.mode.load())
    }

    /// Makes `slot` the selected route, and the effective one as well when
    /// the user picked it, so automatic turns follow the pick.
    pub fn select(&self, slot: ModelSlot, picked: bool) {
        let slot = Arc::new(slot);
        if picked {
            self.effective_model_slot.store(Arc::clone(&slot));
        }
        self.model_slot.store(slot);
    }

    /// Moves a remote session to `workspace` at `cwd`, which its host already
    /// transitioned to.
    pub fn rebind_remote(
        &mut self,
        workspace: WorkspaceSession,
        context: Arc<RemoteProjectContext>,
        cwd: String,
    ) {
        self.base.workspace_session = Some(workspace);
        self.base.remote_project_context = Some(context);
        self.set_cwd(cwd);
    }

    /// Moves a local session to `cwd`, which its host already transitioned
    /// to, on the MCP servers `mcp` replaces its own with when set.
    pub fn rebind_local(&mut self, cwd: &Path, mcp: Option<Option<McpHandle>>) {
        self.base.task_environment = template::env_vars_at(cwd);
        if let Some(mcp) = mcp {
            self.mcp = mcp.map(|handle| {
                McpSession::new(handle)
                    .with_elicitors(self.elicitors.clone())
                    .with_config_tools(&self.base.config)
                    .with_actor_policy(Arc::clone(&self.base.profile_tool_policy))
            });
        }
    }

    /// Builds the session's turns from `profile` from now on.
    pub fn set_profile(&mut self, profile: Option<Arc<SystemPromptProfile>>) {
        self.base.prompt_profiles =
            Arc::clone(&self.base.prompt_profiles).keeping(profile.as_ref());
        self.bound_profile.clone_from(&profile);
        self.settings.adopt_profile(profile.as_ref());
        self.profile = profile;
        let name: Arc<str> = Arc::from(self.profile_name());
        self.base.profile_tool_policy = Arc::new(self.profile_tool_policy());
        self.base.default_task_prompt_profile_name = Arc::clone(&name);
        self.base.active_prompt_profile_name = Some(name);
        let policy = &self.base.profile_tool_policy;
        self.mcp = self
            .mcp
            .take()
            .map(|mcp| mcp.with_actor_policy(Arc::clone(policy)));
    }

    /// Starts the turns over on `history` as a new assembler would: the
    /// instructions, memory and shared prefix are read again, the files read
    /// are forgotten, and the tools and system prompt are rebuilt.
    pub async fn restart(&mut self, history: &mut History) -> Result<(), AgentError> {
        self.surface = SurfaceBaseline::default();
        self.plan = None;
        self.base.file_tracker = FileReadTracker::fresh();
        self.initialize(history).await?;
        self.prime();
        Ok(())
    }

    /// Reads where the session works, its instructions and memory, and the
    /// media its restored transcript names. A following remote session
    /// reloads its project context first.
    pub async fn initialize(&mut self, history: &mut History) -> Result<(), AgentError> {
        if self.cwd == SessionCwd::Follow {
            self.base.task_environment = template::env_vars();
        }
        let instructions = match self.base.workspace_session.clone() {
            Some(workspace) if self.cwd == SessionCwd::Follow => {
                let context = self.reload_remote_context(&workspace).await?;
                agent::load_remote_instructions(&context, self.base.host_cwd.as_deref())
            }
            _ => self.read_instructions().await,
        };
        self.instructions = InstructionBaseline::adopt(instructions, history.epoch());
        self.memory = self.open_memory(history).await;
        if let Some(outputs) = &self.base.tool_output_store {
            history
                .load_media(&MediaStore::new(outputs.state_dir()))
                .await;
        }
        Ok(())
    }

    /// Builds the tools and system prompt the session describes before its
    /// first turn.
    pub fn prime(&mut self) {
        let slot = self.effective_model_slot.load_full();
        self.rebuild_tools(&slot.model, &slot.model, &ThinkingConfig::default());
        self.context_system = self.compose_system(
            &ResolvedSlots::default(),
            &self.effective_tool_filter(),
            &self.tools,
            &self.instructions,
            &self.memory,
        );
    }

    /// Takes the settings published since the last turn. A profile that is no
    /// longer on disk stays as it was loaded, and an MCP manager that started
    /// after the session declares its tools from the next rebuild on.
    pub fn adopt_settings(&mut self) {
        let Some(SessionSettings {
            config,
            prompt_profiles,
            mcp,
        }) = self.settings.take()
        else {
            return;
        };
        prompt_profiles.refresh(&mut self.profile);
        self.settings.adopt_profile(self.profile.as_ref());
        if self.mcp.is_none() {
            self.mcp =
                mcp.map(|handle| McpSession::new(handle).with_elicitors(self.elicitors.clone()));
        }
        self.mcp = self.mcp.take().map(|mcp| mcp.with_config_tools(&config));
        self.base.config = config;
        self.base.prompt_profiles = prompt_profiles.keeping(self.profile.as_ref());
    }

    /// The selected route and the one a request in `mode` runs on. An
    /// automatic continuation keeps the route already in force.
    pub async fn route(&self, mode: &AgentMode, automatic: bool) -> Result<TurnRoute, AgentError> {
        let selected = if automatic {
            self.effective_model_slot.load_full()
        } else {
            self.model_slot.load_full()
        };
        let purpose = model_purpose(mode);
        if automatic || purpose != ModelPurpose::Plan {
            return Ok(TurnRoute {
                effective: Arc::clone(&selected),
                selected,
            });
        }
        let route = || agent::ModelRoute {
            provider: &selected.provider,
            model: &selected.model,
        };
        let (provider, model) = agent::resolve_model_for_purpose(
            route(),
            route(),
            purpose,
            None,
            self.base.timeouts,
            &self.base.model_policy,
        )
        .await?;
        Ok(TurnRoute {
            selected,
            effective: Arc::new(ModelSlot {
                model,
                provider,
                home: None,
            }),
        })
    }

    /// Puts a settled session's selection in force without a turn, so the
    /// tools and prompt prepared between runs describe it. Returns the route
    /// its requests would take.
    pub async fn adopt_selection(
        &mut self,
        input: &AgentInput,
    ) -> Result<Arc<ModelSlot>, AgentError> {
        self.adopt_settings();
        let route = self.route(&input.mode, false).await?;
        self.install(
            input.mode.clone(),
            input.plan.clone(),
            &input.thinking,
            &route,
        );
        let slots = self.prompt_slots().await;
        self.context_system = self.compose_system(
            &slots,
            &self.effective_tool_filter(),
            &self.tools,
            &self.instructions,
            &self.memory,
        );
        self.context_options = RequestOptions {
            thinking: input.thinking.clone(),
            fast: input.fast,
            ..RequestOptions::default()
        };
        Ok(route.effective)
    }

    /// Waits for MCP to connect, so a prompt that beats it does not ship a
    /// turn without the MCP tools. `false` when `cancel` fired first.
    pub async fn mcp_ready(&self, cancel: &CancelToken) -> bool {
        match &self.mcp {
            Some(mcp) => cancel.race(mcp.ready()).await.is_ok(),
            None => true,
        }
    }

    /// The prefix of the turn whose last input is `inputs`'s, on `route`:
    /// instructions and memory as they stand, the prompt slots collected now,
    /// and the cached prefix kept unless it went stale.
    pub async fn prepare(
        &mut self,
        history: &History,
        inputs: &mut [AgentInput],
        route: TurnRoute,
    ) -> Result<PreparedTurn, AgentError> {
        let Some(input) = inputs.last() else {
            return Err(config_error("a turn needs an input".into()));
        };
        let (thinking, fast, mode, plan) = (
            input.thinking.clone(),
            input.fast,
            input.mode.clone(),
            input.plan.clone(),
        );
        let (current, relocated) = self.locate(history).await?;
        let key = PrefixKey {
            model: route.effective.model.spec(),
            chat_model: route.selected.model.spec(),
            thinking: thinking.clone(),
            mode: mode.clone(),
            plan: plan.clone(),
            cwd: self.cwd(),
        };
        let epoch = history.epoch();
        let rebuild = self.surface.stale(
            &key,
            epoch,
            route
                .effective
                .provider
                .prompt_cache_ttl(&route.effective.model),
            Instant::now(),
        );
        let instructions = current.and_then(|current| {
            if rebuild {
                self.instructions.rebase(current, epoch)
            } else {
                self.instructions.drift(current, epoch)
            }
        });
        let origin = self.base.session_id.clone();
        let memory = self
            .memory
            .refresh(history, origin.as_ref().map(SessionRef::as_str), rebuild)
            .await;
        self.install(mode, plan, &thinking, &route);
        for input in inputs.iter_mut() {
            if let Some(prompt) = &input.prompt {
                let messages = prompt_preamble(
                    self.mcp.as_deref(),
                    prompt,
                    route.effective.model.supports_vision(),
                )
                .await?;
                input.preamble.extend(messages);
            }
        }
        let slots = self.prompt_slots().await;
        let live = self.compose_system(
            &slots,
            &self.effective_tool_filter(),
            &self.tools,
            &self.instructions,
            &self.memory,
        );
        if rebuild {
            self.bound_profile.clone_from(&self.profile);
        }
        let settled = self.surface.settle(
            Surface::new(live, std::mem::take(&mut self.tools)),
            rebuild,
            key,
            epoch,
            history.as_slice(),
        );
        let system = settled.surface.system.clone();
        let configuration = settled.notice;
        self.tools = settled.surface.tools.clone();
        let retired: Vec<&str> = settled.retired.iter().map(String::as_str).collect();
        let tool_filter = self.effective_tool_filter().excluding(&retired);
        let options = RequestOptions {
            thinking,
            fast,
            ..RequestOptions::default()
        };
        self.context_system.clone_from(&system);
        self.context_options = options.clone();
        let custom = self.system_override.is_some();
        Ok(PreparedTurn {
            route,
            system,
            options,
            relocated,
            instructions: instructions.filter(|_| !custom),
            memory: memory.filter(|_| !custom),
            configuration,
            tool_filter,
            slots,
        })
    }

    /// The agent that runs `turn` over `history`, refreshing this session's
    /// prefix when it compacts.
    pub fn build_agent<'a>(
        &'a mut self,
        history: &'a mut History,
        turn: PreparedTurn,
        wiring: TurnWiring,
    ) -> Agent<'a> {
        let TurnRoute {
            selected,
            effective,
        } = turn.route;
        if let Some(changes) = &self.base().changes {
            changes.count_run();
        }
        let params = self.agent_params(&effective, &selected, turn.slots, turn.tool_filter);
        let environment = Some(agent::environment_block(self.vars(), &effective.model));
        let loaded = self.instructions.loaded().clone();
        let memory_store = self.memory.store().cloned();
        let mcp = self.mcp.clone();
        let local_tools = Arc::clone(&self.local_tools);
        let main_prefix = self.main_prefix.clone();
        let tools = self.tools.clone();
        self.chat_model = selected.model.clone();
        let mut agent = Agent::new(
            params,
            AgentRunParams {
                history,
                system: turn.system,
                environment,
                instructions: turn.instructions,
                memory: turn.memory,
                configuration: turn.configuration,
                mode_notice: None,
                event_tx: wiring.event_tx,
                tools,
                tools_fixed: true,
                memory_store,
            },
        )
        .with_loaded_instructions(loaded)
        .with_cancel(wiring.cancel)
        .with_goal(wiring.goal)
        .with_mcp(mcp)
        .with_code(wiring.code)
        .with_home_model(selected.home.clone())
        .with_cache_warmer(wiring.cache_warmer)
        .with_local_tools(local_tools);
        if let Some(answers) = wiring.answers {
            agent = agent.with_answers(answers);
        }
        if let Some(interrupts) = wiring.interrupts {
            agent = agent.with_interrupt_source(interrupts);
        }
        if let Some(retry_now) = wiring.retry_now {
            agent = agent.with_retry_now(retry_now);
        }
        if let Some(live) = wiring.live {
            agent = agent.with_live_switch(live);
        }
        if wiring.peer_checkpoint {
            agent = agent.with_peer_checkpoint();
        }
        if let Some(main_prefix) = main_prefix {
            agent = agent.with_main_prefix(main_prefix);
        }
        if let Some(autopilot) = wiring.autopilot {
            agent = agent.with_autopilot(autopilot);
        }
        agent.with_compaction_refresh(self)
    }

    fn install(
        &mut self,
        mode: AgentMode,
        plan: Option<PlanTarget>,
        thinking: &ThinkingConfig,
        route: &TurnRoute,
    ) {
        self.mode.store(Arc::new(mode));
        self.plan = plan;
        self.rebuild_tools(&route.effective.model, &route.selected.model, thinking);
        self.effective_model_slot
            .store(Arc::clone(&route.effective));
    }

    /// Marks the prefix used, which keeps it cached for its provider's TTL.
    pub fn finish_turn(&mut self) {
        self.surface.touch(Instant::now());
    }

    /// The refresh a compaction outside a turn runs, binding tasks to
    /// `chat_model`.
    pub fn refresher(&mut self, chat_model: Model) -> &mut dyn ContextRefresh {
        self.chat_model = chat_model;
        self
    }

    pub fn agent_params(
        &self,
        effective: &ModelSlot,
        selected: &ModelSlot,
        slots: ResolvedSlots,
        tool_filter: ToolFilter,
    ) -> AgentParams {
        let profile_name: Arc<str> = Arc::from(self.profile_name());
        AgentParams {
            provider: Arc::clone(&effective.provider),
            model: effective.model.clone(),
            chat_provider: Arc::clone(&selected.provider),
            chat_model: selected.model.clone(),
            prompt_slots: Arc::new(slots),
            default_task_prompt_profile_name: Arc::clone(&profile_name),
            active_prompt_profile_name: Some(profile_name),
            tool_ceiling: ToolFilter::ceiling_from_config(&self.base.config, &self.excluded_tools),
            profile_tool_policy: Arc::new(self.profile_tool_policy()),
            tool_filter,
            ..self.base.clone()
        }
    }

    /// Server tools never join the array: the `code` tool reaches them, and
    /// the mode is judged per call, so the session keeps no mode ceiling.
    pub fn rebuild_tools(&mut self, model: &Model, chat_model: &Model, thinking: &ThinkingConfig) {
        let policy = self.profile_tool_policy();
        let bindings = self.base.prompt_profiles.bind_for_tasks(
            model,
            chat_model,
            thinking,
            &self.base.model_policy,
            self.base.timeouts,
        );
        let definitions = self.tool_surface(&policy).definitions(
            model,
            self.vars(),
            &self.mode.load(),
            self.has_session_plan(),
            &bindings,
        );
        self.mcp = self
            .mcp
            .take()
            .map(|mcp| mcp.with_profile_policy(Arc::new(policy), ToolFilter::All));
        self.tools = definitions.declared;
        self.hosted = definitions.hosted;
    }

    /// Publishes the request the next turn would send on `slot`, as it stands
    /// between runs.
    pub fn publish_prepared_context(&self, history: &History, slot: &ModelSlot) {
        if let Some(prepared) = self.prepared_context(history, slot) {
            prepared.publish();
        }
    }

    /// The request the next turn would send on `slot`, taken as it stands
    /// between runs and not yet counted. `None` when nothing reads it.
    pub fn prepared_context<'a>(
        &'a self,
        history: &'a History,
        slot: &ModelSlot,
    ) -> Option<PreparedContext<'a>> {
        let publisher = self.base.context_publisher.clone()?;
        let messages = agent::project_request(
            history.as_slice(),
            &self.tools,
            &slot.model,
            slot.provider.reasoning_transport(&slot.model),
        );
        let options = self.context_options.clamped(&slot.model);
        let task_profiles = self.base.prompt_profiles.bind_for_tasks(
            &slot.model,
            &self.model_slot.load().model,
            &options.thinking,
            &self.base.model_policy,
            self.base.timeouts,
        );
        let filter = self.effective_tool_filter();
        let inventory = ContextInventory::configured(
            &self.base.registry,
            &self.base.prompt_profiles,
            &task_profiles,
            Some(self.profile_name()),
            Some(&BuiltinToolsInput {
                registry: &self.base.registry,
                filter: &filter,
                config: &self.base.config,
                model: &slot.model,
                session_plan: self.has_session_plan(),
                audience: ToolAudience::MAIN,
            }),
            self.mcp.as_ref(),
        );
        Some(PreparedContext {
            publisher,
            mode: AgentMode::clone(&self.mode.load()),
            model: slot.model.clone(),
            compaction_buffer: self.base.config.compaction_buffer,
            system: Cow::Borrowed(&self.context_system),
            tools: Cow::Borrowed(&self.tools),
            messages,
            cwd: PathBuf::from(self.cwd()),
            inventory,
        })
    }

    fn set_cwd(&mut self, cwd: String) {
        self.base.task_environment = self.base.task_environment.clone().set(CWD_VAR, cwd);
    }

    async fn open_memory(&self, history: &History) -> MemoryBaseline {
        MemoryBaseline::open(
            self.base.local_documents.clone(),
            self.base
                .tool_output_store
                .as_deref()
                .map(ToolOutputStore::state_dir)
                .cloned(),
            PathBuf::from(self.cwd()),
            history,
        )
        .await
    }

    /// The instructions where the session works now: its remote context's,
    /// or the files under `{cwd}`.
    async fn read_instructions(&self) -> Instructions {
        match (
            &self.base.remote_project_context,
            &self.base.workspace_session,
        ) {
            (Some(context), _) => {
                agent::load_remote_instructions(context, self.base.host_cwd.as_deref())
            }
            (None, None) => {
                let cwd = self.cwd();
                smol::unblock(move || agent::load_instructions(&cwd)).await
            }
            (None, Some(_)) => Instructions::default(),
        }
    }

    /// Brings `{cwd}` and a remote context up to date, and reads the
    /// instructions there. `None` when the session moved to another
    /// directory, whose instructions and memory it adopted already.
    async fn locate(
        &mut self,
        history: &History,
    ) -> Result<(Option<Instructions>, bool), AgentError> {
        if let Some(workspace) = self.base.workspace_session.clone() {
            let context = self.reload_remote_context(&workspace).await?;
            return Ok((
                Some(agent::load_remote_instructions(
                    &context,
                    self.base.host_cwd.as_deref(),
                )),
                false,
            ));
        }
        if self.cwd == SessionCwd::Follow {
            let previous = self.cwd();
            self.base.task_environment = template::env_vars();
            if self.cwd() != previous {
                let current = self.read_instructions().await;
                self.instructions = InstructionBaseline::adopt(current, history.epoch());
                self.memory = self.open_memory(history).await;
                return Ok((None, true));
            }
        }
        Ok((Some(self.read_instructions().await), false))
    }

    async fn reload_remote_context(
        &mut self,
        workspace: &WorkspaceSession,
    ) -> Result<Arc<RemoteProjectContext>, AgentError> {
        let (context, cwd) = self.load_remote_context(workspace, self.cwd()).await?;
        self.base.remote_project_context = Some(Arc::clone(&context));
        self.set_cwd(cwd);
        Ok(context)
    }

    /// A failure stops the session's work, which would otherwise go on under
    /// a policy that no longer holds.
    async fn load_remote_context(
        &self,
        workspace: &WorkspaceSession,
        cwd: String,
    ) -> Result<(Arc<RemoteProjectContext>, String), AgentError> {
        let loaded = RemoteRefresh {
            workspace,
            previous: self.base.remote_project_context.as_deref(),
            cwd: (self.cwd == SessionCwd::Pinned).then_some(cwd.as_str()),
            permissions: &self.base.permissions,
            background: self.base.background.as_ref(),
            workflow: self.base.workflow.as_ref(),
            subagents: &self.base.subagent_cancels,
            features: self.base.config.features,
        }
        .load()
        .await;
        if loaded.is_err() {
            let _ =
                stop_session_work(self.base.background.as_ref(), self.base.workflow.as_ref()).await;
        }
        loaded
    }

    fn compose_system(
        &self,
        slots: &ResolvedSlots,
        tool_filter: &ToolFilter,
        tools: &Value,
        instructions: &InstructionBaseline,
        memory: &MemoryBaseline,
    ) -> String {
        framed_system(
            self.system_override.as_deref(),
            self.append_system.as_deref(),
            || {
                let background = self.base.background.is_some();
                let slots =
                    execution_slots(slots, &self.base.config, background, background, tools);
                agent::build_system_prompt(
                    instructions.text(),
                    &slots,
                    tool_filter,
                    self.profile.as_deref(),
                    memory.view(),
                )
            },
        )
    }
}

impl ContextRefresh for TurnAssembler {
    fn refresh<'a>(
        &'a mut self,
        history: &'a History,
        active: ActiveContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RefreshedContext, AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let workspace = self.base.workspace_session.clone();
            let mut vars = refreshed_environment(
                self.vars(),
                template::env_vars(),
                self.cwd,
                workspace.is_some(),
            );
            let remote = match &workspace {
                Some(workspace) => {
                    let cwd = vars.apply(CWD_VAR).into_owned();
                    let (context, cwd) = self
                        .load_remote_context(workspace, cwd)
                        .await
                        .inspect_err(|_| self.base.subagent_cancels.cancel_all())?;
                    vars = vars.set(CWD_VAR, cwd);
                    Some(context)
                }
                None => None,
            };
            let current = match remote
                .as_ref()
                .or(self.base.remote_project_context.as_ref())
            {
                Some(context) => {
                    agent::load_remote_instructions(context, self.base.host_cwd.as_deref())
                }
                None => {
                    let cwd = vars.apply(CWD_VAR).into_owned();
                    smol::unblock(move || agent::load_instructions(&cwd)).await
                }
            };
            let instructions = InstructionBaseline::adopt(current, history.epoch());
            let instructions_notice = restored_notice(
                history,
                crate::prompt::INSTRUCTIONS_CHANGED_MARKER,
                crate::prompt::INSTRUCTIONS_RESTORED_PROMPT,
            );
            let relocated = vars.apply(CWD_VAR) != self.vars().apply(CWD_VAR);
            let mut memory = if relocated {
                MemoryBaseline::open(
                    self.base.local_documents.clone(),
                    self.base
                        .tool_output_store
                        .as_deref()
                        .map(ToolOutputStore::state_dir)
                        .cloned(),
                    PathBuf::from(vars.apply(CWD_VAR).as_ref()),
                    history,
                )
                .await
            } else {
                self.memory.clone()
            };
            let origin = self.base.session_id.clone();
            let memory_notice = memory
                .refresh(history, origin.as_ref().map(SessionRef::as_str), true)
                .await
                .or_else(|| {
                    restored_notice(
                        history,
                        crate::prompt::MEMORY_UPDATED_MARKER,
                        if memory.view().is_some() {
                            crate::prompt::MEMORY_REFRESHED_PROMPT
                        } else {
                            crate::prompt::MEMORY_UNAVAILABLE_PROMPT
                        },
                    )
                });
            let policy = self.profile_tool_policy();
            let bindings = self.base.prompt_profiles.bind_for_tasks(
                active.model,
                &self.chat_model,
                &active.options.thinking,
                &self.base.model_policy,
                self.base.timeouts,
            );
            let definitions = self.tool_surface(&policy).definitions(
                active.model,
                &vars,
                active.mode,
                active.mode.has_session_plan(active.plan),
                &bindings,
            );
            let tool_filter =
                session_tool_filter(&definitions.declared, &definitions.hosted, active.mode);
            let slots = self.prompt_slots().await;
            let system = self.compose_system(
                &slots,
                &tool_filter,
                &definitions.declared,
                &instructions,
                &memory,
            );
            let settled = self.surface.settle(
                Surface::new(system, definitions.declared),
                true,
                PrefixKey {
                    model: active.model.spec(),
                    chat_model: self.chat_model.spec(),
                    thinking: active.options.thinking.clone(),
                    mode: active.mode.clone(),
                    plan: active.plan.cloned(),
                    cwd: vars.apply(CWD_VAR).into_owned(),
                },
                history.epoch(),
                history.as_slice(),
            );
            let system = settled.surface.system.clone();
            let tools = settled.surface.tools.clone();
            let configuration = settled.notice;
            let custom = self.system_override.is_some();
            let refreshed = RefreshedContext {
                system: system.clone(),
                environment: Some(agent::environment_block(&vars, active.model)),
                instructions: if custom {
                    restored_notice(
                        history,
                        crate::prompt::INSTRUCTIONS_CHANGED_MARKER,
                        crate::prompt::INSTRUCTIONS_CUSTOM_PROMPT,
                    )
                } else {
                    instructions_notice
                },
                memory: if custom {
                    restored_notice(
                        history,
                        crate::prompt::MEMORY_UPDATED_MARKER,
                        crate::prompt::MEMORY_UNAVAILABLE_PROMPT,
                    )
                } else {
                    memory_notice
                },
                configuration,
                tools: tools.clone(),
                tool_filter,
                loaded_instructions: instructions.loaded().clone(),
                remote_project_context: remote.clone(),
                task_environment: vars.clone(),
                memory_store: memory.store().cloned(),
            };
            self.base.task_environment = vars;
            if remote.is_some() {
                self.base.remote_project_context = remote;
            }
            self.instructions = instructions;
            self.memory = memory;
            self.tools = tools;
            self.hosted = definitions.hosted;
            self.mcp = self
                .mcp
                .take()
                .map(|mcp| mcp.with_profile_policy(Arc::new(policy), ToolFilter::All));
            self.bound_profile.clone_from(&self.profile);
            self.context_system.clone_from(&system);
            self.context_options = active.options.clone();
            if let Some(hook) = &self.prefix_hook {
                hook(BoundPrefix {
                    provider: Arc::clone(active.provider),
                    model: active.model.clone(),
                    system,
                    tools: self.tools.clone(),
                    opts: active.options.clone(),
                    profile: self.profile.clone(),
                });
            }
            Ok(refreshed)
        })
    }
}

/// Runs `inputs` as one turn of `agent`.
pub async fn run_inputs(
    agent: &mut Agent<'_>,
    mut inputs: Vec<AgentInput>,
    kind: RunKind,
) -> Result<DoneReason, AgentError> {
    let Some(last) = inputs.pop() else {
        return Ok(DoneReason::EndTurn);
    };
    if kind == RunKind::PeerWake {
        return agent.run_peer_wake(last).await;
    }
    if inputs.is_empty() {
        return agent.run(last).await;
    }
    inputs.push(last);
    let first = inputs.remove(0);
    match kind {
        RunKind::Initial => agent.run_initial_batch(first, inputs).await,
        RunKind::Queued | RunKind::PeerWake => agent.run_batch(first, inputs).await,
    }
}

/// An input the user did not write: it carries no message, attachment, MCP
/// prompt or resume.
pub fn is_automatic_input(input: &AgentInput) -> bool {
    input.message.is_empty()
        && input.images.is_empty()
        && input.mentions.is_empty()
        && input.commits.is_empty()
        && input.prompt.is_none()
        && !input.resume
}

/// Authenticates, in the background, every MCP server that asked for it.
pub fn spawn_mcp_oauth(handle: &McpHandle) {
    let snapshot = handle.reader().load().clone();
    for info in snapshot.infos.iter() {
        let McpServerStatus::NeedsAuth { ref url } = info.status else {
            continue;
        };
        let Some(ref server_url) = info.url else {
            continue;
        };
        let handle = handle.clone();
        let server_name = info.name.clone();
        let server_url = server_url.clone();
        let www_auth = url.clone();
        let oauth = info.oauth.clone();
        let resolved_addresses = info.resolved_addresses.clone();
        smol::spawn(async move {
            let storage = match caudra_storage::StateDir::resolve() {
                Ok(storage) => storage,
                Err(error) => {
                    warn!(server = %server_name, %error, "cannot resolve storage for OAuth");
                    return;
                }
            };
            if let Err(error) = crate::mcp::oauth::authenticate(
                &server_name,
                &server_url,
                www_auth.as_deref(),
                &storage,
                crate::mcp::oauth::Interaction::Background,
                oauth,
                Some(&resolved_addresses),
            )
            .await
            {
                warn!(server = %server_name, %error, "background OAuth failed");
                return;
            }
            handle.send(McpCommand::Reconnect {
                server: server_name.clone(),
            });
            info!(server = %server_name, "MCP server authenticated via OAuth");
        })
        .detach();
    }
}

/// The tools a run may call: the declared ones and those its `code` modules
/// dispatch, which the request never declares.
pub fn session_tool_filter(tools: &Value, hosted: &[String], mode: &AgentMode) -> ToolFilter {
    ToolDefinitions {
        declared: tools.clone(),
        hosted: hosted.to_vec(),
    }
    .available_filter()
    .for_mode(mode)
}

pub fn tool_names(tools: &Value) -> Vec<String> {
    tools
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn model_purpose(mode: &AgentMode) -> ModelPurpose {
    if mode.is_planning() {
        ModelPurpose::Plan
    } else {
        ModelPurpose::Chat
    }
}

/// The environment a refresh describes: `current`, the process's, where the
/// session follows it, and otherwise `previous` with today's date and, on
/// this machine, the checkout as it stands.
pub fn refreshed_environment(
    previous: &Vars,
    current: Vars,
    cwd: SessionCwd,
    remote: bool,
) -> Vars {
    if cwd == SessionCwd::Follow && !remote {
        return current;
    }
    let refreshed = previous
        .clone()
        .set(DATE_VAR, current.apply(DATE_VAR).into_owned());
    if remote {
        return refreshed;
    }
    let checkout = template::checkout_section(Path::new(refreshed.apply(CWD_VAR).as_ref()));
    refreshed.set(crate::prompt::CHECKOUT_SLOT, checkout)
}

/// The system prompt `build` makes, unless the session replaced it, with the
/// session's addition after it.
fn framed_system(
    system_override: Option<&str>,
    append: Option<&str>,
    build: impl FnOnce() -> String,
) -> String {
    let mut system = system_override.map_or_else(build, str::to_owned);
    if let Some(append) = append {
        system.push('\n');
        system.push_str(append);
    }
    system
}

fn restored_notice(history: &History, marker: &str, restored: &str) -> Option<String> {
    agent::last_announced(history.as_slice(), &[marker])
        .is_some_and(|text| text != restored)
        .then(|| restored.to_owned())
}

fn config_error(message: String) -> AgentError {
    AgentError::Config { message }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use caudra_providers::ModelPurpose;
    use serde_json::json;
    use test_case::test_case;

    use super::{
        SessionCwd, framed_system, model_purpose, refreshed_environment, restored_notice,
        tool_names,
    };
    use crate::template::{self, Vars};
    use crate::{AgentMode, History, Message};

    const BUILT_PROMPT: &str = "built";
    const STALE_DATE: &str = "stale date";
    const REMOTE_CWD: &str = "remote/project";
    const REMOTE_PLATFORM: &str = "remote-os";
    const SCRATCH: &str = "session-specific scratch";
    const PLAN_FILE: &str = "plan.md";

    #[test_case(None, None, "built"; "built_prompt")]
    #[test_case(Some("override"), None, "override"; "override_is_exact")]
    #[test_case(Some("override\n"), Some("append"), "override\n\nappend"; "append_preserves_newlines")]
    #[test_case(None, Some(""), "built\n"; "empty_append_still_adds_newline")]
    fn refreshed_system_preserves_override_and_append(
        system_override: Option<&str>,
        append: Option<&str>,
        expected: &str,
    ) {
        let system = framed_system(system_override, append, || {
            assert!(system_override.is_none());
            BUILT_PROMPT.to_owned()
        });
        assert_eq!(system, expected);
    }

    #[test_case(SessionCwd::Pinned; "pinned")]
    #[test_case(SessionCwd::Follow; "following")]
    fn refreshed_environment_keeps_remote_identity_and_scratch(cwd: SessionCwd) {
        let vars = Vars::new()
            .set("{date}", STALE_DATE)
            .set("{cwd}", REMOTE_CWD)
            .set("{platform}", REMOTE_PLATFORM)
            .set("{scratch}", SCRATCH);
        let refreshed = refreshed_environment(&vars, template::env_vars(), cwd, true);
        assert_ne!(refreshed.apply("{date}"), STALE_DATE);
        assert_eq!(vars.apply("{date}"), STALE_DATE);
        assert_eq!(refreshed.apply("{cwd}"), REMOTE_CWD);
        assert_eq!(refreshed.apply("{platform}"), REMOTE_PLATFORM);
        assert_eq!(refreshed.apply("{scratch}"), SCRATCH);
    }

    #[test_case(crate::prompt::INSTRUCTIONS_CHANGED_MARKER, crate::prompt::INSTRUCTIONS_RESTORED_PROMPT; "restored_instruction_drift")]
    #[test_case(crate::prompt::MEMORY_UPDATED_MARKER, crate::prompt::MEMORY_UNAVAILABLE_PROMPT; "missing_memory_withdraws_without_claiming_a_refreshed_view")]
    fn refresh_withdraws_resumed_notices_once(marker: &str, restored: &str) {
        let mut history = History::new(vec![Message::observation(marker.to_owned())]);
        assert_eq!(
            restored_notice(&history, marker, restored).as_deref(),
            Some(restored)
        );
        history.push(Message::observation(restored.to_owned()));
        assert!(restored_notice(&history, marker, restored).is_none());
    }

    #[test_case(AgentMode::Build, ModelPurpose::Chat; "build_uses_chat")]
    #[test_case(AgentMode::ReadOnly, ModelPurpose::Chat; "read_only_uses_chat")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), ModelPurpose::Plan; "plan_uses_plan")]
    fn main_turn_model_purpose_depends_only_on_plan_mode(mode: AgentMode, expected: ModelPurpose) {
        assert_eq!(model_purpose(&mode), expected);
    }

    #[test]
    fn tool_names_skips_entries_without_one() {
        let tools = json!([{"name": "read"}, {"type": "function"}, {"name": "bash"}]);
        assert_eq!(tool_names(&tools), vec!["read", "bash"]);
    }
}
