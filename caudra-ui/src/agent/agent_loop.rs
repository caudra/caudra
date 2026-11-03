use std::path::PathBuf;
use std::sync::Arc;

use crate::app::background_delivery::DeliveryFence;
use crate::app::file_revert::RecorderSlot;
use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_agent::agent;
use caudra_agent::agent::cache_warming::{CacheWarmer, WarmStop, WarmerContext, WarmerRef};
use caudra_agent::agent::task_runner::{HostExtras, ModelResolver, WorkflowHostContext};
use caudra_agent::agent::{ActiveContext, StandingState};
use caudra_agent::automation::handle::AutomationHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::code::CodeSession;
use caudra_agent::code::render::RenderHost;
use caudra_agent::context::{
    BuiltinToolsInput, ContextCapture, ContextInventory, ContextMcpInventory, ContextPublisher,
    ContextReadiness, ContextSnapshot,
};
use caudra_agent::learning::runner::Spend;
use caudra_agent::learning::{Learner, LearnerDeps, LearnerHandle};
use caudra_agent::mcp::elicitor::QuestionForms;
use caudra_agent::mcp::{McpHandle, McpSession};
use caudra_agent::memory::compactor::Pump;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::ResolvedSlots;
use caudra_agent::prompt::profile::{
    BUILTIN_PROFILE_NAME, PromptProfileCatalog, SystemPromptProfile, TaskProfileBindings,
};
use caudra_agent::remote_project_context::RemoteProjectContext;
use caudra_agent::secrets::SecretVaults;
use caudra_agent::session::EnvelopeSender;
use caudra_agent::session::LiveSettings;
use caudra_agent::session::turn::{
    BoundPrefix, RunKind, SessionCwd, ToolSurface, TurnAssembler, TurnSession, TurnWiring,
    is_automatic_input, is_peer_wake, run_inputs, spawn_mcp_oauth,
};
use caudra_agent::template::{self, Vars};
use caudra_agent::tools::{
    FileReadTracker, PathLocks, TASK_TOOL_NAME, ToolAudience, ToolDefinitions, ToolFilter,
    ToolRegistry,
};
use caudra_agent::types::{CompactOutcome, LEARNING_EVENT_RUN_ID, MEMORY_EVENT_RUN_ID, TodoItem};
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentConfig, AgentEvent, AgentInput, AgentMode, AgentParams, AnswerBroker,
    BackgroundReminderContext, CancelMap, CancelToken, CancelTrigger, ConversationControl,
    DoneReason, EventSender, GoalHandle, History, InterruptSource, SessionMailbox, SharedHistory,
    SubagentHistoryStore, ToolOutputLines,
};
use caudra_config::{ModelPolicy, ProfileToolPolicy};
use caudra_lua::EventHandle;
use caudra_providers::{
    AgentError, Billing, CacheKey, HistoryItem, Model, RequestOptions, ThinkingConfig,
};
use caudra_storage::id::SessionRef;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_workspace::WorkspaceSession;
use tracing::{error, warn};

use super::cancel_map::RunCancelMap;
use super::shared_queue::{QueueItem, QueueReceiver};
use super::workflow::SharedMode;
use super::{BtwPrompt, ModelSlot, SharedBtwPrompt};

const TASK_CONTEXT_UNAVAILABLE: &str = "Remote project context unavailable for task continuation";

pub(crate) struct ToolsPreviewSource {
    pub(crate) registry: Arc<ToolRegistry>,
    config: AgentConfig,
    profile_name: Arc<str>,
    profile: Arc<ProfileToolPolicy>,
    profiles: Arc<PromptProfileCatalog>,
    model_policy: Arc<ModelPolicy>,
    workflows_available: bool,
    background_available: bool,
    pub(crate) mcp: Option<McpSession>,
}

impl ToolsPreviewSource {
    pub(crate) fn profile_name(&self) -> &str {
        &self.profile_name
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
            workflows_available: self.workflows_available,
            background_available: self.background_available,
        }
        .definitions(model, vars, mode, session_plan, bindings)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn snapshot(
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
            &template::env_vars().set("{cwd}", cwd),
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

pub(super) struct AgentLoop {
    assembler: TurnAssembler,
    /// Summarizes the session memory's store while the loop lives. `None`
    /// when summaries are off or there is no memory.
    memory_pump: Option<Pump>,
    /// Continual learning for the session's project. `None` when learning is
    /// off, the session is not stored, or it works in a remote workspace.
    learner: Option<Learner>,
    /// What `/learn` asks for a run through, swapped with the learner.
    learner_handle: Arc<ArcSwapOption<LearnerHandle>>,
    code: CodeSession,
    history: History,
    history_restore_error: Option<String>,
    btw_prompt: SharedBtwPrompt,
    cancel_map: Arc<RunCancelMap>,
    control: ConversationControl,
    init_cancel: CancelToken,
    min_run_id: u64,
    agent_tx: EnvelopeSender,
    answer_rx: Arc<AnswerBroker>,
    queue: Arc<QueueReceiver>,
    goal: GoalHandle,
    delivery_fence: Arc<DeliveryFence>,
    /// Read when each run starts, so a run records for the session and
    /// workspace bound at that moment.
    change_recorder: RecorderSlot,
    /// Shared by every run, so idle warming outlives the run that armed it.
    /// Dropped with the loop, which a revert, a clear or a session switch
    /// replaces, ending its episode.
    cache_warmer: CacheWarmer,
}

impl AgentLoop {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        registry: Arc<ToolRegistry>,
        model_slot: Arc<ArcSwap<ModelSlot>>,
        effective_model_slot: Arc<ArcSwap<ModelSlot>>,
        config: AgentConfig,
        settings: LiveSettings,
        tool_output_lines: ToolOutputLines,
        tool_output_store: Option<Arc<ToolOutputStore>>,
        initial_history: Vec<HistoryItem>,
        archived_history: Vec<HistoryItem>,
        todos: Option<Vec<TodoItem>>,
        shared_history: SharedHistory,
        btw_prompt: SharedBtwPrompt,
        context_publisher: ContextPublisher,
        mcp_handle: Option<McpHandle>,
        permissions: Arc<PermissionManager>,
        agent_tx: impl Into<EnvelopeSender>,
        answer_rx: Arc<AnswerBroker>,
        queue: Arc<QueueReceiver>,
        cancel_map: Arc<RunCancelMap>,
        control: ConversationControl,
        init_cancel: CancelToken,
        session_id: Option<SessionRef>,
        mailbox: Option<SessionMailbox>,
        timeouts: caudra_providers::Timeouts,
        lua_handle: EventHandle,
        subagent_cancels: Arc<CancelMap<String>>,
        subagent_history: SubagentHistoryStore,
        model_policy: Arc<ModelPolicy>,
        goal: GoalHandle,
        system_prompt_profile: Option<Arc<SystemPromptProfile>>,
        prompt_profiles: Arc<PromptProfileCatalog>,
        workflow: Option<WorkflowHandle>,
        background: Option<BackgroundTasks>,
        delivery_fence: Arc<DeliveryFence>,
        mode: SharedMode,
        path_locks: Arc<PathLocks>,
        change_recorder: RecorderSlot,
        workspace_session: Option<WorkspaceSession>,
        remote_project_context: Option<Arc<RemoteProjectContext>>,
        host_cwd: Option<PathBuf>,
        local_documents: Option<Arc<LocalDocumentStore>>,
    ) -> Self {
        let restored_history = History::restored(initial_history);
        let initial_messages = restored_history
            .as_ref()
            .map(|history| history.as_slice())
            .unwrap_or_default();
        let code = CodeSession::new(initial_messages);
        let mcp = mcp_handle.map(|handle| {
            McpSession::new(handle)
                .with_disabled_tools(&config.disabled_tools)
                .with_elicitors(Some(Arc::new(QuestionForms)))
        });
        let rewrite_generation = shared_history.load().rewrite_generation;
        let (history, history_restore_error) = match restored_history {
            Ok(history) => (
                history
                    .with_rewrite_generation(rewrite_generation)
                    .with_mirror(shared_history)
                    .with_archived(archived_history)
                    .with_todos(todos),
                None,
            ),
            Err(error) => (History::default(), Some(error.to_string())),
        };
        let cache_warmer = CacheWarmer::new(
            config.cache_warming,
            WarmerContext {
                session_id: session_id
                    .as_ref()
                    .map(|id| id.id().to_string())
                    .unwrap_or_default(),
                subagent: None,
                cwd: template::env_vars().apply("{cwd}").into_owned(),
            },
        );
        let secrets = session_id
            .as_ref()
            .zip(tool_output_store.as_ref())
            .map(|(session, outputs)| SecretVaults::for_session(outputs.state_dir(), session.id()));
        let profile_name: Arc<str> = Arc::from(
            system_prompt_profile
                .as_deref()
                .map_or(BUILTIN_PROFILE_NAME, SystemPromptProfile::name),
        );
        let initial = effective_model_slot.load_full();
        let base = AgentParams {
            provider: Arc::clone(&initial.provider),
            model: initial.model.clone(),
            chat_provider: Arc::clone(&initial.provider),
            chat_model: initial.model.clone(),
            tool_ceiling: ToolFilter::ceiling_from_config(&config, &[]),
            profile_tool_policy: Arc::new(
                system_prompt_profile
                    .as_ref()
                    .map(|profile| profile.tools().clone())
                    .unwrap_or_default(),
            ),
            config,
            tool_output_lines,
            tool_output_store,
            permissions,
            cache_key: session_id.as_ref().map(CacheKey::session),
            session_id,
            secrets,
            workspace_session,
            remote_project_context,
            host_cwd,
            local_documents,
            task_environment: template::env_vars(),
            root_tool_use_id: None,
            mailbox,
            context_publisher: Some(context_publisher),
            timeouts,
            file_tracker: FileReadTracker::fresh(),
            path_locks,
            changes: change_recorder.load_full().as_deref().cloned(),
            prompt_slots: Arc::default(),
            prompt_profiles,
            default_task_prompt_profile_name: Arc::clone(&profile_name),
            active_prompt_profile_name: Some(profile_name),
            subagent_cancels,
            subagent_history,
            registry,
            audience: ToolAudience::MAIN,
            tool_filter: ToolFilter::All,
            model_policy,
            workflow: workflow.clone(),
            background,
            jobs: None,
            task_id: None,
        };
        let prefix_btw = Arc::clone(&btw_prompt);
        let assembler = TurnAssembler::new(TurnSession {
            base,
            cwd: SessionCwd::Follow,
            profile: system_prompt_profile,
            mcp,
            elicitors: Some(Arc::new(QuestionForms)),
            slots: Arc::new(lua_handle),
            settings,
            model_slot,
            effective_model_slot,
            mode,
            excluded_tools: Vec::new(),
            system_override: None,
            append_system: None,
            local_tools: Arc::default(),
            main_prefix: None,
            workflows_available: workflow.is_some(),
            prefix_hook: Some(Arc::new(move |prefix: BoundPrefix| {
                prefix_btw.store(Arc::new(BtwPrompt {
                    provider: prefix.provider,
                    model: prefix.model,
                    system: prefix.system,
                    tools: prefix.tools,
                    opts: prefix.opts,
                    profile: prefix.profile,
                }));
            })),
        });
        Self {
            assembler,
            memory_pump: None,
            learner: None,
            learner_handle: Arc::default(),
            code,
            history,
            history_restore_error,
            btw_prompt,
            cancel_map,
            control,
            init_cancel,
            min_run_id: 0,
            agent_tx: agent_tx.into(),
            answer_rx,
            queue,
            goal,
            delivery_fence,
            change_recorder,
            cache_warmer,
        }
    }

    pub(super) async fn run(mut self) {
        let _render_host = self
            .assembler
            .base()
            .session_id
            .as_ref()
            .map(|session| RenderHost::new(session.id(), || true));
        if let Some(error) = self.history_restore_error.take() {
            error!(%error, "failed to restore history");
            let _ = EventSender::new(self.agent_tx, self.min_run_id).send(AgentEvent::Error {
                message: format!("Failed to restore history: {error}"),
            });
            return;
        }
        if !self.initialize().await {
            return;
        }

        let mut drain_run_id = None;
        while let Ok(()) = self.queue.recv_notify().await {
            self.adopt_pending().await;
            let mut last_run_id = None;
            let mut paused = false;
            loop {
                let mut claimed = self.queue.claim_idle(self.min_run_id);
                if claimed.is_empty() {
                    break;
                }
                self.queue.hold_next_turn();
                let Some((_, last)) = claimed.last() else {
                    continue;
                };
                last_run_id = Some(last.run_id());
                if claimed.len() == 1 {
                    let Some((id, entry)) = claimed.pop() else {
                        continue;
                    };
                    paused = !self.process_entry(id, entry).await;
                } else {
                    paused = !self.process_batch(claimed).await;
                }
                if paused {
                    break;
                }
            }
            if last_run_id.is_some() {
                drain_run_id = last_run_id;
            }
            if let Some(run_id) = drain_run_id {
                let event_tx = EventSender::new(self.agent_tx.clone(), run_id);
                if self
                    .queue
                    .publish_if_empty(|| event_tx.try_send(AgentEvent::QueueDrained))
                {
                    drain_run_id = None;
                }
            }
            if paused {
                continue;
            }
        }
    }

    async fn process_entry(&mut self, id: caudra_agent::QueueItemId, entry: QueueItem) -> bool {
        let run_id = entry.run_id();
        let event_tx = EventSender::new(self.agent_tx.clone(), run_id);

        let result = match entry {
            QueueItem::Message {
                text,
                input,
                displayed,
                ..
            } => {
                if !displayed {
                    let _ = event_tx.send(AgentEvent::QueueItemConsumed {
                        id,
                        message_id: input.message_id,
                        text,
                        images: input.images.clone(),
                    });
                }
                self.do_agent_run(*input, event_tx, run_id).await
            }
            QueueItem::Compact { message_id, .. } => {
                if let Some(message_id) = message_id {
                    event_tx.try_send(AgentEvent::QueueCompactStarted { id, message_id });
                    let (trigger, cancel) = CancelToken::new();
                    self.set_cancel_trigger(run_id, trigger);
                    let result = cancel
                        .race(Box::pin(self.do_compact(&event_tx)))
                        .await
                        .unwrap_or(Err(AgentError::Cancelled));
                    self.clear_cancel_trigger(run_id);
                    event_tx.try_send(AgentEvent::QueueCompactFinished {
                        id,
                        message_id,
                        outcome: CompactOutcome::of(&result),
                    });
                    result
                } else {
                    self.do_compact(&event_tx).await
                }
            }
        };
        let proceed = self.queue.finish_run(run_id, result.is_err());
        if let Err(error) = result {
            self.emit_error(run_id, error);
        }
        proceed
    }

    async fn process_batch(
        &mut self,
        entries: Vec<(caudra_agent::QueueItemId, QueueItem)>,
    ) -> bool {
        let Some(run_id) = entries.last().map(|(_, entry)| entry.run_id()) else {
            return true;
        };
        let event_tx = EventSender::new(self.agent_tx.clone(), run_id);
        let initial = entries.iter().any(|(_, entry)| {
            matches!(
                entry,
                QueueItem::Message {
                    admission: caudra_agent::PromptAdmission::Interrupt,
                    ..
                }
            )
        });
        let mut consumed = Vec::with_capacity(entries.len());
        let mut inputs = Vec::with_capacity(entries.len());
        for (id, entry) in entries {
            let QueueItem::Message {
                text,
                input,
                displayed: false,
                ..
            } = entry
            else {
                continue;
            };
            consumed.push(caudra_agent::QueueConsumedItem {
                id,
                message_id: input.message_id,
                text,
                images: input.images.clone(),
            });
            inputs.push(*input);
        }
        if inputs.is_empty() {
            self.queue.finish_run(run_id, false);
            return true;
        }
        let _ = event_tx.send(AgentEvent::QueueBatchConsumed { items: consumed });
        let result = self.do_agent_batch(inputs, event_tx, run_id, initial).await;
        let proceed = self.queue.finish_run(run_id, result.is_err());
        if let Err(error) = result {
            self.emit_error(run_id, error);
        }
        proceed
    }

    async fn initialize(&mut self) -> bool {
        if let Err(error) = self.assembler.initialize(&mut self.history).await {
            self.emit_error(self.min_run_id, error);
            return false;
        }
        self.restart_memory_pump();
        self.restart_learner();
        if self.init_cancel.is_cancelled() {
            return false;
        }
        // The queue is drained right after this, and a prompt typed during
        // startup must still carry the MCP tools.
        if !self.assembler.mcp_ready(&self.init_cancel).await {
            return false;
        }
        if let Some(mcp) = self.assembler.mcp() {
            spawn_mcp_oauth(mcp);
        }
        // Built once MCP has settled, so a `/btw` fired before the first prompt
        // carries the same tools the live request will.
        self.assembler.prime();
        let slot = self.assembler.effective_model_slot().load_full();
        self.publish_btw_prompt(
            &slot,
            self.assembler.context_system(),
            RequestOptions::default(),
        );
        self.publish_prepared_context(&slot);
        !self.init_cancel.is_cancelled()
    }

    async fn do_compact(&mut self, event_tx: &EventSender) -> Result<(), AgentError> {
        self.cache_warmer.stop(WarmStop::PrefixChanged);
        self.assembler.adopt_settings();
        let slot = self.assembler.model_slot().load_full();
        let effective_slot = self.assembler.effective_model_slot().load_full();
        let base = self.assembler.base();
        let (provider, model) = agent::resolve_compaction_model(
            &slot.provider,
            &slot.model,
            base.timeouts,
            &base.model_policy,
        )?;
        let extractor = agent::resolve_extractor(
            &base.config,
            &slot.provider,
            &slot.model,
            base.timeouts,
            &base.model_policy,
        )
        .await;
        let retention = agent::Retention::new(&base.permissions, &self.goal, &self.history);
        event_tx.send(AgentEvent::Compacting)?;
        let mut prepared = agent::prepare_compaction(
            &*provider,
            &model,
            &self.history,
            event_tx,
            &base.config,
            extractor.as_ref(),
            retention,
            &CancelToken::none(),
            &self.control.retry_now,
        )
        .await?;
        let spend = prepared.spend;
        let cost = model.billed_cost(&spend.usage, false);
        self.goal
            .record_external_usage(spend.usage, cost, model.billing);
        self.record_autopilot_spend(event_tx, cost, model.billing);
        if let Some(extraction) = spend.extraction {
            self.goal
                .record_external_usage(extraction.usage, extraction.cost, extraction.billing);
            self.record_autopilot_spend(event_tx, extraction.cost, extraction.billing);
        }
        prepared.validate()?;
        self.assembler.adopt_settings();
        let listed = if self.assembler.base().config.task_model_choice {
            agent::favorite_models(&self.assembler.base().model_policy).await
        } else {
            None
        };
        let system = self.assembler.context_system().to_owned();
        let tools = self.assembler.tools().clone();
        let tool_filter = self.assembler.effective_tool_filter();
        let mode = self.assembler.mode();
        let plan = self.assembler.plan().cloned();
        let options = self.assembler.context_options().clone();
        let refreshed = self
            .assembler
            .refresher(slot.model.clone())
            .refresh(
                &prepared.history,
                ActiveContext {
                    provider: &effective_slot.provider,
                    model: &effective_slot.model,
                    system: &system,
                    tools: &tools,
                    tool_filter: &tool_filter,
                    mode: &mode,
                    plan: plan.as_ref(),
                    options: &options,
                },
            )
            .await?;
        let base = self.assembler.base();
        let mcp = self.assembler.mcp().cloned().map(|mcp| {
            if refreshed.tool_filter.is_read_only() {
                mcp.narrowed(&ToolFilter::ReadOnly(Box::new(ToolFilter::All)))
            } else {
                mcp
            }
        });
        let reminders = StandingState {
            environment: refreshed.environment.as_deref(),
            instructions: refreshed.instructions.as_deref(),
            memory: refreshed.memory.as_deref(),
            configuration: refreshed.configuration.as_deref(),
            mode_notice: None,
            mode: &mode,
            autopilot: base
                .permissions
                .autopilot()
                .map(|handle| handle.is_engaged()),
            favorites: base.config.task_model_choice
                && refreshed.tool_filter.matches(TASK_TOOL_NAME),
            model_policy: &base.model_policy,
            mcp: mcp.as_ref(),
            decisions: base.permissions.decisions().is_some(),
            tools: &refreshed.tool_filter,
        }
        .collect_with_favorites(prepared.history.as_slice(), listed);
        prepared.refresh_reminders(reminders);
        let automation = base
            .session_id
            .as_ref()
            .and_then(|session| AutomationHandle::lookup(session.id()));
        prepared.finish(
            &mut self.history,
            event_tx,
            &base.config,
            BackgroundReminderContext {
                background: base.background.as_ref(),
                jobs: None,
                workflow: base.workflow.as_ref(),
                automation: automation.as_ref(),
            },
        )?;
        agent::append_post_compaction_instructions(&mut self.history, event_tx, &base.config)?;
        self.restart_memory_pump();
        self.publish_btw_prompt(
            &effective_slot,
            self.assembler.context_system(),
            self.assembler.context_options().clone(),
        );
        self.publish_prepared_context(&effective_slot);
        event_tx.send(AgentEvent::Done {
            usage: spend.usage,
            num_turns: 1,
            reason: DoneReason::EndTurn,
        })?;
        Ok(())
    }

    /// Spend outside the agent's own turns, which an engaged autopilot counts
    /// as the goal does. A limit it reaches ends autopilot as the agent's own
    /// spend would.
    fn record_autopilot_spend(&self, event_tx: &EventSender, cost: Option<f64>, billing: Billing) {
        if let Some(ended) = self
            .assembler
            .base()
            .permissions
            .autopilot()
            .and_then(|autopilot| autopilot.record_spend(cost, billing, &autopilot.limits()))
        {
            event_tx.try_send(ended);
        }
    }

    async fn do_agent_run(
        &mut self,
        input: AgentInput,
        event_tx: EventSender,
        run_id: u64,
    ) -> Result<(), AgentError> {
        self.do_agent_inputs(vec![input], event_tx, run_id, false)
            .await
    }

    async fn do_agent_batch(
        &mut self,
        inputs: Vec<AgentInput>,
        event_tx: EventSender,
        run_id: u64,
        initial: bool,
    ) -> Result<(), AgentError> {
        self.do_agent_inputs(inputs, event_tx, run_id, initial)
            .await
    }

    async fn do_agent_inputs(
        &mut self,
        mut inputs: Vec<AgentInput>,
        event_tx: EventSender,
        run_id: u64,
        initial_batch: bool,
    ) -> Result<(), AgentError> {
        let automatic = inputs.iter().all(is_automatic_input);
        let kind = if is_peer_wake(&inputs) {
            RunKind::PeerWake
        } else if initial_batch {
            RunKind::Initial
        } else {
            RunKind::Queued
        };
        let Some(mode) = inputs.last().map(|input| input.mode.clone()) else {
            return Ok(());
        };
        let delivery_fence = Arc::clone(&self.delivery_fence);
        let _parent = delivery_fence.enter().await;
        if let Some(message) = delivery_fence.admission_error() {
            return Err(AgentError::Tool {
                tool: "session_stop".into(),
                message: message.into(),
            });
        }
        if !automatic && let Some(background) = &self.assembler.base().background {
            background.rearm();
        }
        self.assembler.adopt_settings();
        let route = self.assembler.route(&mode, automatic).await?;
        let turn = self
            .assembler
            .prepare(&self.history, &mut inputs, route)
            .await?;
        if turn.relocated {
            self.restart_memory_pump();
            self.restart_learner();
        }
        self.publish_btw_prompt(&turn.route.effective, &turn.system, turn.options.clone());
        let (trigger, cancel) = CancelToken::new();
        self.set_cancel_trigger(run_id, trigger);
        let model_slot = Arc::clone(self.assembler.model_slot());
        let selected_spec = turn.route.selected.model.spec();
        self.cache_warmer.set_guard(Arc::new(move || {
            model_slot.load().model.spec() == selected_spec
        }));

        if let Some(learner) = &self.learner {
            learner.hold();
        }
        self.assembler.base_mut().changes = self.change_recorder.load_full().as_deref().cloned();
        // A pick made after the last run settled is already in the slots this
        // run starts from, and must not override one made since.
        drop(self.control.live.take_pending());
        let wiring = TurnWiring {
            event_tx,
            answers: Some(Arc::clone(&self.answer_rx)),
            interrupts: Some(Arc::clone(&self.queue) as Arc<dyn InterruptSource>),
            cancel,
            goal: self.goal.clone(),
            code: self.code.clone(),
            cache_warmer: self.cache_warmer.clone(),
            autopilot: self.assembler.base().permissions.autopilot(),
            retry_now: Some(self.control.retry_now.clone()),
            live: Some(self.control.live.clone()),
            peer_checkpoint: true,
        };
        let mut agent = self.assembler.build_agent(&mut self.history, turn, wiring);
        let result = run_inputs(&mut agent, inputs, kind).await;
        drop(agent);
        self.assembler.finish_turn();
        self.restart_memory_pump();
        if let Some(pump) = &self.memory_pump {
            pump.nudge();
        }
        if let Some(learner) = &self.learner {
            learner.nudge();
        }

        self.clear_cancel_trigger(run_id);

        if matches!(result, Ok(DoneReason::Cancelled)) {
            self.min_run_id = run_id + 1;
        }

        result.map(|_| ())
    }

    /// Puts a settled session's selection in force without a turn, so the
    /// status bar, `/context`, `/btw` and tasks stop describing the old one.
    async fn adopt(&mut self, input: AgentInput) -> Result<(), AgentError> {
        if self.delivery_fence.admission_error().is_some() {
            return Ok(());
        }
        let slot = self.assembler.adopt_selection(&input).await?;
        self.publish_btw_prompt(
            &slot,
            self.assembler.context_system(),
            self.assembler.context_options().clone(),
        );
        self.publish_prepared_context(&slot);
        self.queue.set_execution_mode(input.mode);
        Ok(())
    }

    async fn adopt_pending(&mut self) {
        let Some(input) = self.queue.claim_adoption() else {
            return;
        };
        let planning = input.mode.is_planning();
        if let Err(error) = self.adopt(input).await {
            warn!(
                %error,
                planning,
                model = %self.assembler.model_slot().load().model.spec(),
                "failed to adopt the settled selection"
            );
        }
        self.queue.finish_adoption();
    }

    pub(super) fn task_host(&self) -> Result<WorkflowHostContext, String> {
        let base = self.assembler.base();
        let mut params = self.assembler.agent_params(
            &self.assembler.effective_model_slot().load(),
            &self.assembler.model_slot().load(),
            smol::block_on(self.assembler.prompt_slots()),
            ToolFilter::ceiling_from_config(&base.config, self.assembler.excluded_tools()),
        );
        if let Some(workspace) = &base.workspace_session {
            let cwd = smol::block_on(caudra_agent::workspace_logical_cwd(workspace))?;
            params.task_environment = params.task_environment.set("{cwd}", cwd);
        }
        let loaded_instructions = match &base.remote_project_context {
            Some(context) => {
                agent::load_remote_instructions(context, base.host_cwd.as_deref()).loaded
            }
            None if base.workspace_session.is_some() => {
                return Err(TASK_CONTEXT_UNAVAILABLE.into());
            }
            None => agent::load_instructions(&params.task_environment.apply("{cwd}")).loaded,
        };
        Ok(WorkflowHostContext::from_agent_params(
            &params,
            HostExtras {
                mcp: self.assembler.mcp().cloned(),
                loaded_instructions,
                answers: Some(Arc::clone(&self.answer_rx)),
            },
            Arc::new({
                let model_slot = Arc::clone(self.assembler.effective_model_slot());
                move || {
                    let slot = model_slot.load();
                    (Arc::clone(&slot.provider), Arc::new(slot.model.clone()))
                }
            }),
            Arc::new({
                let mode = self.assembler.shared_mode();
                move || AgentMode::clone(&mode.load())
            }),
            Arc::clone(&base.subagent_cancels),
        ))
    }

    pub(super) fn learner_handle(&self) -> Arc<ArcSwapOption<LearnerHandle>> {
        Arc::clone(&self.learner_handle)
    }

    pub(super) fn cache_warmer(&self) -> WarmerRef {
        self.cache_warmer.downgrade()
    }

    pub(super) fn tools_preview_source(&self) -> ToolsPreviewSource {
        let base = self.assembler.base();
        ToolsPreviewSource {
            registry: Arc::clone(&base.registry),
            config: base.config.clone(),
            profile_name: Arc::from(self.assembler.profile_name()),
            profile: Arc::new(self.assembler.profile_tool_policy()),
            profiles: Arc::clone(&base.prompt_profiles),
            model_policy: Arc::clone(&base.model_policy),
            workflows_available: self.assembler.workflows_available(),
            background_available: base.background.is_some(),
            mcp: self.assembler.mcp().cloned(),
        }
    }

    /// One pump per memory: a change of directory that kept the memory keeps
    /// its pump, and one that changed it replaces the pump.
    fn restart_memory_pump(&mut self) {
        let base = self.assembler.base();
        let store = self
            .assembler
            .memory_store()
            .filter(|_| base.config.summarize_memory);
        if let (Some(pump), Some(store)) = (&self.memory_pump, store)
            && Arc::ptr_eq(pump.store(), store)
        {
            return;
        }
        let chat: ModelResolver = Arc::new({
            let model_slot = Arc::clone(self.assembler.model_slot());
            move || {
                let slot = model_slot.load();
                (Arc::clone(&slot.provider), Arc::new(slot.model.clone()))
            }
        });
        self.memory_pump = store.map(|store| {
            Pump::start(
                Arc::clone(store),
                chat,
                Arc::clone(&base.model_policy),
                base.timeouts,
                EventSender::new(self.agent_tx.clone(), MEMORY_EVENT_RUN_ID),
                None,
            )
        });
    }

    /// One learner per project directory: a change of directory replaces it,
    /// and drops a run in flight, which then advances nothing.
    fn restart_learner(&mut self) {
        self.learner = None;
        self.learner_handle.store(None);
        let base = self.assembler.base();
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
        let host = match self.task_host() {
            Ok(host) => host,
            Err(error) => {
                warn!(%error, "continual learning unavailable without a task host");
                return;
            }
        };
        let learner = Learner::start(LearnerDeps {
            state,
            cwd: PathBuf::from(self.assembler.cwd()),
            config_dir: caudra_storage::paths::config_dir().ok(),
            host,
            memory: self.assembler.memory_store().cloned(),
            targets: base.config.learning_targets.clone(),
            spend: Spend {
                events: EventSender::new(self.agent_tx.clone(), LEARNING_EVENT_RUN_ID),
                ledger: None,
            },
        });
        self.learner_handle.store(Some(Arc::new(learner.handle())));
        self.learner = Some(learner);
    }

    /// Captures the prefix of the live request as it was built, never a
    /// rebuild of it: the route, system text, and tool array are the ones the
    /// run bound, so a `/btw` continues the same cached prefix and agrees with
    /// the environment reminder the transcript already carries for that model.
    /// The tools are the ones the run sends, after it drops what it cannot
    /// use, not the array it was handed.
    fn publish_btw_prompt(&self, slot: &ModelSlot, system: &str, opts: RequestOptions) {
        let mut tools = self.assembler.tools().clone();
        self.assembler
            .agent_params(slot, slot, ResolvedSlots::default(), ToolFilter::All)
            .request_tools(&mut tools);
        self.btw_prompt.store(Arc::new(BtwPrompt {
            provider: Arc::clone(&slot.provider),
            model: slot.model.clone(),
            system: system.to_owned(),
            tools,
            opts,
            profile: self.assembler.bound_profile().cloned(),
        }));
    }

    fn publish_prepared_context(&self, slot: &ModelSlot) {
        self.assembler.publish_prepared_context(&self.history, slot);
    }

    fn set_cancel_trigger(&self, run_id: u64, trigger: CancelTrigger) {
        // One trigger per run, and `clear_cancel_trigger` drops the whole
        // key, so the slot is not worth carrying around.
        let _ = self.cancel_map.insert(run_id, trigger);
    }

    fn clear_cancel_trigger(&self, run_id: u64) {
        self.cancel_map.remove(&run_id);
    }

    fn emit_error(&self, run_id: u64, error: AgentError) {
        error!(error = %error, "agent error");
        let event_tx = EventSender::new(self.agent_tx.clone(), run_id);
        let _ = event_tx.send(AgentEvent::Error {
            message: error.user_message(),
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;
    use std::slice::from_ref;

    use caudra_agent::McpPromptRef;
    use caudra_agent::context::{ContextBuiltinState, ContextMcpStatus};
    use caudra_agent::mcp::stub_session;
    use caudra_agent::tools::native::{self, plan};
    use caudra_agent::tools::profile_policy::{
        MODE_DISABLED, PLAN_REQUIRED, PROFILE_DISABLED, PROFILE_LOADING,
    };
    use caudra_agent::tools::report::REASON_CONFIG;
    use caudra_agent::tools::{AUTOMATION_TOOL_NAME, CODE_TOOL_NAME};
    use caudra_agent::tools::{ToolEffect, ToolSource};
    use caudra_config::ProfileToolExposure;
    use caudra_config::{Feature, FeatureFlags};
    use caudra_providers::Message;
    use caudra_workspace::PlanRef;
    use serde_json::json;
    use test_case::test_case;

    use caudra_agent::session::turn::{model_purpose, refreshed_environment, session_tool_filter};
    use caudra_agent::tools::DescriptionContext;
    use caudra_providers::ModelPurpose;

    use super::*;

    const PLAN_PATH: &str = ".caudra/plans/test.md";
    const USER_MESSAGE: &str = "explicit submission";
    const AUTOMATIC_REPORT: &str = "background result";
    const MCP_PROMPT: &str = "test/prompt";
    const PREVIEW_CWD: &str = "/preview-project";
    const PREVIEW_MODEL: &str = "anthropic/claude-sonnet-4-6";
    const PREVIEW_OWNER: &str = "caudra";
    const PREVIEW_CONTRACT: &str = "preview-test";
    const PREVIEW_MCP_TOOL: &str = "preview.lookup";
    const PREVIEW_MCP_DESCRIPTION: &str = "Look up preview data";
    const PREVIEW_PLAN_REF: &str = "plan-preview";
    const OLD_DATE: &str = "2025-01-01";
    const CURRENT_DATE: &str = "2026-10-26";
    const REMOTE_PLATFORM: &str = "remote-platform";
    const LOCAL_PLATFORM: &str = "local-platform";
    const LOCAL_CWD: &str = "/host-project";

    #[test_case(false, LOCAL_CWD, LOCAL_PLATFORM; "local_environment")]
    #[test_case(true, PREVIEW_CWD, REMOTE_PLATFORM; "remote_identity_is_preserved")]
    fn compaction_refreshes_date_without_replacing_remote_identity(
        remote: bool,
        cwd: &str,
        platform: &str,
    ) {
        let previous = Vars::new()
            .set("{cwd}", PREVIEW_CWD)
            .set("{platform}", REMOTE_PLATFORM)
            .set("{date}", OLD_DATE);
        let current = Vars::new()
            .set("{cwd}", LOCAL_CWD)
            .set("{platform}", LOCAL_PLATFORM)
            .set("{date}", CURRENT_DATE);
        let refreshed = refreshed_environment(&previous, current, SessionCwd::Follow, remote);
        assert_eq!(refreshed.apply("{cwd}"), cwd);
        assert_eq!(refreshed.apply("{platform}"), platform);
        assert_eq!(refreshed.apply("{date}"), CURRENT_DATE);
    }

    pub(crate) fn tools_preview_source(
        config: AgentConfig,
        policy: ProfileToolPolicy,
    ) -> ToolsPreviewSource {
        let registry = Arc::new(ToolRegistry::new());
        registry
            .register_audited(
                Arc::new(plan::PlanTool),
                ToolSource::Native {
                    owner: PREVIEW_OWNER.into(),
                    contract: PREVIEW_CONTRACT.into(),
                    trusted: true,
                },
                ToolEffect::Mutating,
            )
            .unwrap();
        ToolsPreviewSource {
            registry,
            config,
            profile_name: BUILTIN_PROFILE_NAME.into(),
            profile: Arc::new(policy),
            profiles: Arc::new(PromptProfileCatalog::default()),
            model_policy: Arc::new(ModelPolicy::default()),
            workflows_available: false,
            background_available: false,
            mcp: None,
        }
    }

    #[test_case(ProfileToolExposure::Eager, ContextBuiltinState::Declared; "eager")]
    #[test_case(ProfileToolExposure::Disabled, ContextBuiltinState::Disabled; "disabled")]
    fn tools_preview_uses_execution_policy_and_accounting(
        exposure: ProfileToolExposure,
        expected: ContextBuiltinState,
    ) {
        let mut policy = ProfileToolPolicy::default();
        policy.overrides.insert(plan::NAME.into(), exposure);
        let source = tools_preview_source(AgentConfig::default(), policy);
        let model = Model::from_spec(PREVIEW_MODEL).unwrap();
        for mode in [
            AgentMode::Plan(PLAN_PATH.into()),
            AgentMode::RemotePlan(PlanRef::new(PREVIEW_PLAN_REF).unwrap()),
            AgentMode::Build,
        ] {
            let snapshot = source.snapshot(
                &model,
                &model,
                &ThinkingConfig::Off,
                &mode,
                true,
                PREVIEW_CWD,
            );
            assert_eq!(snapshot.mode, mode);
            assert_eq!(snapshot.audience, ToolAudience::MAIN);
            assert_eq!(snapshot.inventory.builtins.tools.len(), 1);
            let plan = &snapshot.inventory.builtins.tools[0];
            assert_eq!(plan.state, expected);
            assert_eq!(
                snapshot.inventory.builtins.request_tokens(),
                snapshot.usage.system_tools
            );
            assert_eq!(snapshot.usage.messages, 0);
            assert_eq!(snapshot.measured, None);
            if exposure == ProfileToolExposure::Disabled {
                assert_eq!(plan.reason, Some(PROFILE_DISABLED));
                assert_eq!(plan.tokens, 0);
            } else {
                assert!(plan.tokens > 0);
            }
        }
    }

    #[test_case(AgentMode::Build, false, PLAN_REQUIRED; "unbound_build")]
    #[test_case(AgentMode::ReadOnly, false, PLAN_REQUIRED; "missing_target")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), true, REASON_CONFIG; "globally_disabled")]
    fn tools_preview_cannot_enable_ineligible_plan(mode: AgentMode, disabled: bool, reason: &str) {
        let config = AgentConfig {
            disabled_tools: disabled
                .then(|| plan::NAME.to_owned())
                .into_iter()
                .collect(),
            ..AgentConfig::default()
        };
        let policy = serde_json::from_value(json!({"overrides":{"plan":"eager"}})).unwrap();
        let source = tools_preview_source(config, policy);
        let model = Model::from_spec(PREVIEW_MODEL).unwrap();
        let snapshot = source.snapshot(
            &model,
            &model,
            &ThinkingConfig::Off,
            &mode,
            mode.has_session_plan(None),
            PREVIEW_CWD,
        );
        assert_eq!(
            snapshot.inventory.builtins.tools[0].state,
            ContextBuiltinState::Disabled
        );
        assert_eq!(snapshot.inventory.builtins.tools[0].reason, Some(reason));
        assert_eq!(snapshot.inventory.builtins.tools[0].tokens, 0);
        assert_eq!(
            snapshot
                .inventory
                .builtins
                .count(ContextBuiltinState::Declared),
            0
        );
    }

    #[test_case(AgentMode::Build, ProfileToolExposure::Eager, ContextMcpStatus::Available, Some(PROFILE_LOADING); "eager")]
    #[test_case(AgentMode::Build, ProfileToolExposure::Disabled, ContextMcpStatus::Disabled, Some(PROFILE_DISABLED); "profile_disables")]
    #[test_case(AgentMode::ReadOnly, ProfileToolExposure::Eager, ContextMcpStatus::Disabled, Some(MODE_DISABLED); "read_only_disables_eager")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), ProfileToolExposure::Eager, ContextMcpStatus::Disabled, Some(MODE_DISABLED); "local_plan_disables_eager")]
    #[test_case(AgentMode::RemotePlan(PlanRef::new(PREVIEW_PLAN_REF).unwrap()), ProfileToolExposure::Eager, ContextMcpStatus::Disabled, Some(MODE_DISABLED); "remote_plan_disables_eager")]
    fn tools_preview_reports_mcp_without_declaring_it(
        mode: AgentMode,
        exposure: ProfileToolExposure,
        expected: ContextMcpStatus,
        reason: Option<&'static str>,
    ) {
        let session = stub_session(&[(PREVIEW_MCP_TOOL, PREVIEW_MCP_DESCRIPTION)]);
        let before = session.tool_inventory();
        let mut policy = ProfileToolPolicy::default();
        policy
            .overrides
            .insert(plan::NAME.into(), ProfileToolExposure::Disabled);
        policy.overrides.insert(PREVIEW_MCP_TOOL.into(), exposure);
        let mut source = tools_preview_source(AgentConfig::default(), policy);
        source.mcp = Some(session);
        let model = Model::from_spec(PREVIEW_MODEL).unwrap();
        let snapshot = source.snapshot(
            &model,
            &model,
            &ThinkingConfig::Off,
            &mode,
            mode.has_session_plan(None),
            PREVIEW_CWD,
        );
        assert_eq!(snapshot.inventory.mcp.tools.len(), 1);
        let tool = &snapshot.inventory.mcp.tools[0];
        assert_eq!(tool.qualified_name, PREVIEW_MCP_TOOL);
        assert_eq!((tool.status, tool.reason), (expected, reason));
        assert_eq!(snapshot.usage.mcp_tools, 0);
        assert_eq!(source.mcp.as_ref().unwrap().tool_inventory(), before);
    }

    #[test_case("", false, false, None, true, true; "peer_wake")]
    #[test_case("", false, false, Some(Message::observation(AUTOMATIC_REPORT.into())), true, false; "automatic_report")]
    #[test_case("", false, false, Some(Message::synthetic(AUTOMATIC_REPORT.into())), true, false; "goal_checkin")]
    #[test_case(USER_MESSAGE, false, false, None, false, false; "explicit_message")]
    #[test_case("", true, false, None, false, false; "explicit_resume")]
    #[test_case("", false, true, None, false, false; "explicit_mcp_prompt")]
    fn only_automatic_input_uses_committed_route(
        message: &str,
        resume: bool,
        prompt: bool,
        preamble: Option<Message>,
        automatic: bool,
        peer_wake: bool,
    ) {
        let input = || AgentInput {
            message: message.into(),
            mode: AgentMode::Build,
            plan: None,
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: preamble.clone().into_iter().collect(),
            thinking: Default::default(),
            fast: false,
            prompt: prompt.then(|| {
                Box::new(McpPromptRef {
                    qualified_name: MCP_PROMPT.into(),
                    arguments: Default::default(),
                })
            }),
            resume,
            message_id: None,
        };
        assert_eq!(is_automatic_input(&input()), automatic);
        assert_eq!(is_peer_wake(from_ref(&input())), peer_wake);
        assert_eq!(is_peer_wake(&[input(), input()]), peer_wake);
        let mut local_input = input();
        local_input.message = USER_MESSAGE.into();
        assert!(!is_peer_wake(&[input(), local_input]));
    }

    #[test]
    fn empty_input_batch_is_not_a_peer_wake() {
        assert!(!is_peer_wake(&[]));
    }

    #[test_case(AgentMode::Build, ModelPurpose::Chat ; "build_uses_chat")]
    #[test_case(AgentMode::ReadOnly, ModelPurpose::Chat ; "read_only_uses_chat")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_PATH)), ModelPurpose::Plan ; "plan_uses_plan")]
    fn input_mode_selects_model_purpose(mode: AgentMode, purpose: ModelPurpose) {
        assert_eq!(model_purpose(&mode), purpose);
    }

    #[test]
    fn a_code_hosted_tool_stays_callable_without_a_declaration() {
        let registry = ToolRegistry::new();
        native::register(&registry, FeatureFlags::NONE.with(Feature::Automations)).unwrap();
        let definitions = registry.definitions_split(
            &Vars::new(),
            &DescriptionContext {
                filter: &ToolFilter::All,
                audience: ToolAudience::MAIN,
                workflows_available: false,
            },
            false,
        );
        let filter = session_tool_filter(
            &definitions.declared,
            &definitions.hosted,
            &AgentMode::Build,
        );

        assert!(
            !definitions
                .declared
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == AUTOMATION_TOOL_NAME)
        );
        assert!(filter.matches(CODE_TOOL_NAME));
        assert!(filter.matches(AUTOMATION_TOOL_NAME));
    }
}
