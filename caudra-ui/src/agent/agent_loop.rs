use std::path::PathBuf;
use std::sync::Arc;

use crate::app::background_delivery::DeliveryFence;
use crate::app::file_revert::RecorderSlot;
use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_agent::agent::cache_warming::WarmerRef;
use caudra_agent::agent::change_recording::ChangeRecorder;
use caudra_agent::agent::task_runner::WorkflowHostContext;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::code::CodeSession;
use caudra_agent::code::render::RenderHost;
use caudra_agent::context::{ContextKey, ContextStore};
use caudra_agent::learning::LearnerHandle;
use caudra_agent::mcp::elicitor::QuestionForms;
use caudra_agent::mcp::{McpHandle, McpSession};
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::{
    BUILTIN_PROFILE_NAME, PromptProfileCatalog, SystemPromptProfile,
};
use caudra_agent::remote_project_context::RemoteProjectContext;
use caudra_agent::secrets::SecretVaults;
use caudra_agent::session::sidecars::{slot_resolver, task_host};
use caudra_agent::session::transition::{LiveSession, Swap};
use caudra_agent::session::turn::{
    RunKind, SessionCwd, TurnAssembler, TurnSession, TurnWiring, is_automatic_input, is_peer_wake,
    run_inputs, spawn_mcp_oauth,
};
use caudra_agent::session::{
    ArmedRun, Compaction, EnvelopeSender, LiveSettings, PrefixPublisher, RunCancels, Selection,
    SessionEvents, SessionSidecars, SidecarDeps, compact_between_runs,
};
use caudra_agent::template;
use caudra_agent::tools::{FileReadTracker, PathLocks, ToolAudience, ToolFilter, ToolRegistry};
use caudra_agent::types::{CompactOutcome, TodoItem};
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentConfig, AgentEvent, AgentInput, AgentParams, AnswerBroker, CancelMap, CancelToken,
    DoneReason, EventSender, GoalHandle, History, InterruptSource, SessionMailbox, SharedHistory,
    SubagentHistoryStore, ToolOutputLines,
};
use caudra_config::ModelPolicy;
use caudra_lua::EventHandle;
use caudra_providers::{AgentError, CacheKey, HistoryItem};
use caudra_storage::id::SessionRef;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_workspace::WorkspaceSession;
use futures_lite::future;
use tracing::{error, warn};

use super::shared_queue::{QueueItem, QueueReceiver};
use super::workflow::SharedMode;
use super::{ModelSlot, SharedBtwPrompt, ToolsPreviewSource};

/// A transition for the loop to take up between runs, at the boundary the
/// sender opened.
pub(super) struct LoopTransition {
    pub(super) boundary: u64,
    pub(super) swap: Swap,
    /// The recorder of the workspace the session is in now.
    pub(super) changes: Option<ChangeRecorder>,
    /// The session runtimes its owner started for the boundary.
    pub(super) runtimes: Option<LoopRuntimes>,
}

/// Session runtimes the turns reach from a boundary on, and the read
/// resources that name them, installed as the boundary is published.
pub(super) struct LoopRuntimes {
    pub(super) workflow: Option<WorkflowHandle>,
    pub(super) background: Option<BackgroundTasks>,
    pub(super) install: Box<dyn FnOnce() + Send>,
}

enum Wake {
    Queue,
    Transition(Box<LoopTransition>),
}

pub(super) struct AgentLoop {
    assembler: TurnAssembler,
    /// Dropped with the loop, which a session switch replaces, ending its
    /// warming episode.
    sidecars: SessionSidecars,
    code: CodeSession,
    history: History,
    history_restore_error: Option<String>,
    cancels: Arc<RunCancels>,
    agent_tx: EnvelopeSender,
    answer_rx: Arc<AnswerBroker>,
    queue: Arc<QueueReceiver>,
    transitions: flume::Receiver<LoopTransition>,
    /// The last boundary taken up: until the one opened last is, no run
    /// starts.
    boundary: u64,
    events: SessionEvents,
    goal: GoalHandle,
    delivery_fence: Arc<DeliveryFence>,
    /// Read when each run starts, so a run records for the session and
    /// workspace bound at that moment.
    change_recorder: RecorderSlot,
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
        prefix: PrefixPublisher,
        context: ContextStore,
        mcp_handle: Option<McpHandle>,
        permissions: Arc<PermissionManager>,
        agent_tx: impl Into<EnvelopeSender>,
        answer_rx: Arc<AnswerBroker>,
        queue: Arc<QueueReceiver>,
        (transitions, events): (flume::Receiver<LoopTransition>, SessionEvents),
        cancels: Arc<RunCancels>,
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
        let agent_tx: EnvelopeSender = agent_tx.into();
        let chat = slot_resolver(&model_slot);
        let tasks = slot_resolver(&effective_model_slot);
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
        let (cwd, task_environment) = match &workspace_session {
            Some(_) => (SessionCwd::Follow, template::env_vars()),
            None => (
                SessionCwd::Pinned,
                template::env_vars_at(&permissions.project_cwd()),
            ),
        };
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
            task_environment,
            root_tool_use_id: None,
            mailbox,
            context_publisher: Some(context.publisher(ContextKey::Main)),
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
        let assembler = TurnAssembler::new(TurnSession {
            base,
            cwd,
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
            prefix_hook: Some(prefix.hook()),
        });
        let sidecars = SessionSidecars::new(
            SidecarDeps {
                events: agent_tx.clone(),
                chat,
                tasks,
                prefix,
                context,
            },
            &assembler,
        );
        Self {
            assembler,
            sidecars,
            code,
            history,
            history_restore_error,
            cancels,
            agent_tx,
            answer_rx,
            queue,
            transitions,
            boundary: 0,
            events,
            goal,
            delivery_fence,
            change_recorder,
        }
    }

    /// `startup` cancels the loop before its first run, and is let go once
    /// the loop is ready.
    pub(super) async fn run(mut self, startup: ArmedRun) {
        let _render_host = self
            .assembler
            .base()
            .session_id
            .as_ref()
            .map(|session| RenderHost::new(session.id(), || true));
        if let Some(error) = self.history_restore_error.take() {
            error!(%error, "failed to restore history");
            let _ = EventSender::new(self.agent_tx, self.cancels.min_run_id()).send(
                AgentEvent::Error {
                    message: format!("Failed to restore history: {error}"),
                },
            );
            return;
        }
        if !self.initialize(startup.token()).await {
            return;
        }
        drop(startup);
        let mut drain_run_id = None;
        while let Some(wake) = self.next_wake().await {
            if let Wake::Transition(transition) = wake {
                self.transition(*transition).await;
                drain_run_id = None;
            }
            self.adopt_pending().await;
            let mut last_run_id = None;
            let mut paused = false;
            loop {
                if self.take_up_boundaries().await {
                    last_run_id = None;
                    drain_run_id = None;
                }
                let mut claimed = self.queue.claim_idle(self.cancels.min_run_id());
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

    /// `None` once both the queue and the transition channel have closed.
    async fn next_wake(&self) -> Option<Wake> {
        let transition = || async {
            self.transitions
                .recv_async()
                .await
                .ok()
                .map(|transition| Wake::Transition(Box::new(transition)))
        };
        future::or(
            async {
                match transition().await {
                    Some(wake) => Some(wake),
                    None => future::pending().await,
                }
            },
            async {
                match self.queue.recv_notify().await {
                    Ok(()) => Some(Wake::Queue),
                    Err(_) => transition().await,
                }
            },
        )
        .await
    }

    /// Takes up every transition behind a boundary opened since the last
    /// one taken up, so no run starts on what the session left behind.
    async fn take_up_boundaries(&mut self) -> bool {
        let mut took_up = false;
        while self.cancels.boundary() > self.boundary {
            let Ok(transition) = self.transitions.recv_async().await else {
                break;
            };
            self.transition(transition).await;
            took_up = true;
        }
        took_up
    }

    /// Takes up `transition` between runs and carries the waiting prompts
    /// over its boundary, extras and all.
    async fn transition(
        &mut self,
        LoopTransition {
            boundary,
            swap,
            changes,
            runtimes,
        }: LoopTransition,
    ) {
        self.assembler.base_mut().changes = changes;
        let install = runtimes.map(|runtimes| {
            self.assembler.set_workflow(runtimes.workflow);
            self.assembler.base_mut().background = runtimes.background;
            runtimes.install
        });
        let session_id = self
            .assembler
            .base()
            .session_id
            .as_ref()
            .map(SessionRef::id);
        LiveSession {
            session_id,
            assembler: &mut self.assembler,
            sidecars: &mut self.sidecars,
            history: &mut self.history,
            code: &mut self.code,
            cancels: &self.cancels,
            events: &self.events,
            errors: self.agent_tx.clone(),
        }
        .apply_with(boundary, swap, || install.map_or((), |install| install()))
        .await;
        self.queue.carry_over(boundary);
        self.boundary = boundary;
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
                let run = self.cancels.arm(run_id);
                if !displayed {
                    let _ = event_tx.send(AgentEvent::QueueItemConsumed {
                        id,
                        message_id: input.message_id,
                        text,
                        images: input.images.clone(),
                    });
                }
                self.do_agent_inputs(vec![*input], event_tx, run, false)
                    .await
            }
            QueueItem::Compact { message_id, .. } => {
                if let Some(message_id) = message_id {
                    let run = self.cancels.arm(run_id);
                    event_tx.try_send(AgentEvent::QueueCompactStarted { id, message_id });
                    let result = Box::pin(self.do_compact(&event_tx, run.token())).await;
                    drop(run);
                    event_tx.try_send(AgentEvent::QueueCompactFinished {
                        id,
                        message_id,
                        outcome: CompactOutcome::of(&result),
                    });
                    result
                } else {
                    Box::pin(self.do_compact(&event_tx, &CancelToken::none())).await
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
        let run = self.cancels.arm(run_id);
        let _ = event_tx.send(AgentEvent::QueueBatchConsumed { items: consumed });
        let result = self.do_agent_inputs(inputs, event_tx, run, initial).await;
        let proceed = self.queue.finish_run(run_id, result.is_err());
        if let Err(error) = result {
            self.emit_error(run_id, error);
        }
        proceed
    }

    async fn initialize(&mut self, cancel: &CancelToken) -> bool {
        if let Err(error) = self.assembler.initialize(&mut self.history).await {
            self.emit_error(self.cancels.min_run_id(), error);
            return false;
        }
        self.sidecars.on_relocated(&self.assembler).await;
        if cancel.is_cancelled() {
            return false;
        }
        // The queue is drained right after this, and a prompt typed during
        // startup must still carry the MCP tools.
        if !self.assembler.mcp_ready(cancel).await {
            return false;
        }
        if let Some(mcp) = self.assembler.mcp() {
            spawn_mcp_oauth(mcp);
        }
        // Built once MCP has settled, so a `/btw` fired before the first prompt
        // carries the same tools the live request will.
        self.assembler.prime();
        self.sidecars.publish(
            &self.assembler,
            &self.history,
            &self.assembler.effective_model_slot().load_full(),
        );
        !cancel.is_cancelled()
    }

    async fn do_compact(
        &mut self,
        event_tx: &EventSender,
        cancel: &CancelToken,
    ) -> Result<(), AgentError> {
        let selection = Selection::settled(&self.assembler);
        let cache_warmer = self.sidecars.cache_warmer();
        let usage = compact_between_runs(
            &mut self.assembler,
            &mut self.history,
            Compaction {
                event_tx,
                goal: &self.goal,
                retry_now: &self.cancels.control().retry_now,
                cache_warmer: &cache_warmer,
                selection,
            },
            cancel,
        )
        .await?;
        self.sidecars
            .after_compaction(&self.assembler, &self.history);
        event_tx.send(AgentEvent::Done {
            usage,
            num_turns: 1,
            reason: DoneReason::EndTurn,
        })?;
        Ok(())
    }

    async fn do_agent_inputs(
        &mut self,
        mut inputs: Vec<AgentInput>,
        event_tx: EventSender,
        run: ArmedRun,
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
        self.sidecars.before_turn(&self.assembler, &turn).await;
        self.assembler.base_mut().changes = self.change_recorder.load_full().as_deref().cloned();
        // A pick made after the last run settled is already in the slots this
        // run starts from, and must not override one made since.
        let control = self.cancels.control();
        drop(control.live.take_pending());
        let wiring = TurnWiring {
            event_tx,
            answers: Some(Arc::clone(&self.answer_rx)),
            interrupts: Some(Arc::clone(&self.queue) as Arc<dyn InterruptSource>),
            cancel: run.token().clone(),
            goal: self.goal.clone(),
            code: self.code.clone(),
            cache_warmer: self.sidecars.cache_warmer(),
            autopilot: self.assembler.base().permissions.autopilot(),
            retry_now: Some(control.retry_now.clone()),
            live: Some(control.live.clone()),
            peer_checkpoint: true,
        };
        let mut agent = self.assembler.build_agent(&mut self.history, turn, wiring);
        let result = run_inputs(&mut agent, inputs, kind).await;
        drop(agent);
        self.assembler.finish_turn();
        self.sidecars.after_turn(&self.assembler);

        // A finished run's id is kept by the prompts queued under it, so only
        // a cancelled one drops them and turns a cancel naming it stale.
        if matches!(result, Ok(DoneReason::Cancelled)) {
            self.cancels.retire_below(run.run_id() + 1);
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
        self.sidecars.publish(&self.assembler, &self.history, &slot);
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
        smol::block_on(task_host(
            &self.assembler,
            Some(Arc::clone(&self.answer_rx)),
            slot_resolver(self.assembler.effective_model_slot()),
        ))
    }

    pub(super) fn learner_handle(&self) -> Arc<ArcSwapOption<LearnerHandle>> {
        self.sidecars.learner_handle()
    }

    pub(super) fn cache_warmer(&self) -> WarmerRef {
        self.sidecars.warmer_ref()
    }

    pub(super) fn btw_prompt(&self) -> SharedBtwPrompt {
        self.sidecars.prompt()
    }

    pub(super) fn tools_preview_source(&self) -> Arc<ToolsPreviewSource> {
        self.sidecars.tools_preview()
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

    use caudra_agent::context::{ContextBuiltinState, ContextMcpStatus};
    use caudra_agent::mcp::stub_session;
    use caudra_agent::template::Vars;
    use caudra_agent::tools::native::{self, plan};
    use caudra_agent::tools::profile_policy::{
        MODE_DISABLED, PLAN_REQUIRED, PROFILE_DISABLED, PROFILE_LOADING,
    };
    use caudra_agent::tools::report::REASON_CONFIG;
    use caudra_agent::tools::{AUTOMATION_TOOL_NAME, CODE_TOOL_NAME};
    use caudra_agent::tools::{ToolEffect, ToolSource};
    use caudra_agent::{AgentMode, McpPromptRef};
    use caudra_config::ProfileToolExposure;
    use caudra_config::ProfileToolPolicy;
    use caudra_config::{Feature, FeatureFlags};
    use caudra_providers::Message;
    use caudra_providers::{Model, ThinkingConfig};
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
        ToolsPreviewSource::detached(registry, config, policy)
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
