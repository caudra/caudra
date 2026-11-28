//! What runs beside a session's turns, whichever front end drives them: the
//! memory pump, the continual learner, the cache warmer, the prefix a side
//! question continues, the context gauge and the tools preview.

use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(debug_assertions)]
use std::time::Duration;

use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_config::{AgentConfig, ModelPolicy, ProfileToolPolicy};
use caudra_providers::model_registry::{self, Binding};
use caudra_providers::provider::Provider;
use caudra_providers::{CacheKey, Model, ModelPurpose, RequestOptions, ThinkingConfig};
#[cfg(debug_assertions)]
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::tool_outputs::ToolOutputStore;
use serde_json::Value;
use tracing::warn;

use super::query::{Revisioned, ToolsPreviewSelection};
use super::sender::EnvelopeSender;
use super::turn::{
    BoundPrefix, ModelSlot, PrefixHook, PreparedTurn, RemoteRefresh, ToolSurface, TurnAssembler,
};
use crate::agent;
use crate::agent::cache_warming::{CacheWarmer, WarmerContext, WarmerRef};
use crate::agent::task_runner::{HostExtras, ModelResolver, TaskHostContext};
use crate::context::{
    BuiltinToolsInput, ContextCapture, ContextInventory, ContextMcpInventory, ContextReadiness,
    ContextSnapshot, ContextStore, MainPrefix, RequestPrefix,
};
use crate::learning::runner::Spend;
use crate::learning::{Learner, LearnerDeps, LearnerHandle};
use crate::mcp::{McpSession, McpSnapshot};
use crate::memory::compactor::{Ledger, Pump};
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::{PromptProfileCatalog, SystemPromptProfile, TaskProfileBindings};
use crate::template::{self, Vars};
#[cfg(debug_assertions)]
use crate::test_gate::{Gates, Held};
use crate::tools::native::plan::PlanTarget;
use crate::tools::{ToolAudience, ToolContext, ToolDefinitions, ToolFilter, ToolRegistry};
use crate::types::{LEARNING_EVENT_RUN_ID, MEMORY_EVENT_RUN_ID};
use crate::{AgentMode, AnswerBroker, CancelToken, EventSender, History};

const CWD_VAR: &str = "{cwd}";
const TASK_CONTEXT_UNAVAILABLE: &str = "Remote project context unavailable for task continuation";

/// Counts every tools preview any source answered, so a later answer always reads higher.
static PREVIEW_REVISIONS: AtomicU64 = AtomicU64::new(0);

#[cfg(debug_assertions)]
static CONTEXT_GATES: Gates = Gates::new();

/// Holds the count of the context snapshot the session's next start publishes,
/// until dropped. Other sessions count as usual.
#[cfg(debug_assertions)]
pub struct StartContextHold(Held);

#[cfg(debug_assertions)]
impl StartContextHold {
    pub fn of(session_id: SessionId) -> Self {
        Self(CONTEXT_GATES.hold(session_id))
    }

    /// Whether the held count began within `timeout`.
    pub fn entered(&self, timeout: Duration) -> bool {
        self.0.entered(timeout)
    }
}

/// The prefix of the last live request and the route that sent it, captured
/// where the run builds it and published as one unit so a model switch cannot
/// pair a new provider with stale tools or system text.
pub struct BtwPrompt {
    pub provider: Arc<dyn Provider>,
    pub model: Model,
    pub system: String,
    pub tools: Value,
    pub opts: RequestOptions,
    /// The profile `system` was built from. An edit on disk moves past it, and
    /// `system` keeps it until the prompt is rebuilt.
    pub profile: Option<Arc<SystemPromptProfile>>,
    /// The plan the run works on, which a side question reads.
    pub plan: Option<PlanTarget>,
    /// How many prompts its publisher stored, this one included.
    pub revision: u64,
}

impl BtwPrompt {
    /// Whether `current`, the profile as the session holds it now, builds
    /// another prompt than the one `system` was built from.
    pub fn outdated_by(&self, current: Option<&SystemPromptProfile>) -> bool {
        match (self.profile.as_deref(), current) {
            (Some(bound), Some(current)) => !bound.same_prompt(current),
            (bound, current) => bound.is_some() != current.is_some(),
        }
    }

    /// The prefix an aside over the main conversation continues, read from
    /// `cache_key`'s cache.
    pub fn prefix(&self, cache_key: CacheKey) -> RequestPrefix {
        self.request(Some(cache_key))
    }

    fn request(&self, cache_key: Option<CacheKey>) -> RequestPrefix {
        RequestPrefix {
            provider: Arc::clone(&self.provider),
            model: self.model.clone(),
            system: self.system.clone(),
            tools: self.tools.clone(),
            opts: self.opts.clone(),
            cache_key,
            plan: self.plan.clone(),
        }
    }
}

impl From<&RequestPrefix> for BtwPrompt {
    fn from(prefix: &RequestPrefix) -> Self {
        Self {
            provider: Arc::clone(&prefix.provider),
            model: prefix.model.clone(),
            system: prefix.system.clone(),
            tools: prefix.tools.clone(),
            opts: prefix.opts.clone(),
            profile: None,
            plan: prefix.plan.clone(),
            revision: 0,
        }
    }
}

pub type SharedBtwPrompt = Arc<ArcSwap<BtwPrompt>>;

/// Where a session publishes the prefix its live request bound: the prompt a
/// `/btw` continues, and the [`MainPrefix`] a host's side question reads.
#[derive(Clone)]
pub struct PrefixPublisher {
    prompt: SharedBtwPrompt,
    main: MainPrefix,
    cache_key: Option<CacheKey>,
}

impl PrefixPublisher {
    /// Empty until the session binds a prefix, on `slot`'s route.
    pub fn new(slot: &ModelSlot, cache_key: Option<CacheKey>) -> Self {
        Self {
            prompt: Arc::new(ArcSwap::from_pointee(BtwPrompt {
                provider: Arc::clone(&slot.provider),
                model: slot.model.clone(),
                system: String::new(),
                tools: Value::Null,
                opts: RequestOptions::default(),
                profile: None,
                plan: None,
                revision: 0,
            })),
            main: MainPrefix::default(),
            cache_key,
        }
    }

    pub fn main(&self) -> MainPrefix {
        Arc::clone(&self.main)
    }

    /// Takes the prefix a compaction mid-turn rebinds.
    pub fn hook(&self) -> PrefixHook {
        let publisher = self.clone();
        Arc::new(move |prefix: BoundPrefix| {
            let plan = publisher.prompt.load().plan.clone();
            publisher.store(BtwPrompt {
                provider: prefix.provider,
                model: prefix.model,
                system: prefix.system,
                tools: prefix.tools,
                opts: prefix.opts,
                profile: prefix.profile,
                plan,
                revision: 0,
            });
        })
    }

    /// Captures the prefix of the live request as it was built, never a
    /// rebuild of it: the route, system text, and tool array are the ones the
    /// run bound, so a `/btw` continues the same cached prefix and agrees with
    /// the environment reminder the transcript already carries for that model.
    /// The tools are the ones the run sends, after it drops what it cannot
    /// use, not the array it was handed.
    fn publish(
        &self,
        assembler: &TurnAssembler,
        slot: &ModelSlot,
        system: &str,
        opts: RequestOptions,
    ) {
        let mut tools = assembler.tools().clone();
        assembler
            .agent_params(slot, slot, ResolvedSlots::default(), ToolFilter::All)
            .request_tools(&mut tools);
        self.store(BtwPrompt {
            provider: Arc::clone(&slot.provider),
            model: slot.model.clone(),
            system: system.to_owned(),
            tools,
            opts,
            profile: assembler.bound_profile().cloned(),
            plan: assembler
                .mode()
                .plan_target()
                .or_else(|| assembler.plan().cloned()),
            revision: 0,
        });
    }

    fn store(&self, mut prompt: BtwPrompt) {
        prompt.revision = self.prompt.load().revision + 1;
        self.main
            .store(Some(Arc::new(prompt.request(self.cache_key.clone()))));
        self.prompt.store(Arc::new(prompt));
    }
}

/// What a front end hands its session's sidecars.
pub struct SidecarDeps {
    /// Where the memory pump and the learner report.
    pub events: EnvelopeSender,
    /// The chat model memory summaries follow.
    pub chat: ModelResolver,
    /// The model the learner's tasks start on.
    pub tasks: ModelResolver,
    pub prefix: PrefixPublisher,
    /// Where the context gauge reads the session's snapshots, which the
    /// assembler's base publishes into.
    pub context: ContextStore,
}

/// The work beside a session's turns. The turn loop calls its hooks; each
/// sidecar drops with it.
pub struct SessionSidecars {
    events: EnvelopeSender,
    chat: ModelResolver,
    tasks: ModelResolver,
    /// Summarizes the session memory's store. `None` when summaries are off
    /// or there is no memory.
    memory_pumps: Vec<Pump>,
    /// Continual learning for the session's project. `None` when learning is
    /// off, the session is not stored, or it works in a remote workspace.
    learner: Option<Learner>,
    /// What `/learn` asks for a run through, swapped with the learner.
    learner_handle: Arc<ArcSwapOption<LearnerHandle>>,
    /// Shared by every run, so idle warming outlives the run that armed it.
    cache_warmer: CacheWarmer,
    prefix: PrefixPublisher,
    context: ContextStore,
    tools_preview: Arc<ToolsPreviewSource>,
}

impl SessionSidecars {
    /// Nothing runs until [`Self::on_relocated`] places the session.
    pub fn new(deps: SidecarDeps, assembler: &TurnAssembler) -> Self {
        let base = assembler.base();
        let cache_warmer = CacheWarmer::new(
            base.config.cache_warming,
            WarmerContext {
                session_id: base
                    .session_id
                    .as_ref()
                    .map(|id| id.id().to_string())
                    .unwrap_or_default(),
                subagent: None,
                cwd: assembler.cwd(),
            },
        );
        Self {
            events: deps.events,
            chat: deps.chat,
            tasks: deps.tasks,
            memory_pumps: Vec::new(),
            learner: None,
            learner_handle: Arc::default(),
            cache_warmer,
            prefix: deps.prefix,
            context: deps.context,
            tools_preview: Arc::new(ToolsPreviewSource::of(assembler)),
        }
    }

    pub fn learner_handle(&self) -> Arc<ArcSwapOption<LearnerHandle>> {
        Arc::clone(&self.learner_handle)
    }

    pub fn cache_warmer(&self) -> CacheWarmer {
        self.cache_warmer.clone()
    }

    pub fn warmer_ref(&self) -> WarmerRef {
        self.cache_warmer.downgrade()
    }

    pub fn prompt(&self) -> SharedBtwPrompt {
        Arc::clone(&self.prefix.prompt)
    }

    pub fn context_store(&self) -> ContextStore {
        self.context.clone()
    }

    pub fn tools_preview(&self) -> Arc<ToolsPreviewSource> {
        Arc::clone(&self.tools_preview)
    }

    /// The session settled where it works, at start or after a move: one
    /// pump per memory, and a learner for the project it works in now. A
    /// learner run in flight drops with the old one and advances nothing.
    pub async fn on_relocated(&mut self, assembler: &TurnAssembler) {
        self.on_memory_changed(assembler);
        self.restart_learner(assembler).await;
    }

    /// One pump per memory, the project's and each visible collection's: a
    /// memory that stayed keeps its pump, and one that changed replaces it.
    pub fn on_memory_changed(&mut self, assembler: &TurnAssembler) {
        let base = assembler.base();
        if !base.config.summarize_memory {
            self.memory_pumps.clear();
            return;
        }
        let collections = assembler
            .memory_global()
            .collections()
            .iter()
            .map(|global| &global.store);
        let mut kept = mem::take(&mut self.memory_pumps);
        self.memory_pumps = assembler
            .memory_store()
            .into_iter()
            .chain(collections)
            .map(|store| {
                match kept
                    .iter()
                    .position(|pump| Arc::ptr_eq(pump.store(), store))
                {
                    Some(at) => kept.swap_remove(at),
                    None => Pump::start(
                        Arc::clone(store),
                        Arc::clone(&self.chat),
                        Arc::clone(&base.model_policy),
                        base.timeouts,
                        EventSender::new(self.events.clone(), MEMORY_EVENT_RUN_ID),
                        ledger(assembler),
                    ),
                }
            })
            .collect();
    }

    /// Publishes what the next turn on `slot` would send, as it stands between
    /// runs: the prefix a `/btw` continues and the context gauge's snapshot.
    pub fn publish(&self, assembler: &TurnAssembler, history: &History, slot: &ModelSlot) {
        self.publish_prefix(assembler, slot);
        assembler.publish_prepared_context(history, slot);
    }

    /// [`Self::publish`] for a session that is starting, whose opener must not
    /// wait for the count: the prefix at once, and the snapshot from the
    /// blocking pool once counted, unless a newer one landed first.
    pub fn publish_at_start(&self, assembler: &TurnAssembler, history: &History, slot: &ModelSlot) {
        self.publish_prefix(assembler, slot);
        let Some(prepared) = assembler.prepared_context(history, slot) else {
            return;
        };
        let prepared = prepared.into_owned();
        #[cfg(debug_assertions)]
        let session_id = assembler.base().session_id.as_ref().map(SessionRef::id);
        smol::spawn(async move {
            #[cfg(debug_assertions)]
            if let Some(session_id) = session_id {
                CONTEXT_GATES.pass(session_id).await;
            }
            smol::unblock(move || prepared.publish_if_absent()).await;
        })
        .detach();
    }

    fn publish_prefix(&self, assembler: &TurnAssembler, slot: &ModelSlot) {
        self.prefix.publish(
            assembler,
            slot,
            assembler.context_system(),
            assembler.context_options().clone(),
        );
    }

    /// The turn `turn` is about to run: the prefix it bound, a warmer that
    /// stops once the selection moves past its model, and a learner that
    /// waits for it.
    pub async fn before_turn(&mut self, assembler: &TurnAssembler, turn: &PreparedTurn) {
        if turn.relocated {
            self.on_relocated(assembler).await;
        }
        self.prefix.publish(
            assembler,
            &turn.route.effective,
            &turn.system,
            turn.options.clone(),
        );
        let model_slot = Arc::clone(assembler.model_slot());
        let selected = turn.route.selected.model.spec();
        self.cache_warmer
            .set_guard(Arc::new(move || model_slot.load().model.spec() == selected));
        if let Some(learner) = &self.learner {
            learner.hold();
        }
    }

    /// A turn settled: the memory it wrote waits for its summaries, and the
    /// learner for the session to stay idle.
    pub fn after_turn(&mut self, assembler: &TurnAssembler) {
        self.on_memory_changed(assembler);
        for pump in &self.memory_pumps {
            pump.nudge();
        }
        if let Some(learner) = &self.learner {
            learner.nudge();
        }
    }

    /// A compaction between runs rebound the prefix and may have moved the
    /// memory.
    pub fn after_compaction(&mut self, assembler: &TurnAssembler, history: &History) {
        self.on_memory_changed(assembler);
        self.publish(
            assembler,
            history,
            &assembler.effective_model_slot().load_full(),
        );
    }

    async fn restart_learner(&mut self, assembler: &TurnAssembler) {
        self.learner = None;
        self.learner_handle.store(None);
        let base = assembler.base();
        let local = base.workspace_session.is_none() && base.remote_project_context.is_none();
        let Some(state) = base
            .tool_output_store
            .as_deref()
            .map(ToolOutputStore::state_dir)
            .filter(|state| !state.is_ephemeral())
            .cloned()
        else {
            return;
        };
        if !base.config.continual_learning || base.session_id.is_none() || !local {
            return;
        }
        let host = match task_host(assembler, None, Arc::clone(&self.tasks)).await {
            Ok(host) => host,
            Err(error) => {
                warn!(%error, "continual learning unavailable without a task host");
                return;
            }
        };
        let learner = Learner::start(LearnerDeps {
            state: state.clone(),
            cwd: PathBuf::from(assembler.cwd()),
            config_dir: caudra_storage::paths::config_dir().ok(),
            host,
            memory: assembler.memory_store().cloned(),
            targets: base.config.learning_targets.clone(),
            spend: Spend {
                events: EventSender::new(self.events.clone(), LEARNING_EVENT_RUN_ID),
                ledger: Some(Ledger {
                    state,
                    cwd: assembler.cwd(),
                }),
            },
        });
        self.learner_handle.store(Some(Arc::new(learner.handle())));
        self.learner = Some(learner);
    }
}

/// Where the session's own background spend is filed: its runtime writes the
/// ledger row, so no front end records it again from the event.
fn ledger(assembler: &TurnAssembler) -> Option<Ledger> {
    let state = assembler
        .base()
        .tool_output_store
        .as_deref()?
        .state_dir()
        .clone();
    Some(Ledger {
        state,
        cwd: assembler.cwd(),
    })
}

/// Resolves the model `slot` holds when the work it serves starts.
pub fn slot_resolver(slot: &Arc<ArcSwap<ModelSlot>>) -> ModelResolver {
    let slot = Arc::clone(slot);
    Arc::new(move || {
        let slot = slot.load();
        (Arc::clone(&slot.provider), Arc::new(slot.model.clone()))
    })
}

/// What a task the session starts outside a turn runs with: the session's
/// tools, instructions and MCP, its working directory as the workspace sees
/// it, and `model`.
pub async fn task_host(
    assembler: &TurnAssembler,
    answers: Option<Arc<AnswerBroker>>,
    model: ModelResolver,
) -> Result<TaskHostContext, String> {
    let base = assembler.base();
    let mut params = assembler.agent_params(
        &assembler.effective_model_slot().load(),
        &assembler.model_slot().load(),
        assembler.prompt_slots().await,
        ToolFilter::ceiling_from_config(&base.config, assembler.excluded_tools()),
    );
    if let Some(workspace) = &base.workspace_session {
        let cwd = crate::workspace_logical_cwd(workspace).await?;
        params.task_environment = params.task_environment.set(CWD_VAR, cwd);
    }
    let loaded_instructions = match &base.remote_project_context {
        Some(context) => agent::load_remote_instructions(context, base.host_cwd.as_deref()).loaded,
        None if base.workspace_session.is_some() => {
            return Err(TASK_CONTEXT_UNAVAILABLE.into());
        }
        None => agent::load_instructions(&params.task_environment.apply(CWD_VAR)).loaded,
    };
    Ok(TaskHostContext::from_agent_params(
        &params,
        HostExtras {
            mcp: assembler.mcp().cloned(),
            loaded_instructions,
            answers,
        },
        model,
        Arc::new({
            let mode = assembler.shared_mode();
            move || AgentMode::clone(&mode.load())
        }),
        Arc::clone(&base.subagent_cancels),
    ))
}

/// The context a task `host` starts outside a turn runs in, with a remote
/// workspace's project context read afresh.
pub async fn task_context(
    host: &TaskHostContext,
    cancel: CancelToken,
    events: EventSender,
    call_id: &str,
) -> Result<ToolContext, String> {
    let mut host = host.clone();
    if let Some(workspace) = &host.workspace_session {
        let (context, cwd) = RemoteRefresh {
            workspace,
            previous: host.remote_project_context.as_deref(),
            cwd: None,
            permissions: &host.permissions,
            background: None,
            subagents: &host.subagent_cancels,
            features: host.config.features,
        }
        .load()
        .await
        .map_err(|error| error.user_message())?;
        host.loaded_instructions =
            agent::load_remote_instructions(&context, host.host_cwd.as_deref()).loaded;
        host.remote_project_context = Some(context);
        host.task_environment = host.task_environment.set(CWD_VAR, cwd);
    }
    host.tool_context(cancel, events, call_id).await
}

/// What the tools inspector previews for the next message a user types,
/// without a turn: the session's registry, profile and MCP under a selection
/// the caller names.
pub struct ToolsPreviewSource {
    pub registry: Arc<ToolRegistry>,
    config: AgentConfig,
    profile_name: Arc<str>,
    profile: Arc<ProfileToolPolicy>,
    profiles: Arc<PromptProfileCatalog>,
    model_policy: Arc<ModelPolicy>,
    background_available: bool,
    pub mcp: Option<McpSession>,
    /// The preview it answered last, which it answers again until what it read moves.
    previewed: Mutex<Option<Previewed>>,
}

/// What a tools preview read, which a later selection reads again only when it moved.
#[derive(PartialEq)]
struct PreviewKey {
    mode: AgentMode,
    session_plan: bool,
    chat_model: String,
    model: String,
    bindings: [Option<Binding>; ModelPurpose::ALL.len()],
    window: u32,
    thinking: ThinkingConfig,
    cwd: String,
    registry_revision: u64,
}

impl PreviewKey {
    fn of(selection: &ToolsPreviewSelection, registry: &ToolRegistry) -> Self {
        Self {
            mode: selection.mode.clone(),
            session_plan: selection.session_plan,
            chat_model: selection.chat_model.spec(),
            model: selection.model.spec(),
            bindings: ModelPurpose::ALL.map(model_registry::binding),
            window: selection.model.context_window,
            thinking: selection.thinking.clone(),
            cwd: selection.cwd.clone(),
            registry_revision: registry.authority_snapshot().revision(),
        }
    }
}

struct Previewed {
    key: PreviewKey,
    mcp: Option<Arc<McpSnapshot>>,
    answer: Revisioned<Option<Arc<ContextSnapshot>>>,
}

impl ToolsPreviewSource {
    pub fn of(assembler: &TurnAssembler) -> Self {
        let base = assembler.base();
        Self {
            registry: Arc::clone(&base.registry),
            config: base.config.clone(),
            profile_name: Arc::from(assembler.profile_name()),
            profile: Arc::new(assembler.profile_tool_policy()),
            profiles: Arc::clone(&base.prompt_profiles),
            model_policy: Arc::clone(&base.model_policy),
            background_available: base.background.is_some(),
            mcp: assembler.mcp().cloned(),
            previewed: Mutex::default(),
        }
    }

    /// A source over `registry` alone, under `config` and `profile`.
    pub fn detached(
        registry: Arc<ToolRegistry>,
        config: AgentConfig,
        profile: ProfileToolPolicy,
    ) -> Self {
        Self {
            registry,
            config,
            profile_name: crate::prompt::profile::BUILTIN_PROFILE_NAME.into(),
            profile: Arc::new(profile),
            profiles: Arc::default(),
            model_policy: Arc::default(),
            background_available: false,
            mcp: None,
            previewed: Mutex::default(),
        }
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    /// What the next user message would carry under `selection`, read again only once the
    /// selection, the registry, the model bindings or MCP moved. Nothing under a profile this
    /// source is not bound to.
    pub fn preview(
        &self,
        selection: &ToolsPreviewSelection,
    ) -> Revisioned<Option<Arc<ContextSnapshot>>> {
        if selection.profile != *self.profile_name {
            return Revisioned {
                revision: PREVIEW_REVISIONS.fetch_add(1, Ordering::AcqRel) + 1,
                value: None,
            };
        }
        let key = PreviewKey::of(selection, &self.registry);
        let mcp = self.mcp.as_ref().map(|mcp| mcp.reader().load_full());
        let mut previewed = self
            .previewed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = previewed.as_ref().filter(|held| {
            held.key == key
                && match (&held.mcp, &mcp) {
                    (Some(held), Some(current)) => Arc::ptr_eq(held, current),
                    (held, current) => held.is_none() && current.is_none(),
                }
        }) {
            return held.answer.clone();
        }
        let snapshot = self.snapshot(
            &selection.model,
            &selection.chat_model,
            &selection.thinking,
            &selection.mode,
            selection.session_plan,
            &selection.cwd,
        );
        let answer = Revisioned {
            revision: PREVIEW_REVISIONS.fetch_add(1, Ordering::AcqRel) + 1,
            value: Some(Arc::new(snapshot)),
        };
        *previewed = Some(Previewed {
            key,
            mcp,
            answer: answer.clone(),
        });
        answer
    }

    fn definitions(
        &self,
        model: &Model,
        vars: &Vars,
        mode: &AgentMode,
        session_plan: bool,
        bindings: &TaskProfileBindings,
    ) -> ToolDefinitions {
        ToolSurface {
            registry: &self.registry,
            config: &self.config,
            excluded: &[],
            profile: &self.profile,
            background_available: self.background_available,
            permissions: None,
        }
        .definitions(model, vars, mode, session_plan, bindings)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn snapshot(
        &self,
        model: &Model,
        chat_model: &Model,
        thinking: &ThinkingConfig,
        mode: &AgentMode,
        session_plan: bool,
        cwd: &str,
    ) -> ContextSnapshot {
        let bindings = self.profiles.bind_for_tasks_for_inspection(
            model,
            chat_model,
            thinking,
            &self.model_policy,
        );
        let definitions = self.definitions(
            model,
            &template::env_vars_at(Path::new(cwd)),
            mode,
            session_plan,
            &bindings,
        );
        let mcp = self.mcp.clone().map(|mcp| {
            mcp.with_profile_policy(
                Arc::clone(&self.profile),
                ToolFilter::All.for_mcp_mode(mode),
            )
        });
        let inventory = ContextInventory {
            builtins: BuiltinToolsInput {
                registry: &self.registry,
                filter: &ToolFilter::from_config(&self.config, model, &[]).for_mode(mode),
                config: &self.config,
                model,
                session_plan,
                audience: ToolAudience::MAIN,
            }
            .inventory(&self.profile),
            mcp: mcp
                .as_ref()
                .map(|mcp| ContextMcpInventory::from_statuses(mcp.tool_inventory()))
                .unwrap_or_default(),
            ..ContextInventory::default()
        };
        ContextSnapshot::capture(ContextCapture {
            readiness: ContextReadiness::PreparedNextRequest,
            mode,
            audience: ToolAudience::MAIN,
            model,
            auto_compact: false,
            compaction_buffer: None,
            system: "",
            tools: &definitions.declared,
            projected_messages: &[],
            measured: None,
            inventory,
        })
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::{SessionId, SessionRef};

    use super::*;
    use crate::tools::NullProvider;

    const MODEL_SPEC: &str = "anthropic/claude-test";
    const SESSION: &str = "CNK1hV6GWoysH3KQMm5wu";
    const BOUND_SYSTEM: &str = "the system a compaction rebound";

    fn slot() -> ModelSlot {
        ModelSlot {
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            provider: Arc::new(NullProvider),
            home: None,
        }
    }

    #[test]
    fn a_rebound_prefix_reaches_the_btw_prompt_and_the_main_prefix() {
        let cache_key = CacheKey::session(&SessionRef::from(SESSION.parse::<SessionId>().unwrap()));
        let publisher = PrefixPublisher::new(&slot(), Some(cache_key.clone()));
        assert!(publisher.main().load().is_none());
        let slot = slot();
        (publisher.hook())(BoundPrefix {
            provider: slot.provider,
            model: slot.model,
            system: BOUND_SYSTEM.into(),
            tools: Value::Null,
            opts: RequestOptions::default(),
            profile: None,
        });
        assert_eq!(publisher.prompt.load().system, BOUND_SYSTEM);
        let main = publisher.main().load_full().unwrap();
        assert_eq!(main.system, BOUND_SYSTEM);
        assert_eq!(main.cache_key, Some(cache_key));
    }
}
