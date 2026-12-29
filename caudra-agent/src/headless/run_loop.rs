use std::iter;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};
use std::task::Poll;
use std::time::Instant;

use arc_swap::{ArcSwap, ArcSwapOption};
use async_lock::Mutex;
use caudra_config::limits::Refusal;
use caudra_config::{ModelPolicy, SnapshotsConfig};
use caudra_hooks::event::StartedBy;
use caudra_hooks::request::{OutboxClaim, SessionSignal};
use caudra_hooks::snapshot::SettleBlocker;
use caudra_providers::model::Model;
use caudra_providers::provider::{self, Provider};
use caudra_providers::spending::held_back;
use caudra_providers::{CacheKey, Message, RequestOptions, Timeouts, TokenUsage};
use caudra_storage::StateDir;
use caudra_storage::id::{ControllerId, MessageId, SessionRef};
use caudra_storage::tool_outputs::ToolOutputStore;
use flume::{Receiver, Sender, WeakSender};
use futures_lite::future;
use smol::{Task, Timer};
use tracing::{error, info, warn};

use super::handle::InteractiveHandle;
use super::next_input::{NextInput, QueuedPrompts, QueuedRun, next_claim};
use super::{
    Adoption, AdoptionPolicy, AutopilotCheck, AutopilotParams, BackgroundDelivery, Broadcast,
    CloseAnswers, ForwarderFlush, GoalDeferral, HookLaunch, InteractiveModeRoute, InteractiveRun,
    InteractiveStartError, LOCAL_CD_BUSY, LOCAL_CD_REVERT_PENDING, Live, LiveMeta, LiveModel,
    McpStart, OwedRuntimes, PERSIST_FAILED, PendingHooks, PlanHandoff, PreparedInteractive,
    RECOVERED_WAKES, RESTORE_FAILED, RestartSelection, RevertAction, RewindError, RunEndHold,
    RunStarts, SESSION_DATABASE_UNAVAILABLE, SavedRun, Saving, SdkHooks, Selected, SelectionNews,
    SessionChoices, SessionShares, SessionStore, SessionSwaps, StoredTaskHistories, SwapLedger,
    SwapsEnded, TaskConversations, TaskRestarter, TransitionRequest, WorkStop, WorkTest,
    announce_goal, announce_host, automatic_input, cancel_on_stop, cancel_session_run,
    count_autopilot_continuation, drop_held_turn, goal_kickoff_input, implement_message,
    let_flushes_go, lock_selected, mail_unsettles, messaging_eligible, owe_save, peer_name,
    prepare_background_transition, publish_stored_permissions, record_aside_spend, record_plan,
    record_subagent_autopilot_spend, record_subagent_goal_usage, resting_continuation,
    restored_cost, restored_modes, resume_choice, routed_mode, save_mode_in_force,
    serve_host_events, session_permissions, session_save, session_title, session_vars,
    settle_saved_delivery, start_background, start_interrupted, starts_in_plan, store_run,
    stored_selection, until_due, work_unsettles,
};
#[cfg(test)]
use super::{ForwardHold, IdleWatch};
#[cfg(debug_assertions)]
use super::{HeldSteers, PickHold, spawn_apart};
use crate::agent::aside::{AsideSource, SessionAsides};
use crate::agent::change_recording::RecorderSlot;
use crate::agent::task_runner::{HostExtras, ModeResolver, ModelResolver, TaskHostContext};
use crate::agent::{self, History, SessionCallIds};
use crate::autopilot::AutopilotHandle;
use crate::background::{BackgroundTasks, DeliveryHold, SessionWork};
use crate::cancel::CancelMap;
use crate::code::CodeSession;
use crate::code::render::RenderHost;
use crate::code::resume as interrupted_code;
use crate::context::{ContextKey, ContextStore};
use crate::hold;
use crate::hooks::authorization::HookRules;
use crate::hooks::frontend::{run_end as run_outcome, wake_origin};
use crate::hooks::outbox::claim_message;
use crate::memory::compactor::Ledger;
use crate::native::TabReportChannels;
use crate::peers::hub::{ControlSave, ControlSaver, ControlSaving};
use crate::peers::{PeerDescriptor, PeerSession, WORK_POLL};
use crate::permissions::PermissionManager;
use crate::prompt::profile::{BUILTIN_PROFILE_NAME, SystemPromptProfile};
use crate::restart::{
    self, HeldNotice, Interruption, RestoredInterruption, RestoredWork, held_end, held_notice,
};
use crate::secrets::SecretVaults;
use crate::session::changes::{ChangeStores, RevertPending, SessionChanges};
use crate::session::control::{
    CancelTarget, ControlError, QueueItem, QueueRemoval, Transition, TransitionReceipt,
    WorkspaceRebindTarget,
};
use crate::session::hooks::HookRelay;
use crate::session::peer_steward::{PeerRegistrar, PeerSlot, RunStop};
use crate::session::queue::{QueueReceiver, QueueSender, queue};
use crate::session::scheduler::{
    AutomaticInput, DeliveryRetry, SESSION_STOP, SessionFacts, Verdict, WAKES_SUPPRESSED_RUN_ERROR,
    WAKES_SUPPRESSED_STOP_REQUESTED, WakeSuppression, suppression_after_done,
};
use crate::session::session_queue::{AutomaticGateState, QueueGenerations, SessionQueue};
use crate::session::sidecars::{slot_resolver, task_host};
use crate::session::transition::{LiveSession, Swap, TransitionHold};
use crate::session::turn::{
    ModelSlot, RunKind, SlotContext, TurnAssembler, TurnSession, TurnWiring, is_automatic_input,
    run_inputs, spawn_mcp_oauth,
};
use crate::session::{ArmedRun, ClientHooks, EnvelopeSender, PlanEntry, PreparedTurn};
use crate::session::{
    Compaction, HeldHookEvents, LiveSettings, PrefixPublisher, RunCancels, RunningBuffers,
    RunningHooks, SaveResponder, Selection, SessionEvents, SessionGoal, SessionReadResources,
    SessionResourceSlot, SessionRuntimes, SessionSelection, SessionSidecars, SessionSnapshot,
    SessionState, SessionStateChange, SidecarDeps, WorkStart, compact_between_runs,
};
use crate::task_guidance::TaskGuidance;
use crate::tools::native::plan::{self, PlanTarget};
use crate::tools::{FileReadTracker, PathLocks, ToolAudience, ToolFilter};
use crate::types::{BACKGROUND_EVENT_RUN_ID, CompactOutcome};
use crate::{
    AgentError, AgentEvent, AgentInput, AgentMode, AgentParams, AnswerBroker, CancelToken,
    DoneReason, Envelope, EventSender, GoalHandle, HistorySnapshot, InterruptSource, McpHandle,
    McpSession, PromptAdmission, QueueItemId, QueuePosition, SessionMailbox, SharedHistory,
    ThinkingConfig,
};

/// Logged as an event fails to record, before the background is stopped for it.
const RECORD_FAILED: &str = "an event failed to record";
/// Logged once that stop returned, with the flushes it let go meanwhile.
const BACKGROUND_STOPPED: &str = "the background stopped after an event failed to record";

/// Logged when results wait between runs and the session starts no wake for them.
const WAKE_HELD: &str = "background results wait and no wake starts for them";

/// Why the session starts no wake for the results that wait.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldWake {
    delivery: DeliveryHold,
    facts: SessionFacts,
    vacating: bool,
    gates: AutomaticGateState,
}

/// Logs `held` when it differs from what was logged last, so an idle session
/// logs each reason once.
fn log_held_wake(
    tasks: &BackgroundTasks,
    logged: &StdMutex<Option<HeldWake>>,
    held: Option<HeldWake>,
) {
    let mut logged = logged.lock().unwrap_or_else(PoisonError::into_inner);
    if *logged == held {
        return;
    }
    if let Some(HeldWake {
        delivery,
        facts,
        vacating,
        gates,
    }) = &held
    {
        info!(
            session_id = %tasks.session_id(),
            ?delivery,
            ?facts,
            vacating,
            ?gates,
            "{WAKE_HELD}"
        );
    }
    *logged = held;
}

/// Puts the model a host picked in force, reusing the provider already routed
/// to it.
pub(super) async fn select_model(
    assembler: &TurnAssembler,
    live_model: &ArcSwap<LiveModel>,
    mut selected: Model,
    (policy, timeouts): (&ModelPolicy, Timeouts),
) -> Result<(), AgentError> {
    if !policy.allows(&selected.spec())
        || selected.spec() == assembler.model_slot().load().model.spec()
    {
        return Ok(());
    }
    let routed = live_model.load_full();
    let provider = if routed.1.spec() == selected.spec() {
        selected = Model::clone(&routed.1);
        Arc::clone(&routed.0)
    } else {
        let provider: Arc<dyn Provider> =
            Arc::from(provider::from_model_async(&mut selected, timeouts).await?);
        live_model.store(Arc::new((
            Arc::clone(&provider),
            Arc::new(selected.clone()),
        )));
        provider
    };
    assembler.select(
        ModelSlot {
            model: selected,
            provider,
            home: None,
        },
        true,
    );
    Ok(())
}

/// Keeps the route a run ended on, which a failover may have moved.
fn adopt_conversation_route(
    assembler: &TurnAssembler,
    live_model: &ArcSwap<LiveModel>,
    route: agent::ConversationRoute,
) {
    let moved = route.model.spec() != assembler.model_slot().load().model.spec();
    if moved {
        live_model.store(Arc::new((
            Arc::clone(&route.provider),
            Arc::new(route.model.clone()),
        )));
    }
    assembler.select(
        ModelSlot {
            model: route.model,
            provider: route.provider,
            home: route.home,
        },
        moved,
    );
}

/// The plan a run nobody prompted plans in: the one a tab named last, else the one the record
/// binds. A tab that named none yet plans in the one it opened on, which an older record names
/// by its path alone. A tab opens on none when that local file is gone.
pub(super) async fn unprompted_plan(
    route: &InteractiveModeRoute,
    store: &Mutex<Option<SessionStore>>,
) -> Option<PlanTarget> {
    let deferred = route.policy == AdoptionPolicy::Deferred;
    if let Some(named) = deferred.then(|| route.named_plan.load_full()).flatten() {
        return (*named).clone();
    }
    let store = store.lock().await;
    let meta = &store.as_ref()?.session.meta;
    if deferred {
        record_plan(meta).filter(|PlanTarget::Local(path)| path.exists())
    } else {
        meta.plan_target.as_ref().map(PlanTarget::from)
    }
}

/// Applies `change` to the wakes the session holds, and tells every controller once they moved.
fn change_wakes(
    held_wakes: &mut WakeSuppression,
    events: &WeakSender<Envelope>,
    change: impl FnOnce(&mut WakeSuppression),
) {
    let before = held_wakes.clone();
    change(held_wakes);
    if *held_wakes != before {
        announce_host(events, SessionStateChange::Wakes(held_wakes.clone()));
    }
}

/// The model work the session starts outside a turn runs on: the one `slot` names when a client
/// that hands over its model slot routes it, else the session's live model.
fn work_model(
    live_model: &Arc<ArcSwap<LiveModel>>,
    tab_routes: bool,
    slot: &Arc<ArcSwap<ModelSlot>>,
) -> ModelResolver {
    if tab_routes {
        return slot_resolver(slot);
    }
    let live_model = Arc::clone(live_model);
    Arc::new(move || {
        let live = live_model.load();
        (Arc::clone(&live.0), Arc::clone(&live.1))
    })
}

/// The host the session restarts cut-off work on when no tab built it one: its tools, MCP and
/// instructions, in the mode in force as each task starts. A selection waiting to be adopted
/// has yet to apply to work that started before it.
fn restart_host(
    assembler: &TurnAssembler,
    model: ModelResolver,
    answers: &Arc<AnswerBroker>,
) -> TaskHostContext {
    let in_force = assembler.shared_mode();
    TaskHostContext::from_agent_params(
        assembler.base(),
        HostExtras {
            mcp: assembler.mcp().cloned(),
            loaded_instructions: assembler.loaded_instructions().clone(),
            answers: Some(Arc::clone(answers)),
        },
        model,
        Arc::new(move || AgentMode::clone(&in_force.load())),
        Arc::clone(&assembler.base().subagent_cancels),
    )
}

/// Saves `name` as the session's profile and takes `profile` up at `boundary`. The boundary
/// is open already and its asker follows it, so a record that kept the old profile is reported
/// under the boundary rather than refusing the switch.
async fn switch_profile(
    live: &mut LiveSession<'_>,
    store: &Mutex<Option<SessionStore>>,
    boundary: u64,
    name: &str,
    profile: Option<Arc<SystemPromptProfile>>,
) -> TransitionReceipt {
    let saved = match &mut *store.lock().await {
        Some(store) => store
            .save_profile(name)
            .await
            .map_err(|error| format!("{PERSIST_FAILED}: {error}")),
        None => Err(SESSION_DATABASE_UNAVAILABLE.to_owned()),
    };
    if let Err(message) = saved {
        let _ = EventSender::new(live.errors.clone(), boundary).send(AgentEvent::Error { message });
    }
    live.apply(boundary, Swap::Profile(profile)).await
}

fn task_restarter(
    background: &BackgroundTasks,
    host: TaskHostContext,
    agent_tx: &Sender<Envelope>,
    state_dir: &StateDir,
    selected: Arc<StdMutex<Selected>>,
    selection: Option<RestartSelection>,
) -> TaskRestarter {
    TaskRestarter {
        background: background.clone(),
        host,
        events: EventSender::new(agent_tx.clone(), BACKGROUND_EVENT_RUN_ID),
        state_dir: state_dir.clone(),
        selected,
        selection,
    }
}

pub(super) async fn spawn_prepared_session(
    prepared: PreparedInteractive,
    background_enabled: bool,
) -> Result<InteractiveHandle, InteractiveStartError> {
    let PreparedInteractive {
        mut params,
        mut items,
        model,
        provider,
        mut store,
        changes,
    } = prepared;
    let background_enabled = background_enabled && !params.tab.without_background;
    let session_ref = params.session_id.clone();
    let session_id = session_ref.id();
    let state_dir = store.dir.clone();
    let task_guidance = TaskGuidance::new(params.tab.guidance_end);
    let background = if background_enabled {
        start_background(state_dir.clone(), session_id, &task_guidance).await
    } else {
        None
    };
    let mut restored = match &background {
        Some(background) => {
            background
                .take_restored_recovering(&items, |task_ids| store.recovery_histories(task_ids))
                .await
        }
        None => RestoredWork::default(),
    };
    let mut held_wakes = WakeSuppression::restored(&store.session.meta);
    if !restored.recovered.is_empty() && held_wakes.resume_unexplained() {
        info!(%session_id, recovered = ?restored.recovered, "{RECOVERED_WAKES}");
        held_wakes.save(&mut store.session.meta);
    }
    let code_reports = std::mem::take(&mut restored.code_reports);
    let dangling = restart::close_interrupted_items(&mut items, &restored);
    let restored_interruption = RestoredInterruption::new(restored.clone(), dangling.clone());
    let conversation: SharedHistory =
        Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(Vec::new())));
    let (restored_history, restore_error) = match History::restored(items) {
        Ok(history) => (history, None),
        Err(error) if params.tab.open_on_restore_error => {
            error!(%error, "failed to restore history");
            (
                History::default(),
                Some(format!("{RESTORE_FAILED}: {error}")),
            )
        }
        Err(error) => return Err(InteractiveStartError(format!("{RESTORE_FAILED}: {error}"))),
    };
    let mut history = restored_history
        .with_archived(store.archived())
        .with_todos(store.todos())
        .with_rewrite_generation(store.session.meta.rewrite_generation)
        .with_mirror(Arc::clone(&conversation));
    let interruption = Interruption::new(
        restored,
        dangling,
        store.session.meta.open_run.as_ref(),
        store.session.updated_at,
    );
    let vars = session_vars(&params.initial_wd);

    let code = CodeSession::new(history.as_slice()).with_seen(store.seen.clone());
    let mcp = params.mcp_handle.clone().map(|h| {
        McpSession::new(h, &params.space)
            .with_config_tools(&params.config)
            .with_elicitors(params.mcp_elicitors.clone())
            .with_actor_policy(Arc::new(
                params
                    .system_prompt_profile
                    .as_ref()
                    .map(|profile| profile.tools().clone())
                    .unwrap_or_default(),
            ))
    });

    let session_lease = Arc::clone(&params.session_lease);
    let subagent_history = store.subagent_history.clone();
    let call_ids = SessionCallIds::stored(&store.session, &store.dir, &store.projected_call_ids);
    let goal = store.goal.clone();
    let goal_deferral = Arc::new(GoalDeferral::default());
    let host_goal_deferral = Arc::clone(&goal_deferral);
    #[cfg(debug_assertions)]
    let picks_held = params.tab.pick_hold.is_some();
    #[cfg(debug_assertions)]
    let pick_hold = params.tab.pick_hold.clone().unwrap_or_default();
    #[cfg(test)]
    let host_pick_hold = Arc::clone(&pick_hold);
    #[cfg(test)]
    let idle_watch = Arc::new(IdleWatch::default());
    #[cfg(test)]
    let host_idle_watch = Arc::clone(&idle_watch);
    #[cfg(test)]
    let forward_hold = params.tab.forward_hold.clone().unwrap_or_default();
    let run_end = Arc::new(RunEndHold::default());

    let (run_tx, run_rx) = flume::unbounded();
    let run_starts = params.tab.run_starts.clone();
    let host_run_starts = run_starts.clone();
    let (agent_tx, agent_rx) = flume::unbounded::<Envelope>();
    let host_events = agent_tx.downgrade();
    let (open, closed) = flume::bounded::<()>(0);
    let answers = Arc::new(AnswerBroker::default());
    let answer_rx = Arc::clone(&answers);
    let (cancel_tx, cancel_rx) = flume::unbounded::<QueuePosition>();
    let stops_owed = cancel_tx.clone();
    let cancels = Arc::new(if params.tab.model.is_some() {
        RunCancels::issued_by_client()
    } else {
        RunCancels::default()
    });
    let first_run_id = params.tab.first_run_id;
    cancels.retire_below(first_run_id);
    let task_conversations = Arc::new(TaskConversations::default());
    let prompted_plan = Arc::new(ArcSwapOption::empty());
    let choices = SessionChoices::new(&params, &model, &state_dir);
    let (model_tx, model_rx) = flume::unbounded::<Model>();
    let (transition_tx, transition_rx) = flume::unbounded::<TransitionRequest>();
    let (in_force, selected) = restored_modes(&store.session.meta)
        .filter(|_| params.tab.mode_adoption == AdoptionPolicy::Immediate)
        .unwrap_or((AgentMode::Build, None));
    let mode_route = Arc::new(InteractiveModeRoute::new(
        params.tab.mode_adoption,
        selected,
        &in_force,
        params.tab.selects_own_mode,
    ));
    let (queue_tx, queue_rx) = queue();
    queue_rx.set_execution_mode(in_force.clone());
    let generations = Arc::new(QueueGenerations::default());
    let session_queue = SessionQueue::new(queue_tx, Arc::clone(&generations), {
        let route = Arc::clone(&mode_route);
        Arc::new(move || route.mode.load_full().map(|mode| (*mode).clone()))
    })
    .holding(
        params.tab.peer_hold.clone().unwrap_or_default(),
        params.tab.client_hooks.clone(),
    );
    if let Some(controller) = params.tab.controller {
        session_queue.decides_implement(controller, true);
    }
    session_queue.sender().announce_removals({
        let removals = host_events.clone();
        Arc::new(move |removal: QueueRemoval| {
            announce_host(
                &removals,
                AgentEvent::QueueItemRemoved {
                    id: removal.id,
                    message_id: removal.message_id,
                    failure: None,
                },
            );
        })
    });
    session_queue.restore(&store.session.meta);
    store.queue = Some(session_queue.clone());
    store.cancels = Some(Arc::clone(&cancels));
    let revert_pending = Arc::new(RevertPending::default());
    revert_pending.set(store.session.meta.pending_revert.is_some());
    store.revert_pending = Some(Arc::clone(&revert_pending));
    let (limits, autopilot_fallback) = params
        .autopilot
        .take()
        .map(|AutopilotParams { limits, mode, fast }| {
            (limits, (routed_mode(&mode_route, mode), fast))
        })
        .unzip();
    let autopilot = match &params.tab.permissions {
        Some(permissions) => {
            store.autopilot = permissions.autopilot();
            store.autopilot.clone()
        }
        None => limits.map(|limits| store.restore_autopilot(limits)),
    };
    // The mode a goal's check-in starts in once its wait is over, when no
    // prompt set the session's mode since it was resumed.
    let wait_fallback = autopilot_fallback.clone().or_else(|| {
        params.hooks.as_ref().map(|hooks| {
            (
                routed_mode(&mode_route, Arc::clone(&hooks.mode)),
                hooks.fast,
            )
        })
    });
    let (permissions, decisions_follow) =
        session_permissions(&mut params, &mut store, autopilot.as_ref())?;
    let hook_launch = params
        .hooks
        .take()
        .map(|hook| HookLaunch::new(hook, Arc::clone(&permissions) as Arc<dyn HookRules>));
    let pending_hooks = hook_launch.as_ref().map(|launch| {
        PendingHooks::new(
            launch.clone(),
            params.initial_wd.clone(),
            &store,
            &mode_route,
            restored_cost(&store.session, &model),
            autopilot.as_ref(),
        )
    });
    // A resumed engagement owes an active goal one check-in, which is autopilot's.
    let resumed_checkin =
        autopilot.as_ref().is_some_and(AutopilotHandle::is_engaged) && goal.snapshot().is_some();
    let plan_handoff = Arc::new(PlanHandoff::default());
    let (raw_tx, events, event_rx) = SessionEvents::channel(SessionSnapshot {
        session_id: Some(store.session.id),
        run_id: first_run_id,
        first_run_id,
        epoch: store.session.meta.rewrite_generation,
        history_revision: store.session.meta.rewrite_generation,
        cwd: Some(params.initial_wd.clone()),
        state: Box::new(SessionState {
            title: Some(store.session.title.clone()).filter(|title| !title.is_empty()),
            selection: SessionSelection {
                in_force: mode_route.pending_in_force(&in_force),
                ..choices.selection(None)
            },
            permission_mode: Some(permissions.mode()),
            goal: goal.snapshot().as_ref().map(SessionGoal::from),
            autopilot: autopilot.as_ref().and_then(AutopilotHandle::engagement),
            plan: None,
            pending_asks: Vec::new(),
            running_buffers: RunningBuffers::default(),
            asides: Vec::new(),
            wakes: held_wakes.clone(),
            commission: None,
        }),
        ..SessionSnapshot::default()
    });
    events.list_queue(session_queue.clone());
    let plugin_hooks = params.session_hooks.take().map(|hooks| {
        let permissions = Arc::clone(&permissions);
        Arc::new(HookRelay::new(hooks, store.session.id, move || {
            Some(permissions.project_cwd())
        }))
    });
    events.observe_with({
        let task_conversations = Arc::clone(&task_conversations);
        let task_guidance = task_guidance.clone();
        let plugin_hooks = plugin_hooks.clone();
        Arc::new(move |envelope| {
            task_conversations.observe(envelope);
            task_guidance.observe(envelope);
            if let Some(hooks) = &plugin_hooks {
                hooks.observe(envelope);
            }
        })
    });
    #[cfg(test)]
    let hook_events = events.subscribe_envelopes();
    // Memory summaries resolve the provider when they
    // start work, so a model switched mid-session reaches work that outlives
    // the turn which switched it.
    let live_model = Arc::new(ArcSwap::from_pointee((
        Arc::clone(&provider),
        Arc::new(model.clone()),
    )));
    // A client that hands over its model slot switches models there, so work follows the
    // slot it names instead.
    let tab_routes = params.tab.model.is_some();
    let live_resolver = {
        let live_model = Arc::clone(&live_model);
        move |slot: &Arc<ArcSwap<ModelSlot>>| work_model(&live_model, tab_routes, slot)
    };
    let store_cwd = store.session.cwd.clone();
    let host_writer = Arc::downgrade(&store.writer);
    let host_selection = Arc::clone(&store.selection);
    let host_submission_refusal = params.tab.submission_refusal.clone();
    let store = Arc::new(Mutex::new(Some(store)));
    let host_store = Arc::downgrade(&store);
    subagent_history.bind_source(Arc::new(StoredTaskHistories(Arc::downgrade(&store))));
    let context = ContextStore::new();

    let active_prompt_profile_name: Arc<str> = Arc::from(
        params
            .system_prompt_profile_name
            .as_deref()
            .unwrap_or(BUILTIN_PROFILE_NAME),
    );
    let model_slot = params.tab.model.clone().unwrap_or_else(|| {
        Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: model.clone(),
            provider: Arc::clone(&provider),
            home: None,
        }))
    });
    let slot_context = SlotContext::new(&model_slot.load().model, &in_force);
    // What every top-level agent of the session shares; a turn swaps in its
    // provider, model, and filter, and gets a cancel map of its own.
    let base = AgentParams {
        provider: Arc::clone(&provider),
        model: model.clone(),
        chat_provider: Arc::clone(&provider),
        chat_model: model.clone(),
        config: params.config.clone(),
        tool_output_lines: params.tab.tool_output_lines,
        tool_output_store: Some(Arc::new(ToolOutputStore::new(state_dir.clone()))),
        permissions: Arc::clone(&permissions),
        session_id: Some(session_ref.clone()),
        secrets: Some(SecretVaults::for_session(&state_dir, session_id)),
        cache_key: Some(CacheKey::session(&session_ref)),
        task_environment: vars.clone(),
        root_tool_use_id: None,
        mailbox: Some(SessionMailbox::register(session_id)),
        context_publisher: Some(context.publisher(ContextKey::Main)),
        timeouts: params.timeouts,
        file_tracker: FileReadTracker::fresh(),
        path_locks: params
            .tab
            .path_locks
            .clone()
            .unwrap_or_else(PathLocks::fresh),
        call_ids,
        changes: params.tab.changes.as_ref().map_or_else(
            || changes.recorder.clone(),
            |slot| slot.load_full().as_deref().cloned(),
        ),
        prompt_slots: Arc::new(
            params
                .prompt_slots
                .collect(&params.config, &slot_context)
                .await,
        ),
        prompt_profiles: Arc::clone(&params.prompt_profiles),
        default_task_prompt_profile_name: Arc::clone(&active_prompt_profile_name),
        active_prompt_profile_name: Some(active_prompt_profile_name),
        subagent_cancels: Arc::new(CancelMap::new()),
        subagent_history,
        registry: Arc::clone(&params.registry),
        audience: ToolAudience::MAIN,
        tool_filter: ToolFilter::All,
        tool_ceiling: ToolFilter::ceiling_from_config(&params.config, &params.excluded_tools),
        profile_tool_policy: Arc::new(
            params
                .system_prompt_profile
                .as_ref()
                .map(|profile| profile.tools().clone())
                .unwrap_or_default(),
        ),
        model_policy: Arc::clone(&params.model_policy),
        space: params.space.clone(),
        background: background.clone(),
        jobs: None,
        task_id: None,
    };
    let settings = LiveSettings::default();
    let prefix = PrefixPublisher::new(&model_slot.load(), base.cache_key.clone());
    let main_prefix = prefix.main();
    let mut assembler = TurnAssembler::new(TurnSession {
        base,
        profile: params.system_prompt_profile.clone(),
        mcp: mcp.clone(),
        elicitors: params.mcp_elicitors.clone(),
        slots: Arc::clone(&params.prompt_slots),
        settings: settings.clone(),
        effective_model_slot: Arc::new(ArcSwap::new(model_slot.load_full())),
        model_slot,
        mode: Arc::new(ArcSwap::from_pointee(in_force)),
        excluded_tools: std::mem::take(&mut params.excluded_tools),
        system_override: params.system_prompt_override.take(),
        append_system: params.append_system_prompt.take(),
        output: params.output.take(),
        local_tools: Arc::clone(&params.local_tools),
        main_prefix: Some(Arc::clone(&main_prefix)),
        prefix_hook: Some(prefix.hook()),
    });
    assembler
        .initialize(&mut history)
        .await
        .map_err(|error| InteractiveStartError(error.user_message()))?;
    assembler.prime();
    assembler.base_mut().tool_filter = assembler.effective_tool_filter();
    let tool_names = assembler.tool_names();
    if let Some(mcp) = mcp.clone() {
        smol::spawn(async move {
            mcp.ready().await;
            spawn_mcp_oauth(&mcp);
        })
        .detach();
    }

    let save = SaveResponder::Await(session_save(&store, raw_tx.clone()));
    let work = SessionRuntimes::new(session_id, params.tab.plan_entry, save);
    let host_feed = work.subscribe();
    let hook_feed = if params.tab.client_hooks.is_some() {
        work.subscribe_held()
    } else {
        HeldHookEvents::default()
    };
    work.start(WorkStart {
        background: background.clone(),
        hooks: None,
    })
    .await;
    let hooks = match (pending_hooks, store.lock().await.as_mut()) {
        (Some(pending), Some(session_store)) => pending
            .start(&work, session_store, autopilot.clone())
            .await
            .map(Arc::new),
        _ => None,
    };
    let host_events_feed = hooks.as_ref().map(|_| host_feed);
    let live_hooks = Live::from(hooks.as_ref().map(|hooks| hooks.handle().clone()));
    let messaging = messaging_eligible(&params);
    let peer = match (params.peer_host.take(), store.lock().await.as_ref()) {
        (Some(host), Some(stored)) if messaging => {
            let (cancels, queue) = (Arc::clone(&cancels), session_queue.clone());
            PeerSlot::start(
                PeerRegistrar {
                    host,
                    messaging: params.config.messaging.clone(),
                    hold: Some(session_queue.peer_hold().clone()),
                    mode: assembler.shared_mode(),
                    permissions: Arc::clone(&permissions),
                    hooks: live_hooks.clone(),
                    agent: params.peer_agent,
                    spans: {
                        let events = events.clone();
                        Arc::new(move |span| events.mark_commission(span))
                    },
                    control_saver: control_saver(Arc::downgrade(&store)),
                    stop: Arc::new(move |peer: &PeerSession, why: RunStop| {
                        if why == RunStop::Guided {
                            cancel_session_run(&cancels, None, CancelTarget::Current);
                            return;
                        }
                        if cancels
                            .current()
                            .is_some_and(|running| !cancels.automatic(running))
                        {
                            queue.call_off();
                        }
                        cancel_session_run(&cancels, Some(peer), CancelTarget::Current);
                    }),
                },
                PeerDescriptor {
                    session_id,
                    name: peer_name(&stored.session.title),
                    cwd: params.initial_wd.clone(),
                    mode: AgentMode::clone(&assembler.shared_mode().load()),
                    permission_mode: permissions.mode(),
                    inbound: params.config.messaging.inbound.clone(),
                    blocked: held_wakes.suppressed(),
                    busy: false,
                },
                stored.session.meta.peer_controls.clone(),
                held_wakes.suppressed(),
            )
        }
        _ => PeerSlot::default(),
    };
    if let Some(stored) = &mut *store.lock().await {
        stored.live = Some(LiveMeta {
            permissions: Arc::clone(&permissions),
            mode_route: Arc::clone(&mode_route),
            execution_mode: assembler.shared_mode(),
            peer: peer.clone(),
        });
    }
    let live_mcp = Live::from(params.mcp_handle.clone());
    let (hook_wake_tx, hook_wake_rx) = flume::bounded::<()>(1);
    let hook_rewake = hook_wake_tx.clone();
    if !code_reports.is_empty() {
        smol::spawn(interrupted_code::redeliver(
            state_dir.clone(),
            session_id,
            code_reports,
        ))
        .detach();
    }
    let (held, interrupted) = match interruption {
        Some(interruption) => {
            let restarter = background.as_ref().map(|background| {
                let host = restart_host(
                    &assembler,
                    live_resolver(assembler.effective_model_slot()),
                    &answer_rx,
                );
                task_restarter(
                    background,
                    host,
                    &agent_tx,
                    &state_dir,
                    Arc::clone(&choices.selected),
                    None,
                )
            });
            let (held, notice) = start_interrupted(
                &interruption,
                &params.config,
                restarter,
                held_wakes.suppressed(),
                params.tab.handed_resume,
            );
            let choice = resume_choice(&interruption, &params.config, held_wakes.suppressed());
            restored_interruption.reopen(interruption.reopened(choice), interruption);
            (held, HeldNotice::new(notice))
        }
        None => (None, HeldNotice::default()),
    };
    restored_interruption.hold(held);
    let aside_source = AsideSource::new(
        Arc::new(TaskHostContext::from_agent_params(
            assembler.base(),
            HostExtras {
                mcp: mcp.clone(),
                loaded_instructions: assembler.loaded_instructions().clone(),
                answers: None,
            },
            live_resolver(assembler.effective_model_slot()),
            routed_mode(&mode_route, Arc::new(|| AgentMode::Build)),
            Arc::new(CancelMap::new()),
        )),
        Arc::clone(&conversation),
        Arc::clone(&main_prefix),
        host_events.clone(),
        Ledger {
            state: state_dir.clone(),
            cwd: store_cwd,
        },
    );
    let aside = SessionAsides::new(
        aside_source,
        context.clone(),
        assembler.base().subagent_history.clone(),
    );
    let subagent_cancels = Arc::clone(&assembler.base().subagent_cancels);
    let mut sidecars = SessionSidecars::new(
        SidecarDeps {
            events: agent_tx.clone().into(),
            chat: live_resolver(assembler.model_slot()),
            tasks: live_resolver(assembler.effective_model_slot()),
            prefix,
            context: context.clone(),
        },
        &assembler,
    );
    sidecars.on_relocated(&assembler).await;
    sidecars.publish_at_start(
        &assembler,
        &history,
        &assembler.effective_model_slot().load_full(),
    );
    let learner = sidecars.learner_handle();
    let tools_preview = sidecars.tools_preview();
    let btw_prompt = sidecars.prompt();
    let task_host = if params.tab.task_host {
        Some(Arc::new(
            task_host(
                &assembler,
                Some(Arc::clone(&answer_rx)),
                live_resolver(assembler.effective_model_slot()),
            )
            .await,
        ))
    } else {
        None
    };
    let read_resources = SessionReadResources {
        history: Arc::clone(&conversation),
        answers: Arc::clone(&answers),
        background: background.clone(),
    };
    let resources = match params.tab.resources.clone() {
        Some(slot) => {
            slot.replace(Arc::new(read_resources));
            slot
        }
        None => SessionResourceSlot::new(read_resources),
    };
    let shares = SessionShares {
        history: conversation,
        model_slot: Arc::clone(assembler.model_slot()),
        effective_model_slot: Arc::clone(assembler.effective_model_slot()),
        execution_mode: assembler.shared_mode(),
        subagent_history: assembler.base().subagent_history.clone(),
        path_locks: Arc::clone(&assembler.base().path_locks),
        mailbox: assembler.base().mailbox.clone(),
        learner,
        task_host: task_host.clone(),
        swaps: SessionSwaps::new(transition_tx.clone(), live_mcp.clone()),
        peer: peer.clone(),
        settings,
        cache_warmer: sidecars.warmer_ref(),
        stop_latch: Arc::default(),
        revert_pending,
        #[cfg(debug_assertions)]
        asides: Some(aside.clone()),
    };
    let tab_reports = TabReportChannels::of(
        &params.tab,
        Arc::clone(&shares.stop_latch),
        Arc::clone(&shares.revert_pending),
        restored_interruption.clone(),
    );
    let owed = OwedRuntimes {
        background_enabled,
        state_dir: state_dir.clone(),
        session_id,
        work: work.clone(),
        resources: resources.clone(),
        hook_launch,
        store: Arc::clone(&store),
        mode_route: Arc::clone(&mode_route),
        autopilot: autopilot.clone(),
        live_hooks: live_hooks.clone(),
        task_guidance: task_guidance.clone(),
    };
    let render_host = params
        .tab
        .render_html
        .then(|| RenderHost::new(session_id, || true));

    let saved_run = SavedRun::default();
    let (forwarder_flush, flush_rx) = ForwarderFlush::channel();
    let autopilot_check = autopilot.clone().map(|autopilot| AutopilotCheck {
        autopilot,
        permissions: Arc::clone(&permissions),
        live_model: Arc::clone(&live_model),
        model_policy: Arc::clone(&params.model_policy),
        events: host_events.clone(),
    });
    if let Some(check) = autopilot_check
        .as_ref()
        .filter(|check| check.autopilot.is_engaged())
    {
        check.spawn();
    }
    let work_stop = WorkStop {
        latch: Arc::clone(&shares.stop_latch),
        reports: params.tab.delivery_reports.clone(),
    };
    let looping = {
        let mode_route = Arc::clone(&mode_route);
        let work_stop = work_stop.clone();
        let queue_tx = session_queue.sender().clone();
        let session_queue = session_queue.clone();
        let mailbox = assembler.base().mailbox.clone();
        let selected = Arc::clone(&choices.selected);
        let prompted_plan = Arc::clone(&prompted_plan);
        let selection_news = SelectionNews {
            events: host_events.clone(),
            choices: choices.clone(),
            route: Arc::clone(&mode_route),
            in_force: assembler.shared_mode(),
        };
        let cancels = Arc::clone(&cancels);
        let subagent_cancels = Arc::clone(&subagent_cancels);
        let events = events.clone();
        let permissions = Arc::clone(&permissions);
        let saved_run = saved_run.clone();
        let work = work.clone();
        let background = background.clone();
        let live_model = Arc::clone(&live_model);
        let goal = goal.clone();
        let hooks = hooks.clone();
        let live_mcp = live_mcp.clone();
        let autopilot = autopilot.clone();
        let host_events = host_events.clone();
        let run_notice = interrupted.clone();
        let held_resume = restored_interruption.clone();
        let swap_ledger = Arc::clone(&shares.swaps.ledger);
        async move {
            let _answers = CloseAnswers(Arc::clone(&answer_rx));
            let _swaps_ended = SwapsEnded(Arc::clone(&swap_ledger));
            let _render_host = render_host;
            let _decisions_follow = decisions_follow;
            let queue_rx = Arc::new(queue_rx);
            let event_forwarder = smol::spawn({
                let store = Arc::clone(&store);
                #[cfg(test)]
                let forward_hold = Arc::clone(&forward_hold);
                let raw_tx = raw_tx.clone();
                let resources = owed.resources.clone();
                let goal = goal.clone();
                let goal_deferral = Arc::clone(&goal_deferral);
                let run_end = Arc::clone(&run_end);
                let work = work.clone();
                // A client that observes the hooks takes the work reports to them itself.
                let reporting_peer = params.tab.client_hooks.is_none().then(|| peer.clone());
                let autopilot = autopilot.clone();
                let host_events = host_events.clone();
                let plan_handoff = Arc::clone(&plan_handoff);
                async move {
                    // `asked` is the flush the envelope is recorded for, which a
                    // failed record lets go rather than hold it on the background's stop.
                    let forward = async |mut envelope: Envelope, asked: &mut Option<Sender<()>>| {
                        if (envelope.task.is_some() || envelope.run_id == BACKGROUND_EVENT_RUN_ID)
                            && !resources
                                .load()
                                .background
                                .as_ref()
                                .is_some_and(|tasks| tasks.owns_event(&envelope))
                        {
                            return;
                        }
                        record_subagent_goal_usage(&goal, &envelope);
                        if let Some(autopilot) = &autopilot {
                            record_subagent_autopilot_spend(autopilot, &envelope, &host_events);
                        }
                        record_aside_spend(&goal, autopilot.as_ref(), &envelope, &host_events);
                        // Before the deferral wakes the implement watch, so it sees the choice.
                        if let Some(plan) = plan_handoff.observe(&envelope) {
                            announce_host(&host_events, SessionStateChange::Plan { plan });
                        }
                        // Before the deferral wakes the settle watch, so it sees the run's end.
                        if let Some(hooks) = work.hooks() {
                            // What became of the run's group work lands in its busy period.
                            if let Some(peer) = reporting_peer.as_ref().and_then(PeerSlot::current)
                                && envelope.subagent.is_none()
                                && envelope.task.is_none()
                                && run_outcome(&envelope.event).is_some()
                            {
                                for report in peer.take_work_reports() {
                                    hooks.work_reported(report);
                                }
                            }
                            hooks.forwarded(&envelope, &goal);
                        }
                        goal_deferral.observe(&envelope);
                        let persistence_error = if let Some(store) = &mut *store.lock().await {
                            let error = store.record_event(&envelope).err();
                            store.withhold_untaken_title(&mut envelope.event);
                            error
                        } else {
                            None
                        };
                        let run_id = envelope.run_id;
                        if let Some(error) = &persistence_error {
                            warn!(run_id, %error, "{RECORD_FAILED}");
                        }
                        // The event goes before the error, which ends a client's turn, and both
                        // go before the background stop, which may wait on a busy database.
                        if let Some(envelope) = run_end.hold(envelope) {
                            let _ = raw_tx.send_async(envelope).await;
                        }
                        if let Some(error) = persistence_error {
                            let _ = raw_tx
                                .send_async(Envelope {
                                    event: AgentEvent::Error {
                                        message: format!("{PERSIST_FAILED}: {error}"),
                                    },
                                    subagent: None,
                                    run_id,
                                    task: None,
                                })
                                .await;
                            if let Some(background) = resources.load().background.clone() {
                                let mut released = usize::from(asked.take().is_some());
                                let stopped = future::or(
                                    background.stop(),
                                    let_flushes_go(&flush_rx, &mut released),
                                )
                                .await;
                                warn!(run_id, released, ?stopped, "{BACKGROUND_STOPPED}");
                            }
                        }
                    };
                    #[cfg(test)]
                    let passable = || forward_hold.passable();
                    #[cfg(not(test))]
                    let passable = || future::ready(());
                    while let Some(next) = next_forwarding(&agent_rx, &flush_rx, passable()).await {
                        match next {
                            Forwarding::Envelope(envelope) => forward(envelope, &mut None).await,
                            Forwarding::Flush(ack) => {
                                let mut asked = Some(ack);
                                for envelope in agent_rx.drain() {
                                    forward(envelope, &mut asked).await;
                                }
                                #[cfg(test)]
                                forward_hold.release();
                                if let Some(ack) = asked {
                                    let _ = ack.send(());
                                }
                            }
                        }
                    }
                }
            });
            let host_relay = host_events_feed.map(|events| {
                smol::spawn(serve_host_events(events, host_events.clone(), hook_wake_tx))
            });
            RunLoop {
                queue_rx,
                _render_host,
                _swaps_ended,
                _answers,
                goal_gate: params.tab.controller,
                client_hooks: params.tab.client_hooks,
                answer_rx,
                agent_tx,
                assembler,
                hook_rewake,
                hook_wake_rx,
                hooks,
                autopilot,
                autopilot_fallback,
                background,
                background_enabled,
                cancel_rx,
                cancels,
                changes,
                closed,
                code,
                events,
                #[cfg(test)]
                forward_hold,
                forwarder_flush,
                generations,
                goal,
                goal_deferral,
                held_resume,
                held_wakes,
                history,
                plugin_hooks,
                host_events,
                #[cfg(test)]
                idle_watch,
                live_mcp,
                live_model,
                mailbox,
                mode_route,
                model_rx,
                owed,
                params: LoopParams {
                    change_stores: params.change_stores,
                    initial_wd: params.initial_wd,
                    mcp_handle: params.mcp_handle,
                    mcp_start: params.mcp_start,
                    model_policy: params.model_policy,
                    session_id: params.session_id,
                    snapshots: params.snapshots,
                    thinking: params.thinking,
                    timeouts: params.timeouts,
                    tab: LoopTab {
                        adoptions: params.tab.adoptions,
                        announce_drain: params.tab.announce_drain,
                        changes: params.tab.changes,
                        model: params.tab.model,
                        peer_checkpoint: params.tab.peer_checkpoint,
                        shares_mcp: params.tab.shares_mcp,
                    },
                },
                peer,
                permissions,
                #[cfg(debug_assertions)]
                pick_hold,
                plan_handoff,
                prompted_plan,
                queue_tx,
                raw_tx,
                restore_error,
                resumed_checkin,
                run_end,
                run_notice,
                run_starts,
                run_tx,
                saved_run,
                selected,
                selection_news,
                session_queue,
                sidecars,
                stops_owed,
                store,
                subagent_cancels,
                swap_ledger,
                task_host,
                transition_rx,
                wait_fallback,
                work,
                work_stop,
                run_id: 0,
                continuation: None,
                run_epoch: 0,
                retry: DeliveryRetry::default(),
                owed_save: None,
                drain_mark: 0,
                owed_drain: None,
                last_run: None,
            }
            .run(event_forwarder, host_relay)
            .await;
        }
    };
    // Boxed, so the spawn hands down a pointer: a debug build copies the loop's future into
    // every frame of the executor's spawn, on the stack of the thread that starts the session.
    let looping = Box::pin(looping);
    #[cfg(debug_assertions)]
    let task = if picks_held {
        spawn_apart(looping)
    } else {
        smol::spawn(looping)
    };
    #[cfg(not(debug_assertions))]
    let task = smol::spawn(looping);

    Ok(InteractiveHandle {
        event_rx,
        events,
        run_rx,
        run_starts: host_run_starts,
        background,
        interrupted,
        restored: restored_interruption,
        resources,
        tool_names,
        queue: session_queue,
        open,
        answers,
        cancels,
        task_conversations,
        task_guidance,
        prompted_plan,
        choices,
        cancel_tx,
        subagent_cancels,
        model_tx,
        context,
        tools_preview,
        btw_prompt,
        shares,
        session_id: session_ref,
        session_lease,
        state_dir,
        permissions,
        saved_run,
        goal,
        hooks: live_hooks,
        hook_feed,
        mcp: live_mcp,
        #[cfg(test)]
        hook_events,
        work,
        autopilot,
        aside: Some(aside),
        host_events,
        autopilot_check,
        store: host_store,
        writer: host_writer,
        selection: host_selection,
        restore_guard: params.tab.restore_guard.clone(),
        vacate_hook: params.tab.vacate_hook.clone(),
        submission_refusal: host_submission_refusal,
        tab_reports,
        tab_driven: tab_routes,
        mode_route,
        work_stop,
        transition_tx,
        goal_deferral: host_goal_deferral,
        #[cfg(test)]
        pick_hold: host_pick_hold,
        #[cfg(test)]
        idle_watch: host_idle_watch,
        task,
    })
}

#[expect(
    clippy::large_enum_variant,
    reason = "a forwarding is taken apart as soon as it is made, so boxing its envelope would only allocate once per event"
)]
enum Forwarding {
    Envelope(Envelope),
    /// The loop asks for every envelope sent so far to be recorded, and
    /// hears back once they are.
    Flush(Sender<()>),
}

/// What the forwarder takes up next: an envelope once `passable` resolves, or
/// an ask to record all waiting. `None` once no envelope can come.
async fn next_forwarding(
    envelopes: &Receiver<Envelope>,
    flushes: &Receiver<Sender<()>>,
    passable: impl Future<Output = ()>,
) -> Option<Forwarding> {
    let envelope = async {
        passable.await;
        envelopes.recv_async().await.ok().map(Forwarding::Envelope)
    };
    let flush = async {
        match flushes.recv_async().await {
            Ok(ack) => Some(Forwarding::Flush(ack)),
            Err(_) => future::pending().await,
        }
    };
    future::or(envelope, flush).await
}

/// Where the loop goes from a turn that ends before a run does.
#[derive(PartialEq)]
enum Cut {
    NextTurn,
    Close,
}

/// What the loop keeps of the session's parameters.
struct LoopParams {
    change_stores: ChangeStores,
    initial_wd: PathBuf,
    mcp_handle: Option<McpHandle>,
    mcp_start: Option<McpStart>,
    model_policy: Arc<ModelPolicy>,
    session_id: SessionRef,
    snapshots: SnapshotsConfig,
    thinking: ThinkingConfig,
    timeouts: Timeouts,
    tab: LoopTab,
}

/// What the loop keeps of its tab's runtime.
struct LoopTab {
    adoptions: Broadcast<Adoption>,
    announce_drain: bool,
    changes: Option<RecorderSlot>,
    model: Option<Arc<ArcSwap<ModelSlot>>>,
    peer_checkpoint: bool,
    shares_mcp: bool,
}

/// What a pick says about the run it starts.
struct Picked {
    automatic: bool,
    keeps_route: bool,
    autopilots_run: bool,
    origin: Option<StartedBy>,
    woken: bool,
    resumes: bool,
    peer_woken: bool,
    delivering: bool,
    run_kind: RunKind,
}

impl Picked {
    fn new(next: &NextInput, resumed_checkin: bool) -> Self {
        let automatic = next.is_automatic();
        let keeps_route = next.keeps_route();
        let autopilots_run = match next {
            NextInput::GoalCheckin => resumed_checkin,
            NextInput::Implement => true,
            _ => false,
        };
        let origin = match next {
            NextInput::Prompt(_) => Some(StartedBy::User),
            _ if autopilots_run => Some(StartedBy::Autopilot),
            NextInput::GoalCheckin => Some(StartedBy::Goal),
            NextInput::Resume => Some(StartedBy::Resume),
            NextInput::Peer => Some(StartedBy::Mailbox),
            _ => None,
        };
        let woken = matches!(next, NextInput::Mailbox);
        let resumes = matches!(next, NextInput::Resume);
        // The run claims the peer messages itself, so it starts with nothing in hand.
        let peer_woken = matches!(next, NextInput::Peer);
        let delivering = matches!(next, NextInput::Hook);
        let run_kind = match next {
            NextInput::Prompt(prompts) if prompts.interrupting => RunKind::Initial,
            NextInput::Peer => RunKind::PeerWake,
            _ => RunKind::Queued,
        };
        Self {
            automatic,
            keeps_route,
            autopilots_run,
            origin,
            woken,
            resumes,
            peer_woken,
            delivering,
            run_kind,
        }
    }
}

/// What a run takes up beside its input: background task messages and the hook item it
/// claimed.
struct Deliveries {
    delivery: Option<BackgroundDelivery>,
    claim: Option<OutboxClaim>,
}

/// A session's loop: between runs it picks what the session takes up next, then runs it.
///
/// Fields drop in order, as the loop's locals did: the queue receiver, the render host, the
/// swaps and the answers first.
struct RunLoop {
    queue_rx: Arc<QueueReceiver>,
    _render_host: Option<RenderHost>,
    _swaps_ended: SwapsEnded,
    _answers: CloseAnswers,
    /// The front end that holds the goal's runs until it first spoke.
    goal_gate: Option<ControllerId>,
    client_hooks: Option<Arc<ClientHooks>>,
    answer_rx: Arc<AnswerBroker>,
    agent_tx: Sender<Envelope>,
    assembler: TurnAssembler,
    hook_rewake: Sender<()>,
    hook_wake_rx: Receiver<()>,
    hooks: Option<Arc<SdkHooks>>,
    autopilot: Option<AutopilotHandle>,
    autopilot_fallback: Option<(ModeResolver, bool)>,
    background: Option<BackgroundTasks>,
    background_enabled: bool,
    cancel_rx: Receiver<QueuePosition>,
    cancels: Arc<RunCancels>,
    changes: SessionChanges,
    closed: Receiver<()>,
    code: CodeSession,
    events: SessionEvents,
    #[cfg(test)]
    forward_hold: Arc<ForwardHold>,
    /// Has the forwarder record what a run sent before the run is staged.
    forwarder_flush: ForwarderFlush,
    generations: Arc<QueueGenerations>,
    goal: GoalHandle,
    goal_deferral: Arc<GoalDeferral>,
    held_resume: RestoredInterruption,
    held_wakes: WakeSuppression,
    history: History,
    plugin_hooks: Option<Arc<HookRelay>>,
    host_events: WeakSender<Envelope>,
    #[cfg(test)]
    idle_watch: Arc<IdleWatch>,
    live_mcp: Live<McpHandle>,
    live_model: Arc<ArcSwap<LiveModel>>,
    mailbox: Option<SessionMailbox>,
    mode_route: Arc<InteractiveModeRoute>,
    model_rx: Receiver<Model>,
    owed: OwedRuntimes,
    params: LoopParams,
    peer: PeerSlot,
    permissions: Arc<PermissionManager>,
    #[cfg(debug_assertions)]
    pick_hold: Arc<PickHold>,
    plan_handoff: Arc<PlanHandoff>,
    prompted_plan: Arc<ArcSwapOption<PlanTarget>>,
    queue_tx: QueueSender,
    raw_tx: EnvelopeSender,
    restore_error: Option<String>,
    resumed_checkin: bool,
    run_end: Arc<RunEndHold>,
    run_notice: HeldNotice,
    run_starts: RunStarts,
    run_tx: Sender<InteractiveRun>,
    saved_run: SavedRun,
    selected: Arc<StdMutex<Selected>>,
    selection_news: SelectionNews,
    session_queue: SessionQueue,
    sidecars: SessionSidecars,
    /// Puts back the stops a pick took that the run it claimed must still hear.
    stops_owed: Sender<QueuePosition>,
    store: Arc<Mutex<Option<SessionStore>>>,
    subagent_cancels: Arc<CancelMap<String>>,
    swap_ledger: Arc<SwapLedger>,
    /// What the tab's task continuations start on, which a tab's resume restarts work on too.
    task_host: Option<Arc<TaskHostContext>>,
    transition_rx: Receiver<TransitionRequest>,
    wait_fallback: Option<(ModeResolver, bool)>,
    work: SessionRuntimes,
    work_stop: WorkStop,
    run_id: u64,
    continuation: Option<(AgentMode, ThinkingConfig, bool)>,
    /// The control epoch the last run started under: a stop, an interrupt or a mode change
    /// since then calls its check-in off, as stopping work does in the TUI.
    run_epoch: u64,
    retry: DeliveryRetry,
    /// The run whose save failed after it took deliveries, settled once a save goes through.
    owed_save: Option<u64>,
    /// The run id the loop last started from.
    drain_mark: u64,
    /// The last run that ended since the queue was last seen empty.
    owed_drain: Option<u64>,
    /// The last run that started. An automatic pick that ran nothing still handed its id out,
    /// so a boundary can move `run_id` past it and `run_id - 1` need not be that run.
    last_run: Option<u64>,
}

impl RunLoop {
    /// Takes turns until the session closes, then stops its work and saves it.
    async fn run(mut self, event_forwarder: Task<()>, host_relay: Option<Task<()>>) {
        while self.turn().await != ControlFlow::Break(Cut::Close) {}
        self.shut_down(event_forwarder, host_relay).await;
    }

    /// Picks what the session takes up next and takes it up.
    async fn turn(&mut self) -> ControlFlow<Cut> {
        self.open_turn().await?;
        let (next, armed) = self.pick().await;
        let queue_rx = Arc::clone(&self.queue_rx);
        let mut queued_run = next
            .starts_run()
            .then(|| QueuedRun::start(&queue_rx, &next, self.generations.run_started()));
        // Bound after `queued_run`, so it is dropped first: a pick that runs nothing lets
        // its run go before the queue shows the session idle.
        let mut armed = armed;
        let mode_route = Arc::clone(&self.mode_route);
        let admission = mode_route.admission.lock().await;
        let _turn = mode_route.turn.lock().await;
        let queued = next.newest_item();
        if self.took_raced_stops(queued) {
            self.stop().await;
        }
        // While a move into plan waits, a plan prompt adopts it in `plan_start` once the work
        // stops, and a prompt stamped otherwise leaves it waiting.
        if !(mode_route.plan_pending() && matches!(next, NextInput::Prompt(_))) {
            self.adopt_mode().await;
        }
        let picked = Picked::new(&next, self.resumed_checkin);
        let mut batched = Vec::new();
        let mut keeps_stamp = false;
        let mut input = match next {
            NextInput::Prompt(prompts) => {
                let stamp = prompts.mode().cloned();
                let planning = stamp.as_ref().filter(|stamp| self.starts_in_plan(stamp));
                if let Some(stamp) = planning
                    && let Err(failure) = self.plan_start(stamp).await
                {
                    for (id, message_id) in prompts.taken {
                        announce_host(
                            &self.host_events,
                            AgentEvent::QueueItemRemoved {
                                id,
                                message_id,
                                failure: Some(failure.clone()),
                            },
                        );
                    }
                    return ControlFlow::Break(Cut::NextTurn);
                }
                keeps_stamp = planning.is_some()
                    || (mode_route.plan_pending()
                        && stamp.is_some_and(|stamp| !stamp.is_planning()));
                self.prompted(prompts, &mut batched)?
            }
            NextInput::Adopt(_) if self.work_stop.latch.refusal().is_some() => {
                self.queue_rx.finish_adoption();
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::Adopt(input) => {
                self.adopt(*input).await;
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::Closed => return ControlFlow::Break(Cut::Close),
            NextInput::PauseLifted | NextInput::PlanSettled => {
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::GoalKickoff => {
                self.kick_off_goal().await;
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::Stop => {
                self.stop().await;
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::RetrySave => {
                self.retry_save().await;
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::Compact { id, message_id, .. } => {
                self.compact(id, message_id, &mut armed, &mut queued_run)
                    .await;
                return ControlFlow::Break(Cut::NextTurn);
            }
            NextInput::Background => {
                let continuation = self.continued().await;
                let Some(background) = &self.background else {
                    return ControlFlow::Break(Cut::NextTurn);
                };
                match background.admission().await {
                    Ok(permit) => drop(permit),
                    Err(_) => return ControlFlow::Break(Cut::NextTurn),
                }
                automatic_input(&continuation, Vec::new())
            }
            NextInput::Mailbox | NextInput::Resume => {
                let continuation = self.continued().await;
                let woken = self
                    .mailbox
                    .as_ref()
                    .map(SessionMailbox::claim_wake)
                    .unwrap_or_default();
                automatic_input(&continuation, woken)
            }
            NextInput::Peer => automatic_input(&self.continued().await, Vec::new()),
            NextInput::GoalCheckin => self.check_in(picked.autopilots_run)?,
            NextInput::Implement => self.implement().await?,
            NextInput::Hook => self.hook_input()?,
            NextInput::Transition(request) => {
                let head = self.history.item_head();
                let cut = self.transition(request).await;
                if self.history.item_head() != head {
                    drop_held_turn(&self.held_resume, &self.store).await;
                }
                return ControlFlow::Break(cut);
            }
        };
        self.settle_input(&mut input, &mut batched, picked.automatic, keeps_stamp)
            .await;
        if let Some(queued_run) = &queued_run {
            queued_run.steer_in(input.mode.clone());
        }
        let started = Instant::now();
        let mut deliveries = self
            .take_deliveries(&mut input, &mut armed, picked.delivering)
            .await?;
        if picked.automatic
            && !picked.resumes
            && !picked.peer_woken
            && input.preamble.is_empty()
            && deliveries
                .delivery
                .as_ref()
                .is_none_or(|delivery| delivery.messages.is_empty())
        {
            return ControlFlow::Break(Cut::NextTurn);
        }
        let (keeps_route, run_kind) = (picked.keeps_route, picked.run_kind);
        let model_picked = self.take_pick().await;
        self.begin_run(&mut input, picked, started, &mut deliveries)
            .await;
        let input_mode = input.mode.clone();
        let input_reasoning = (input.thinking.clone(), input.fast);
        let session_plan = input.session_plan();
        let Some(run) = armed else {
            return ControlFlow::Break(Cut::NextTurn);
        };
        let stop = cancel_on_stop(&self.cancels, &run, &self.cancel_rx, queued);
        let cancel = run.token().clone();
        drop(admission);

        self.assembler.mcp_ready(&cancel).await;

        let event_tx = EventSender::new(self.agent_tx.clone(), self.run_id);
        let error_tx = event_tx.clone();
        self.assembler.adopt_settings();
        let prepared = match model_picked {
            Ok(()) => {
                self.prepare_turn(input, &mut batched, &input_mode, keeps_route)
                    .await
            }
            Err(error) => Err(error),
        };
        let turn = match prepared {
            Ok(turn) => turn,
            Err(error) => {
                error!(%error, "failed to prepare turn");
                let _ = error_tx.send(AgentEvent::Error {
                    message: error.user_message(),
                });
                queued_run
                    .iter_mut()
                    .for_each(|run| run.fail(&self.session_queue));
                stop.cancel().await;
                run.finish();
                self.cancel_rx.drain();
                self.work_stop.stop(self.background.as_ref()).await;
                self.last_run = Some(self.run_id);
                self.run_id += 1;
                return ControlFlow::Break(Cut::NextTurn);
            }
        };
        let result = self
            .run_turn(turn, batched, event_tx, &cancel, run_kind)
            .await;
        let (cancelled, held) = self.end_turn(run, stop, &cancel, &result).await;

        if let Err(ref e) = result {
            error!(error = %e, "agent error");
            let _ = error_tx.send(AgentEvent::Error {
                message: held.map_or_else(|| e.user_message(), held_notice),
            });
            if held.is_none() {
                queued_run
                    .iter_mut()
                    .for_each(|run| run.fail(&self.session_queue));
            }
        }

        let ended_badly = match &result {
            _ if cancelled && self.session_queue.stopping() => None,
            _ if cancelled => Some(WAKES_SUPPRESSED_STOP_REQUESTED),
            Ok(reason) => suppression_after_done(*reason),
            Err(_) => held.is_none().then_some(WAKES_SUPPRESSED_RUN_ERROR),
        };
        if let Some(reason) = ended_badly {
            change_wakes(&mut self.held_wakes, &self.host_events, |wakes| {
                wakes.suppress(reason);
            });
        }
        if cancelled && !self.session_queue.stopping() {
            drop_held_turn(&self.held_resume, &self.store).await;
        }

        self.save_run(
            &result,
            input_mode,
            input_reasoning,
            session_plan,
            deliveries,
            &error_tx,
        )
        .await;
        ControlFlow::Continue(())
    }

    /// Settles what changed since the last turn ended, or closes the loop.
    async fn open_turn(&mut self) -> ControlFlow<Cut> {
        if let Some(message) = self.restore_error.take() {
            let _ = EventSender::new(self.agent_tx.clone(), self.cancels.min_run_id())
                .send(AgentEvent::Error { message });
            return ControlFlow::Break(Cut::Close);
        }
        if self.run_id > self.drain_mark {
            self.owed_drain = Some(self.run_id - 1);
        }
        self.run_id = self.run_id.max(self.cancels.min_run_id());
        self.drain_mark = self.run_id;
        if self.params.tab.announce_drain
            && let Some(drained) = self.owed_drain
            && self.queue_rx.publish_if_empty(|| {
                EventSender::new(self.agent_tx.clone(), drained).try_send(AgentEvent::QueueDrained);
            })
        {
            self.owed_drain = None;
        }
        self.cancels.retire_below(self.run_id);
        if self.mode_route.adoption().is_some() {
            let _admission = self.mode_route.admission.lock().await;
            let _turn = self.mode_route.turn.lock().await;
            self.adopt_mode().await;
        }
        if self.background_enabled && self.closed.is_disconnected() {
            return ControlFlow::Break(Cut::Close);
        }
        ControlFlow::Continue(())
    }

    /// The session's work that can still finish, as a move into plan weighs it.
    fn work_test(&self) -> WorkTest<'_> {
        WorkTest {
            background: self.background.as_ref(),
            subagents: &self.subagent_cancels,
            mailbox: self.mailbox.as_ref(),
            wakes_deliver: self.background_enabled && !self.held_wakes.suppressed(),
        }
    }

    /// Adopts the mode change pending, with both route locks held, and in a session that adopts
    /// at once saves the mode now in force. A move into plan waits while the work outside plan
    /// can still finish, a prompt queued in another mode waits to run in it, or a stop failed.
    async fn adopt_mode(&self) {
        let route = &self.mode_route;
        if route.adoption().is_none()
            || (route.plan_pending()
                && self
                    .work_test()
                    .holds_adoption(&self.session_queue, &self.work_stop.latch))
        {
            return;
        }
        let before = self.selection_news.selection();
        if let Err(error) = route
            .adopt(
                &self.permissions,
                &self.work,
                &self.host_events,
                &self.assembler.shared_mode(),
            )
            .await
        {
            warn!(%error, "mode change could not be adopted");
        }
        self.selection_news.announce_change(&before);
        if route.policy == AdoptionPolicy::Immediate {
            save_mode_in_force(&self.store, &self.host_events).await;
        }
    }

    /// Whether prompts stamped `stamp` start in plan while the mode in force does not plan,
    /// in a session that adopts selections at once.
    fn starts_in_plan(&self, stamp: &AgentMode) -> bool {
        self.mode_route.policy == AdoptionPolicy::Immediate
            && self.mode_route.mode.load().is_some()
            && starts_in_plan(stamp, &self.assembler.shared_mode().load())
    }

    /// Puts plan in force as prompts stamped `stamp` start in it. It first stops the work
    /// outside plan that can still finish, and settles a stop that failed before, else moves
    /// into plan as an idle selection does. Says why the work did not stop.
    async fn plan_start(&self, stamp: &AgentMode) -> Result<(), String> {
        if self.work.plan_entry() == PlanEntry::Drain
            && (self.work_stop.latch.refusal().is_some() || self.work_test().finishing())
        {
            self.work_stop.stop_live(self.background.as_ref()).await?;
        } else if let Err(error) = self.work.enter_plan().await {
            warn!(%error, "the move into plan did not stop the session's work");
        }
        let in_force = self.assembler.shared_mode();
        let before = self.selection_news.selection();
        self.mode_route.put_in_force(
            self.mode_route.adoption().take(),
            &self.permissions,
            &self.host_events,
            &in_force,
        );
        in_force.store(Arc::new(stamp.clone()));
        self.selection_news.announce_change(&before);
        save_mode_in_force(&self.store, &self.host_events).await;
        Ok(())
    }

    /// Picks what the session takes up next, and arms the run it starts before anything
    /// awaits.
    async fn pick(&mut self) -> (NextInput, Option<ArmedRun>) {
        let (next, armed, reserved) = self.wait_for_pick().await;
        // The run takes the id held for it as it was picked, which a boundary opened
        // meanwhile comes after.
        if next.starts_run() {
            self.run_id = reserved;
        } else {
            self.cancels.release_claim();
        }
        // Armed before anything awaits: a cancel naming the run that
        // just ended stays stale, and one for the current run reaches
        // this one even before it is announced.
        let armed = armed.or_else(|| {
            next.starts_run().then(|| {
                #[cfg(debug_assertions)]
                self.pick_hold.hold();
                self.cancels.arm_as(self.run_id, next.is_automatic())
            })
        });
        (next, armed)
    }

    /// Whether the session's space is paused, or out of budget for the model a run nobody
    /// prompted takes.
    fn space_held(&self) -> bool {
        self.model_held(self.assembler.effective_model_slot())
    }

    /// Whether the session's space is paused, or out of budget for the model in `slot`.
    fn model_held(&self, slot: &ArcSwap<ModelSlot>) -> bool {
        held_back(&self.assembler.base().space, &slot.load().model).is_some()
    }

    /// Puts the model a host picked since the last run in force.
    async fn take_pick(&self) -> Result<(), AgentError> {
        let Some(selected) = self.model_rx.try_iter().last() else {
            return Ok(());
        };
        select_model(
            &self.assembler,
            &self.live_model,
            selected,
            (&self.params.model_policy, self.params.timeouts),
        )
        .await
    }

    /// Waits for the input the scheduler admits next, with the run it armed and the id held
    /// for that run.
    async fn wait_for_pick(&self) -> (NextInput, Option<ArmedRun>, u64) {
        let Self {
            queue_rx,
            goal_gate,
            client_hooks,
            answer_rx,
            agent_tx,
            assembler,
            hook_rewake,
            hook_wake_rx,
            hooks,
            autopilot,
            background,
            background_enabled,
            cancel_rx,
            cancels,
            closed,
            events,
            generations,
            goal,
            goal_deferral,
            held_resume,
            held_wakes,
            #[cfg(test)]
            idle_watch,
            live_model,
            mailbox,
            mode_route,
            owed,
            params,
            peer,
            #[cfg(debug_assertions)]
            pick_hold,
            plan_handoff,
            queue_tx,
            resumed_checkin,
            selected,
            session_queue,
            store,
            subagent_cancels,
            task_host,
            transition_rx,
            wait_fallback,
            work_stop,
            run_id,
            continuation,
            run_epoch,
            retry,
            owed_save,
            last_run,
            ..
        } = self;
        // A tab holds its goal's runs until it put its mode in force.
        let goal_mode_ready = || goal_gate.is_none_or(|gate| session_queue.heard_from(gate));
        let work = WorkTest {
            background: background.as_ref(),
            subagents: subagent_cancels,
            mailbox: mailbox.as_ref(),
            wakes_deliver: *background_enabled && !held_wakes.suppressed(),
        };
        // A prompt in plan would start in plan while the work outside plan can still finish,
        // which it waits for, as the TUI's Queue in Plan does.
        let gate_closed = || {
            mode_route.policy == AdoptionPolicy::Immediate
                && mode_route.mode.load().is_some()
                && !assembler.shared_mode().load().is_planning()
                && work_stop.latch.refusal().is_none()
                && work.finishing()
        };
        // What the scheduler weighs between runs: none is running, and
        // none waits on a person.
        let facts = || {
            let captured =
                SessionWork::capture(background.as_ref(), subagent_cancels.active_count());
            SessionFacts {
                // A prompt that waits for its controller to let the turn go, or for the work
                // outside plan, starts after the wakes that settle what holds it.
                prompt_waiting: queue_rx.has_claimable(gate_closed(), session_queue.turn_held()),
                // Mail a wake will deliver settles first, so a resumed turn never starts ahead
                // of a prompt the gate holds for it.
                quiescent: !captured.pending() && !work.mail_waits(),
                admission_blocked: session_queue.automatic_held()
                    || work_stop.latch.refusal().is_some(),
                paused: queue_tx.controller_paused(),
                suppressed: held_wakes.suppressed(),
                retry_pending: owed_save.is_some(),
                tasks_running: background
                    .as_ref()
                    .is_some_and(|tasks| tasks.active_count() > 0),
                ..SessionFacts::default()
            }
        };
        // A removal deciding whether the session leaves holds it, never refuses it.
        let admitted = |input: AutomaticInput| {
            !session_queue.vacating() && input.admits(&facts()) == Verdict::Start
        };
        // The TUI's check-in rule: the last run deferred its goal
        // evaluation, a resumed engagement owes one, or the goal's
        // wait on an outside change is over, the goal is still active,
        // nothing stopped the session since, and the scheduler admits it.
        let checkin_due = || {
            (*resumed_checkin
                || goal.wait_over()
                || last_run.is_some_and(|last| goal_deferral.deferred(last)))
                && cancels.epoch() == *run_epoch
                && goal_mode_ready()
                && (mode_route.policy == AdoptionPolicy::Deferred
                    || continuation.is_some()
                    || *resumed_checkin
                    || (goal.wait_over() && wait_fallback.is_some()))
                && goal.snapshot().is_some()
                && admitted(AutomaticInput::GoalCheckin)
        };
        // The first run a goal set while the session was busy owes, gated as its
        // check-in is.
        let kickoff_due =
            || goal.kickoff_pending() && goal_mode_ready() && admitted(AutomaticInput::GoalCheckin);
        let goal_waits = || {
            goal.wait_left().is_some_and(|left| !left.is_zero()) && cancels.epoch() == *run_epoch
        };
        // The plan the last run's review chose to implement, while
        // autopilot is still engaged, nothing stopped the session
        // since, and the scheduler admits it.
        let implement_due = || {
            autopilot.as_ref().is_some_and(AutopilotHandle::is_engaged)
                && last_run.is_some_and(|last| plan_handoff.chosen_by(last))
                && session_queue.implement_decided(*last_run)
                && cancels.epoch() == *run_epoch
                && !mode_route.plan_pending()
                && continuation.is_some()
                && admitted(AutomaticInput::Implement)
        };
        let wake_due = || admitted(AutomaticInput::Wake);
        let mailbox_due = || {
            mailbox.as_ref().is_some_and(SessionMailbox::wake_pending)
                && admitted(AutomaticInput::Wake)
        };
        let resume_due = || {
            held_resume.resume_owed()
                && (admitted(AutomaticInput::Resume)
                    || held_resume.limited() && admitted(AutomaticInput::Wake))
        };
        let peer_pending = || peer.current().is_some_and(|peer| peer.has_pending());
        let peer_due = || {
            peer.steward()
                .is_some_and(|steward| steward.peer().has_pending() && steward.takes_turns())
                && admitted(AutomaticInput::Peer)
        };
        // What keeps the session from settling, as its hooks see it.
        let settle_blockers = |hooks: &RunningHooks| {
            let work = SessionWork::capture(background.as_ref(), subagent_cancels.active_count());
            let completions = background
                .as_ref()
                .is_some_and(BackgroundTasks::has_pending);
            let wakes_deliver = *background_enabled && !held_wakes.suppressed();
            hooks.blockers(
                work_unsettles(&work, completions, wakes_deliver),
                [
                    (!queue_rx.is_empty()).then_some(SettleBlocker::PromptQueued),
                    peer_pending().then_some(SettleBlocker::PeerMessages),
                    mail_unsettles(
                        completions,
                        wakes_deliver,
                        mailbox.as_ref().is_some_and(SessionMailbox::wake_pending),
                    )
                    .then_some(SettleBlocker::MailboxWake),
                    (kickoff_due() || ((*background_enabled || *resumed_checkin) && checkin_due()))
                        .then_some(SettleBlocker::GoalCheckin),
                    (*background_enabled && goal_waits()).then_some(SettleBlocker::GoalWaiting),
                ]
                .into_iter()
                .flatten()
                .collect(),
            )
        };
        // A removal's hold keeps owed starts from counting as blockers, so the
        // hooks hear nothing new until the session stays.
        if let Some(hooks) = &hooks
            && client_hooks.is_none()
            && !session_queue.vacating()
        {
            let title = session_title(store).await;
            hooks.observe(&title, goal, settle_blockers(&hooks.shared));
        }
        // Each resolves once the scheduler admits its input, earlier ones first.
        // A prompt ends the backoff, so a save still owed after it retries at once.
        let retry_save = async {
            if owed_save.is_none() {
                return futures_lite::future::pending().await;
            }
            if let Some(at) = retry.retry_at() {
                Timer::at(at).await;
            }
            NextInput::RetrySave
        };
        let background_wake = async {
            match &background {
                Some(tasks) => {
                    let logged = StdMutex::new(None);
                    until_due(
                        || {
                            let due = tasks.has_pending() && wake_due();
                            let held = (!due)
                                .then(|| tasks.delivery_hold())
                                .filter(|delivery| delivery.claimed + delivery.unclaimed > 0)
                                .map(|delivery| HeldWake {
                                    delivery,
                                    facts: facts(),
                                    vacating: session_queue.vacating(),
                                    gates: session_queue.automatic_gates(),
                                });
                            log_held_wake(tasks, &logged, held);
                            due
                        },
                        goal_deferral,
                        goal,
                        Some(tasks),
                        subagent_cancels,
                    )
                    .await;
                    NextInput::Background
                }
                _ => futures_lite::future::pending().await,
            }
        };
        let mailbox_wake = async {
            let Some(mailbox) = &mailbox else {
                return futures_lite::future::pending().await;
            };
            loop {
                mailbox.woken().await;
                until_due(
                    || mailbox_due() || !mailbox.wake_pending(),
                    goal_deferral,
                    goal,
                    background.as_ref(),
                    subagent_cancels,
                )
                .await;
                if mailbox_due() {
                    break NextInput::Mailbox;
                }
            }
        };
        let peer_wake = async {
            loop {
                let moved = peer.changed();
                let Some(steward) = peer.steward() else {
                    moved.await;
                    continue;
                };
                let changed = steward.peer().notified();
                let held = steward.changed();
                steward.sync();
                steward.offer_work(admitted(AutomaticInput::Peer));
                if peer_due() {
                    break NextInput::Peer;
                }
                let polled = async {
                    if steward.peer().in_groups() {
                        Timer::after(WORK_POLL).await;
                    } else {
                        futures_lite::future::pending().await
                    }
                };
                futures_lite::future::or(
                    futures_lite::future::or(moved, futures_lite::future::or(changed, held)),
                    futures_lite::future::or(
                        polled,
                        until_due(
                            peer_due,
                            goal_deferral,
                            goal,
                            background.as_ref(),
                            subagent_cancels,
                        ),
                    ),
                )
                .await;
            }
        };
        let resume = async {
            // A tab's resume restarts the work as the host's tab does: on the session's
            // background tasks and task host as they are now, in its mode, reasoning and plan.
            held_resume
                .owed(|| {
                    let host = match task_host {
                        Some(host) => TaskHostContext::clone(host),
                        None => restart_host(
                            assembler,
                            work_model(
                                live_model,
                                params.tab.model.is_some(),
                                assembler.effective_model_slot(),
                            ),
                            answer_rx,
                        ),
                    };
                    let selection = RestartSelection {
                        route: Arc::clone(mode_route),
                        store: Arc::downgrade(store),
                    };
                    Some(task_restarter(
                        background.as_ref()?,
                        host,
                        agent_tx,
                        &owed.state_dir,
                        Arc::clone(selected),
                        Some(selection),
                    ))
                })
                .await;
            until_due(
                resume_due,
                goal_deferral,
                goal,
                background.as_ref(),
                subagent_cancels,
            )
            .await;
            NextInput::Resume
        };
        let goal_turn = async {
            until_due(
                || {
                    kickoff_due()
                        || implement_due()
                        || ((*background_enabled || *resumed_checkin) && checkin_due())
                },
                goal_deferral,
                goal,
                background.as_ref(),
                subagent_cancels,
            )
            .await;
            if kickoff_due() {
                NextInput::GoalKickoff
            } else if implement_due() {
                NextInput::Implement
            } else {
                NextInput::GoalCheckin
            }
        };
        let hook = async {
            let Some(hooks) = hooks.as_ref() else {
                return futures_lite::future::pending().await;
            };
            if let Some(client) = &client_hooks {
                // The client observes the session, so its word and runtime news say
                // when an item may take its turn.
                loop {
                    let changed = client.listen();
                    if client.ready()
                        && !session_queue.vacating()
                        && queue_rx.is_empty()
                        && hooks.shared.due()
                    {
                        return NextInput::Hook;
                    }
                    futures_lite::future::or(changed, async {
                        if hook_wake_rx.recv_async().await.is_err() {
                            futures_lite::future::pending::<()>().await;
                        }
                    })
                    .await;
                }
            }
            // Runtime news, or blockers the runtime has not heard. While a removal holds
            // the session, the news waits for the run after it stays.
            futures_lite::future::or(
                async {
                    if hook_wake_rx.recv_async().await.is_err() {
                        futures_lite::future::pending::<()>().await;
                    }
                    if session_queue.vacating() {
                        let _ = hook_rewake.try_send(());
                        futures_lite::future::pending::<()>().await;
                    }
                },
                until_due(
                    || {
                        !session_queue.vacating()
                            && hooks.shared.changes(&settle_blockers(&hooks.shared))
                    },
                    goal_deferral,
                    goal,
                    background.as_ref(),
                    subagent_cancels,
                ),
            )
            .await;
            NextInput::Hook
        };
        // While the space is paused or out of budget nothing starts by itself, and group work
        // the session was offered goes back to the members that can do it. Its peers still hear
        // of a mode a person changes.
        let held = || {
            let held = self.space_held();
            if held && let Some(steward) = peer.steward() {
                steward.sync();
                steward.offer_work(false);
            }
            held
        };
        // A front end that selects its own mode does so before any run it did not prompt starts,
        // so none starts in a mode it is about to replace.
        let scheduled = async {
            mode_route.front_end_selected().await;
            hold::opened(held).await;
            let next = futures_lite::future::or(
                futures_lite::future::or(
                    background_wake,
                    futures_lite::future::or(mailbox_wake, peer_wake),
                ),
                futures_lite::future::or(resume, futures_lite::future::or(goal_turn, hook)),
            )
            .await;
            if !held() {
                return next;
            }
            // Only the news behind a hook's turn is gone once it is picked.
            if matches!(next, NextInput::Hook) {
                let _ = hook_rewake.try_send(());
            }
            NextInput::PauseLifted
        };
        // The id the run picked next takes, held as it is picked and let go when
        // nothing is.
        let reserved = AtomicU64::new(*run_id);
        let reserve = || {
            cancels
                .reserve_claim(*run_id, events.first_run_id())
                .inspect(|claimed| reserved.store(*claimed, Ordering::Relaxed))
                .is_some()
        };
        let release = || {
            cancels.release_claim();
            reserved.store(*run_id, Ordering::Relaxed);
        };
        // Picked and armed under the queue's dispatch lock, so a goal admitted
        // meanwhile finds the picked run current instead of naming the id it takes.
        let automatic_run = async {
            let mut retry_save = pin!(retry_save);
            let mut scheduled = pin!(scheduled);
            futures_lite::future::poll_fn(|cx| {
                let _dispatch = queue_tx.lock_dispatch();
                let polled = match retry_save.as_mut().poll(cx) {
                    // The swap behind the boundary opened last is taken up first, and a
                    // boundary opened before the picked run is armed comes after it.
                    Poll::Pending if reserve() => scheduled.as_mut().poll(cx),
                    polled => polled,
                };
                match polled {
                    Poll::Ready(next) if next.starts_run() => {
                        queue_rx.mark_picked_run_locked();
                        #[cfg(debug_assertions)]
                        pick_hold.hold();
                        let armed =
                            cancels.arm_as(reserved.load(Ordering::Relaxed), next.is_automatic());
                        Poll::Ready((next, Some(armed)))
                    }
                    polled => {
                        release();
                        // Polled last, so pending here leaves the loop nothing to take up.
                        #[cfg(test)]
                        if polled.is_pending() {
                            idle_watch.waiting();
                        }
                        polled.map(|next| (next, None))
                    }
                }
            })
            .await
        };
        // A move into plan that waited on the work outside plan, once that work finished and
        // no prompt queued in another mode waits, or a gate that held a prompt in plan, once it
        // opens.
        let gate_was_closed = gate_closed();
        let plan_settles = || {
            (mode_route.plan_pending() && !work.holds_adoption(session_queue, &work_stop.latch))
                || (gate_was_closed && !gate_closed())
        };
        let plan_settled = async {
            loop {
                let routed = mode_route.changed.listen();
                let shells = background.as_ref().map(|tasks| tasks.shells().listen());
                if plan_settles() {
                    return NextInput::PlanSettled;
                }
                futures_lite::future::or(
                    futures_lite::future::or(
                        until_due(
                            plan_settles,
                            goal_deferral,
                            goal,
                            background.as_ref(),
                            subagent_cancels,
                        ),
                        routed,
                    ),
                    async {
                        match shells {
                            Some(shells) => shells.await,
                            None => futures_lite::future::pending().await,
                        }
                    },
                )
                .await;
            }
        };
        // No turn waits for a background shell, so a pause stops it from here. The space is
        // looked at only while one runs.
        let paused_shells = async {
            let Some(tasks) = background else {
                return future::pending().await;
            };
            loop {
                let changed = tasks.listen();
                let paused = async {
                    if tasks.running_shells().is_empty() {
                        future::pending::<()>().await;
                    }
                    hold::paused(&assembler.base().space).await;
                    true
                };
                let moved = async {
                    changed.await;
                    false
                };
                if future::or(paused, moved).await {
                    tasks.cancel_shells().await;
                }
            }
        };
        let plan_settled = future::or(plan_settled, paused_shells);
        let (next, armed) = futures_lite::future::or(
            async {
                if cancel_rx.recv_async().await.is_err() {
                    futures_lite::future::pending::<()>().await;
                }
                (NextInput::Stop, None)
            },
            futures_lite::future::or(async { (plan_settled.await, None) }, async {
                // What follows a run reaches the runtime after the run's end does. A run the
                // client announced before this loop claimed its prompt is not one to wait out.
                if let Some(hooks) = &hooks {
                    until_due(
                        || !hooks.shared.running() || Some(hooks.shared.last_run()) != *last_run,
                        goal_deferral,
                        goal,
                        background.as_ref(),
                        subagent_cancels,
                    )
                    .await;
                }
                futures_lite::future::or(
                    async {
                        let claimed = next_claim(
                            queue_rx,
                            session_queue,
                            closed,
                            || queue_tx.controller_paused(),
                            // A goal's run also waits for the tab to put its mode in force.
                            || session_queue.automatic_held() || !goal_mode_ready(),
                            gate_closed,
                            // Until the swap behind the boundary the client opened last
                            // is taken up, no run starts, and a boundary opened before
                            // the claimed run is armed comes after it.
                            || {
                                #[cfg(debug_assertions)]
                                pick_hold.hold_claim();
                                reserve().then(|| generations.current())
                            },
                            release,
                        )
                        .await;
                        (claimed, None)
                    },
                    futures_lite::future::or(
                        async {
                            match transition_rx.recv_async().await {
                                Ok(request) => (NextInput::Transition(request), None),
                                Err(_) => futures_lite::future::pending().await,
                            }
                        },
                        automatic_run,
                    ),
                )
                .await
            }),
        )
        .await;
        (next, armed, reserved.into_inner())
    }

    /// The first of the prompts the queue handed over, with the rest batched behind it.
    fn prompted(
        &mut self,
        prompts: QueuedPrompts,
        batched: &mut Vec<AgentInput>,
    ) -> ControlFlow<Cut, AgentInput> {
        let mut inputs = prompts
            .announce(&EventSender::new(self.agent_tx.clone(), self.run_id))
            .into_iter();
        let Some(input) = inputs.next() else {
            return ControlFlow::Break(Cut::NextTurn);
        };
        batched.extend(inputs);
        if let Some(hooks) = &self.hooks {
            hooks.handle().signal(SessionSignal::HumanInput);
        }
        if let Some(background) = &self.background
            && !iter::once(&input)
                .chain(batched.iter())
                .all(is_automatic_input)
        {
            background.rearm();
        }
        change_wakes(
            &mut self.held_wakes,
            &self.host_events,
            WakeSuppression::clear,
        );
        self.retry.clear();
        ControlFlow::Continue(input)
    }

    /// Puts the selection a client settled on in force without a run.
    async fn adopt(&mut self, input: AgentInput) {
        let picked = self.take_pick().await;
        let Self {
            queue_rx,
            assembler,
            history,
            params,
            sidecars,
            ..
        } = self;
        let adopted = match picked {
            Ok(()) => assembler.adopt_selection(&input).await,
            Err(error) => Err(error),
        };
        match adopted {
            Ok(slot) => {
                sidecars.publish(assembler, history, &slot);
                queue_rx.set_execution_mode(input.mode);
            }
            Err(error) => warn!(
                %error,
                planning = input.mode.is_planning(),
                model = %assembler.model_slot().load().model.spec(),
                "failed to adopt the settled selection"
            ),
        }
        params.tab.adoptions.publish(&Adoption::new(
            AgentMode::clone(&assembler.shared_mode().load()),
            &assembler.model_slot().load(),
        ));
        queue_rx.finish_adoption();
    }

    /// Queues the first run a goal set while the session was busy owes. While a move into plan
    /// waits, it runs in the mode in force, as the run it would have been had the goal waited
    /// for nothing.
    async fn kick_off_goal(&self) {
        let deferred = self.mode_route.policy == AdoptionPolicy::Deferred;
        let plan = if deferred {
            unprompted_plan(&self.mode_route, &self.store).await
        } else {
            None
        };
        let in_force = self
            .mode_route
            .plan_pending()
            .then(|| AgentMode::clone(&self.assembler.shared_mode().load()));
        let _dispatch = self.queue_tx.lock_dispatch();
        if let Some(active) = self.goal.snapshot().filter(|active| active.kickoff_pending) {
            let mut kickoff = goal_kickoff_input(&active.condition);
            // A tab drafts the kickoff in the mode selected, as the prompt it stands for: the
            // queue routes it to the one picked, and before any pick it is the one in force.
            // It plans in the plan the tab named last.
            if deferred {
                kickoff.mode = AgentMode::clone(&self.assembler.shared_mode().load());
                kickoff.plan = plan;
            }
            let queued = match in_force {
                Some(mode) => {
                    kickoff.mode = mode;
                    self.session_queue.push(QueueItem::prepared(
                        kickoff,
                        self.session_queue.generations().current(),
                        PromptAdmission::Queue,
                        None,
                    ))
                }
                None => self.session_queue.prompt(kickoff),
            };
            // A removal that fenced the queue since leaves the kickoff owed for
            // when the session stays.
            if !matches!(queued, Err(ControlError::BeingRemoved)) {
                self.goal.take_kickoff();
            }
        }
    }

    /// Takes the stops that raced the pick of `queued`: sent before it was queued, they were
    /// meant for the idle session, and the run that takes it must never hear them. Says whether
    /// any did. The rest wait for that run.
    fn took_raced_stops(&self, queued: Option<QueueItemId>) -> bool {
        let Some(queued) = queued.filter(|_| !self.cancel_rx.is_empty()) else {
            return false;
        };
        let mut raced = false;
        for seen in self.cancel_rx.drain() {
            if queued.queued_since(seen) {
                raced = true;
            } else {
                let _ = self.stops_owed.send(seen);
            }
        }
        raced
    }

    /// Stops the session's work between runs, and holds its wakes and drops the turn it owes
    /// unless the stop closes the session: a session closed with its process wakes on the next
    /// load as it would have.
    async fn stop(&mut self) {
        let Self {
            background,
            cancels,
            goal,
            held_resume,
            held_wakes,
            host_events,
            peer,
            raw_tx,
            session_queue,
            store,
            work_stop,
            run_id,
            ..
        } = self;
        cancels.bump_epoch();
        goal.end_wait();
        if !session_queue.stopping() {
            change_wakes(held_wakes, host_events, |wakes| {
                wakes.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
            });
            drop_held_turn(held_resume, store).await;
        }
        let barrier = store.lock().await.as_mut().map(|store| {
            held_wakes.save(&mut store.session.meta);
            store.barrier()
        });
        if let Some(barrier) = barrier
            && let Err(error) = barrier.acked().await
        {
            let _ = EventSender::new(raw_tx.clone(), *run_id).send(AgentEvent::Error {
                message: format!("{PERSIST_FAILED}: {error}"),
            });
        }
        work_stop.stop(background.as_ref()).await;
        if let Some(steward) = peer.steward() {
            steward.rest(&session_title(store).await, held_wakes.suppressed());
        }
    }

    /// Retries the save a run owes.
    async fn retry_save(&mut self) {
        let Self {
            assembler,
            background,
            history,
            peer,
            permissions,
            raw_tx,
            saved_run,
            store,
            work_stop,
            retry,
            owed_save,
            ..
        } = self;
        let Some(owed_run) = owed_save.take() else {
            return;
        };
        let staged = store.lock().await.as_mut().map(|store| {
            store.stage_run(
                saved_run,
                history,
                assembler.model_slot().load().model.spec(),
                permissions,
            )
        });
        let saved = match staged {
            Some(staged) => store_run(staged, owed_run)
                .await
                .map_err(|error| error.to_string()),
            None => Err(SESSION_DATABASE_UNAVAILABLE.to_owned()),
        };
        match saved {
            Ok(()) => {
                settle_saved_delivery(
                    background.as_ref(),
                    peer.current().as_ref(),
                    history,
                    retry,
                    &EventSender::new(raw_tx.clone(), owed_run),
                    work_stop,
                )
                .await;
            }
            Err(error) => {
                owe_save(retry, &error, &work_stop.reports);
                *owed_save = Some(owed_run);
            }
        }
    }

    /// Compacts the conversation between runs, as the queue item `id` asked.
    async fn compact(
        &mut self,
        id: QueueItemId,
        message_id: Option<MessageId>,
        armed: &mut Option<ArmedRun>,
        queued_run: &mut Option<QueuedRun<'_>>,
    ) {
        let picked = self.take_pick().await;
        let Self {
            agent_tx,
            assembler,
            background,
            cancel_rx,
            cancels,
            forwarder_flush,
            goal,
            history,
            mode_route,
            params,
            permissions,
            saved_run,
            selected,
            session_queue,
            sidecars,
            store,
            wait_fallback,
            work_stop,
            run_id,
            continuation,
            last_run,
            ..
        } = self;
        let compaction_run = *run_id;
        let event_tx = EventSender::new(agent_tx.clone(), *run_id);
        *last_run = Some(*run_id);
        *run_id += 1;
        assembler.adopt_settings();
        if let Err(error) = picked {
            let _ = event_tx.send(AgentEvent::Error {
                message: error.user_message(),
            });
            return;
        }
        let (stored_mode, stored_plan) = stored_selection(store).await;
        let mode = mode_route
            .mode
            .load_full()
            .map(|mode| (*mode).clone())
            .or_else(|| continuation.as_ref().map(|(mode, _, _)| mode.clone()))
            .or_else(|| wait_fallback.as_ref().map(|(mode, _)| mode()))
            .or(stored_mode)
            .unwrap_or(AgentMode::Build);
        let (thinking, fast) = match &continuation {
            Some((_, thinking, fast)) => (thinking.clone(), *fast),
            None => {
                let selected = lock_selected(selected);
                (selected.reasoning.thinking.clone(), selected.reasoning.fast)
            }
        };
        let options = RequestOptions {
            thinking,
            fast,
            ..Default::default()
        };
        let plan = mode.plan_target().or(stored_plan);
        // A client that hands over its model slot holds its pick there until a
        // run of its own takes it up, so a compaction stays on the route in force.
        let route = if params.tab.model.is_some() {
            Ok(Selection::settled(assembler).route)
        } else {
            assembler.route(&mode, false).await
        };
        let route = match route {
            Ok(route) => route,
            Err(error) => {
                let _ = event_tx.send(AgentEvent::Error {
                    message: error.user_message(),
                });
                return;
            }
        };
        let Some(compaction) = armed.take() else {
            return;
        };
        if let Some(message_id) = message_id {
            let _ = event_tx.send(AgentEvent::QueueCompactStarted { id, message_id });
        }
        let stop = cancel_on_stop(cancels, &compaction, cancel_rx, Some(id));
        let cache_warmer = sidecars.cache_warmer();
        let space = assembler.base().space.clone();
        let (trigger, token) = compaction.token().child();
        let compacting = compact_between_runs(
            assembler,
            history,
            Compaction {
                event_tx: &event_tx,
                goal,
                retry_now: &cancels.control().retry_now,
                cache_warmer: &cache_warmer,
                selection: Selection {
                    route,
                    mode,
                    plan,
                    options,
                },
            },
            &token,
        );
        let (compacted, pause) = hold::until_paused(&space, trigger, compacting).await;
        let compacted = hold::settled(compacted, pause, compaction.token().is_cancelled());
        stop.cancel().await;
        compaction.finish();
        let (usage, compacted) = match compacted {
            Ok(usage) => (usage, Ok(())),
            Err(error) => (TokenUsage::default(), Err(error)),
        };
        if let Some(message_id) = message_id {
            let _ = event_tx.send(AgentEvent::QueueCompactFinished {
                id,
                message_id,
                outcome: CompactOutcome::of(&compacted),
            });
        }
        if let Err(error) = compacted {
            if matches!(error, AgentError::Cancelled) {
                let _ = event_tx.send(AgentEvent::Done {
                    usage,
                    num_turns: 1,
                    reason: DoneReason::Cancelled,
                });
            } else {
                error!(%error, "compaction failed");
                let _ = event_tx.send(AgentEvent::Error {
                    message: error.user_message(),
                });
                // A limit that passes leaves the queue and the session's work alone.
                if matches!(&error, AgentError::Refused(refusal) if refusal.is_temporary()) {
                    return;
                }
                queued_run
                    .iter_mut()
                    .for_each(|run| run.fail(session_queue));
            }
            cancel_rx.drain();
            work_stop.stop(background.as_ref()).await;
            return;
        }
        sidecars.after_compaction(assembler, history);
        forwarder_flush.flushed().await;
        let staged = store.lock().await.as_mut().map(|store| {
            store.stage_run(
                saved_run,
                history,
                assembler.model_slot().load().model.spec(),
                permissions,
            )
        });
        if let Some(staged) = staged
            && let Err(error) = store_run(staged, compaction_run).await
        {
            let _ = event_tx.send(AgentEvent::Error {
                message: format!("{PERSIST_FAILED}: {error}"),
            });
            return;
        }
        let _ = event_tx.send(AgentEvent::Done {
            usage,
            num_turns: 1,
            reason: DoneReason::EndTurn,
        });
    }

    /// The mode and reasoning the last prompted run set, else the session's resting ones.
    async fn continued(&self) -> (AgentMode, ThinkingConfig, bool) {
        match &self.continuation {
            Some(continuation) => continuation.clone(),
            None => resting_continuation(&self.store, &self.selected).await,
        }
    }

    /// The input of a goal's check-in.
    fn check_in(&self, autopilots_run: bool) -> ControlFlow<Cut, AgentInput> {
        let Self {
            assembler,
            autopilot_fallback,
            goal,
            goal_deferral,
            mode_route,
            params,
            wait_fallback,
            continuation,
            last_run,
            ..
        } = self;
        let deferred = last_run.is_some_and(|last| goal_deferral.deferred(last));
        let waited = goal.wait_over() && !deferred;
        let resumed = autopilot_fallback
            .as_ref()
            .filter(|_| autopilots_run)
            .or(wait_fallback.as_ref().filter(|_| waited))
            .map(|(mode, fast)| (mode(), params.thinking.clone(), *fast));
        // A session that defers selections checks in on the mode in force.
        let drafted = (mode_route.policy == AdoptionPolicy::Deferred)
            .then(|| {
                let in_force = AgentMode::clone(&assembler.shared_mode().load());
                (in_force, params.thinking.clone(), false)
            })
            .or_else(|| continuation.clone())
            .or(resumed);
        let (Some(continuation), Some(active)) = (drafted, goal.snapshot()) else {
            return ControlFlow::Break(Cut::NextTurn);
        };
        let checkin = if waited {
            agent::goal_wait_message(&active.condition)
        } else {
            agent::goal_checkin_message(&active.condition)
        };
        ControlFlow::Continue(automatic_input(
            &continuation,
            vec![Message::synthetic(checkin)],
        ))
    }

    /// The input of the run that implements the plan the last run's review chose.
    async fn implement(&self) -> ControlFlow<Cut, AgentInput> {
        let Self {
            session_queue,
            mode_route,
            plan_handoff,
            selection_news,
            continuation,
            last_run,
            ..
        } = self;
        let chosen = last_run.and_then(|last| plan_handoff.take(last));
        let mut input = if let Some(opening) = session_queue.take_implement() {
            let (Some(continuation), Some(opening)) = (&continuation, opening) else {
                return ControlFlow::Break(Cut::NextTurn);
            };
            automatic_input(continuation, vec![opening])
        } else {
            let (Some(continuation), Some((seq, plan))) = (&continuation, chosen) else {
                return ControlFlow::Break(Cut::NextTurn);
            };
            let plan = plan::held_plan(plan).await;
            automatic_input(continuation, vec![implement_message(seq, &plan)])
        };
        let before = selection_news.selection();
        mode_route.mode.store(Some(Arc::new(AgentMode::Build)));
        selection_news.announce_change(&before);
        input.mode = AgentMode::Build;
        ControlFlow::Continue(input)
    }

    /// The input of the run that takes the session's due hook item.
    fn hook_input(&self) -> ControlFlow<Cut, AgentInput> {
        let Self {
            queue_rx,
            client_hooks,
            hooks,
            params,
            continuation,
            ..
        } = self;
        let Some(hooks) = &hooks else {
            return ControlFlow::Break(Cut::NextTurn);
        };
        if !queue_rx.is_empty()
            || !hooks.shared.due()
            || client_hooks.as_ref().is_some_and(|client| !client.ready())
        {
            return ControlFlow::Break(Cut::NextTurn);
        }
        ControlFlow::Continue(match &continuation {
            Some(continuation) => automatic_input(continuation, Vec::new()),
            None => automatic_input(&hooks.fallback(&params.thinking), Vec::new()),
        })
    }

    /// Takes up a transition a client or the runtime asked for between runs.
    async fn transition(&mut self, request: TransitionRequest) -> Cut {
        let Self {
            queue_rx,
            agent_tx,
            assembler,
            hooks,
            background,
            cancels,
            changes,
            code,
            events,
            history,
            live_mcp,
            live_model,
            owed,
            params,
            peer,
            permissions,
            session_queue,
            sidecars,
            store,
            subagent_cancels,
            swap_ledger,
            run_id,
            ..
        } = self;
        let handed = match &request {
            TransitionRequest::Swap(handed) => Some(match &handed.swap {
                Swap::Local { cwd, .. } => (true, Some(cwd.clone())),
                Swap::Profile(_) => (false, None),
                Swap::History { .. } => (true, None),
            }),
            _ => None,
        };
        if let Some((moves_on, moved_to)) = handed {
            // A client's swap moves on from the conversation or the workspace a
            // revert was previewed in, as the runtime's own transitions do.
            if moves_on {
                changes.release_preview().await;
            }
            // A client that moved the session itself leaves its record to the
            // runtime.
            if let Some(cwd) = moved_to {
                let moved = match &mut *store.lock().await {
                    Some(store) => Some(
                        store
                            .move_local(&cwd, &params.change_stores, &params.snapshots)
                            .await,
                    ),
                    None => None,
                };
                match moved {
                    Some(Ok(moved)) => *changes = moved,
                    Some(Err(error)) => {
                        let _ =
                            EventSender::new(agent_tx.clone(), *run_id).send(AgentEvent::Error {
                                message: format!("{PERSIST_FAILED}: {error}"),
                            });
                    }
                    None => {}
                }
            }
        }
        let owed_at = match &request {
            TransitionRequest::Swap(handed) => {
                let relocated = match &handed.swap {
                    Swap::Local { cwd, .. } => {
                        params.initial_wd.clone_from(cwd);
                        // What the boundary starts works where the session moves.
                        assembler.rebind_local(cwd, None);
                        peer.relocate(cwd);
                        true
                    }
                    _ => false,
                };
                handed.runtimes.is_none().then_some(relocated)
            }
            _ => Some(false),
        };
        if let Some(relocated) = owed_at {
            owed.start(assembler, background).await;
            owed.restart_hooks(
                hooks,
                peer.current().as_ref(),
                params.initial_wd.clone(),
                relocated,
            )
            .await;
        }
        let mut live = LiveSession {
            session_id: Some(params.session_id.id()),
            assembler,
            sidecars,
            history,
            code,
            cancels,
            queue: session_queue,
            events,
            errors: agent_tx.clone().into(),
        };
        let (transition, reply) = match request {
            TransitionRequest::Rewind { message, response } => {
                let saving = Saving {
                    model_spec: live.assembler.model_slot().load().model.spec(),
                    permissions,
                };
                let rewound = if !queue_rx.is_empty() {
                    Err(RewindError::PromptsWaiting)
                } else if let Some(store) = &mut *store.lock().await {
                    changes.release_preview().await;
                    store.rewind_before(live.history, message, saving).await
                } else {
                    Err(RewindError::Unstored)
                };
                let rewound = match rewound {
                    Ok((before, history, report)) => {
                        live.transition(Swap::History {
                            history,
                            model: None,
                        })
                        .await;
                        Ok((before, report))
                    }
                    Err(error) => Err(error),
                };
                let _ = response.send(rewound);
                return Cut::NextTurn;
            }
            TransitionRequest::Revert { action, response } => {
                let restored = if !queue_rx.is_empty() {
                    Err(RewindError::PromptsWaiting)
                } else if let Some(store) = &mut *store.lock().await {
                    let saving = Saving {
                        model_spec: live.assembler.model_slot().load().model.spec(),
                        permissions,
                    };
                    match action {
                        RevertAction::Revert { at, mode } => {
                            store
                                .revert(changes, &params.snapshots, &at, mode, saving)
                                .await
                        }
                        RevertAction::Unrevert => store.unrevert(changes, saving).await,
                    }
                } else {
                    Err(RewindError::Unstored)
                };
                let restored = match restored {
                    Ok((outcome, history, report)) => {
                        if let Some(history) = history {
                            live.transition(Swap::History {
                                history,
                                model: None,
                            })
                            .await;
                        }
                        Ok((outcome, report))
                    }
                    Err(error) => Err(error),
                };
                let _ = response.send(restored);
                return Cut::NextTurn;
            }
            TransitionRequest::Apply { transition, reply } => (transition, reply),
            TransitionRequest::Profile {
                boundary,
                name,
                profile,
            } => {
                switch_profile(&mut live, store, boundary, &name, profile).await;
                return Cut::NextTurn;
            }
            TransitionRequest::Swap(swap) => {
                Box::pin(live.take_up(*swap)).await;
                swap_ledger.took_up();
                return Cut::NextTurn;
            }
        };
        let (transition, held) = transition.into_held();
        match transition {
            Transition::Restore {
                history: items,
                rewrite_generation,
                model,
            } => {
                let model_spec = model.as_ref().map_or_else(
                    || live.assembler.model_slot().load().model.spec(),
                    |slot| slot.model.spec(),
                );
                changes.release_preview().await;
                let restored = match History::restored(items) {
                    Ok(restored) => match &mut *store.lock().await {
                        Some(store) => store
                            .restore(
                                restored,
                                rewrite_generation,
                                None,
                                Saving {
                                    model_spec,
                                    permissions,
                                },
                            )
                            .await
                            .map_err(|error| {
                                ControlError::Failed(format!("{PERSIST_FAILED}: {error}"))
                            }),
                        None => Err(ControlError::Failed(
                            SESSION_DATABASE_UNAVAILABLE.to_owned(),
                        )),
                    },
                    Err(error) => Err(ControlError::Failed(error.to_string())),
                };
                let receipt = match restored {
                    Ok(history) => {
                        if let Some(slot) = &model {
                            live_model.store(Arc::new((
                                Arc::clone(&slot.provider),
                                Arc::new(slot.model.clone()),
                            )));
                        }
                        Ok(live.transition(Swap::History { history, model }).await)
                    }
                    Err(error) => Err(error),
                };
                reply.send(receipt);
            }
            Transition::Profile { name, profile } => {
                let boundary = live.open_boundary();
                reply.send(Ok(switch_profile(
                    &mut live, store, boundary, &name, profile,
                )
                .await));
            }
            Transition::Rebind(target) | Transition::HeldRebind { target, .. } => {
                let WorkspaceRebindTarget::Local {
                    cwd,
                    permissions: config,
                } = *target;
                if !queue_rx.is_empty() || subagent_cancels.active_count() > 0 {
                    reply.send(Err(ControlError::Failed(LOCAL_CD_BUSY.into())));
                    return Cut::NextTurn;
                }
                // Boxed: inline, these futures grow the session loop's future
                // past an ACP session thread's stack.
                let held_background = held.and_then(TransitionHold::into_background);
                let moved = Box::pin(async {
                    let _background =
                        prepare_background_transition(background.as_ref(), held_background)
                            .await
                            .map_err(ControlError::Failed)?;
                    let moved = match &mut *store.lock().await {
                        Some(store) if store.session.meta.pending_revert.is_some() => {
                            Err(LOCAL_CD_REVERT_PENDING.to_owned())
                        }
                        Some(store) => store
                            .move_local(&cwd, &params.change_stores, &params.snapshots)
                            .await
                            .map_err(|error| format!("{PERSIST_FAILED}: {error}")),
                        None => Err(SESSION_DATABASE_UNAVAILABLE.to_owned()),
                    }
                    .map_err(ControlError::Failed)?;
                    changes.release_preview().await;
                    *changes = moved;
                    permissions.set_project_with_config(&cwd, config);
                    params.initial_wd.clone_from(&cwd);
                    peer.relocate(&cwd);
                    live.assembler.base_mut().changes = changes.recorder.clone();
                    let mcp = match &params.mcp_start {
                        Some(start) => Some(start(cwd.clone()).await),
                        None => None,
                    };
                    let receipt = live
                        .transition(Swap::Local {
                            cwd: cwd.clone(),
                            mcp: mcp.clone(),
                        })
                        .await;
                    if let Some(mcp) = mcp {
                        live_mcp.replace(mcp.clone());
                        if let Some(previous) = std::mem::replace(&mut params.mcp_handle, mcp)
                            && !params.tab.shares_mcp
                        {
                            previous.shutdown().await;
                        }
                    }
                    owed.start(live.assembler, background).await;
                    owed.restart_hooks(hooks, peer.current().as_ref(), cwd, true)
                        .await;
                    Ok(receipt)
                })
                .await;
                reply.send(moved);
            }
        }
        Cut::NextTurn
    }

    /// Puts the session's mode, reasoning and plan on the run's input, which keeps the mode it
    /// was stamped with when `keeps_stamp` says so.
    async fn settle_input(
        &mut self,
        input: &mut AgentInput,
        batched: &mut [AgentInput],
        automatic: bool,
        keeps_stamp: bool,
    ) {
        let Self {
            assembler,
            mode_route,
            prompted_plan,
            selected,
            store,
            continuation,
            ..
        } = self;
        // A session that defers selections runs each input in the mode it names: a prompt was
        // drafted in the mode then selected, and a run nobody prompted keeps the one in force.
        // One that adopts them at once runs each in the mode selected, but while a move into
        // plan waits, a run nobody prompted keeps the mode in force, and so does a prompt
        // queued in it.
        if let Some(mode) = mode_route.mode.load_full()
            && mode_route.policy == AdoptionPolicy::Immediate
            && !keeps_stamp
        {
            input.mode = if automatic && mode_route.plan_pending() {
                AgentMode::clone(&assembler.shared_mode().load())
            } else {
                (*mode).clone()
            };
        }
        {
            let selected = lock_selected(selected);
            input.thinking.clone_from(&selected.reasoning.thinking);
            input.fast = selected.reasoning.fast;
        }
        // A tab names its plan in every prompt it sends, and a run nobody prompted takes the one
        // it named last.
        let deferred = mode_route.policy == AdoptionPolicy::Deferred;
        if input.plan.is_none() && (automatic || !deferred) {
            input.plan = unprompted_plan(mode_route, store).await;
        }
        if !automatic {
            *continuation = Some((input.mode.clone(), input.thinking.clone(), input.fast));
            prompted_plan.store(input.plan.clone().map(Arc::new));
            if deferred {
                mode_route
                    .named_plan
                    .store(Some(Arc::new(input.plan.clone())));
            }
        }
        for queued in batched.iter_mut() {
            queued.mode.clone_from(&input.mode);
            queued.thinking.clone_from(&input.thinking);
            queued.fast = input.fast;
        }
    }

    /// Claims what the run delivers beside its input.
    async fn take_deliveries(
        &mut self,
        input: &mut AgentInput,
        armed: &mut Option<ArmedRun>,
        delivering: bool,
    ) -> ControlFlow<Cut, Deliveries> {
        let Self {
            queue_rx,
            agent_tx,
            hooks,
            background,
            goal,
            host_events,
            store,
            run_id,
            last_run,
            ..
        } = self;
        let delivery = match &background {
            Some(tasks) => match tasks.claim_messages() {
                Ok(messages) => Some(BackgroundDelivery {
                    tasks: tasks.clone(),
                    messages,
                }),
                Err(message) => {
                    let _ = EventSender::new(agent_tx.clone(), *run_id)
                        .send(AgentEvent::Error { message });
                    if let Err(error) = tasks.stop().await {
                        warn!(%error, "background stop failed");
                    }
                    if let Some(run) = armed.take() {
                        run.finish();
                    }
                    *last_run = Some(*run_id);
                    *run_id += 1;
                    return ControlFlow::Break(Cut::NextTurn);
                }
            },
            None => None,
        };
        // The runtime records an item delivered as it hands it over, so the claim comes
        // after everything that could still call this turn off.
        let claim = match &hooks {
            Some(hooks) if delivering && queue_rx.is_empty() => hooks.shared.claim().await,
            _ => None,
        };
        if let (Some(hooks), Some(claim)) = (&hooks, &claim) {
            let before = goal.snapshot().as_ref().map(SessionGoal::from);
            hooks.set_goal(goal, claim);
            let after = goal.snapshot();
            if after.as_ref().map(SessionGoal::from) != before {
                announce_goal(host_events, after.as_ref());
            }
            if let Some(store) = &mut *store.lock().await {
                store.write_goal_log();
            }
            input.preamble.push(claim_message(claim));
        }
        ControlFlow::Continue(Deliveries { delivery, claim })
    }

    /// Records the run's start and announces it.
    async fn begin_run(
        &mut self,
        input: &mut AgentInput,
        picked: Picked,
        started: Instant,
        deliveries: &mut Deliveries,
    ) {
        let refused = self.model_held(match picked.keeps_route {
            true => self.assembler.effective_model_slot(),
            false => self.assembler.model_slot(),
        });
        let Self {
            client_hooks,
            hooks,
            autopilot,
            background_enabled,
            cancels,
            changes,
            goal,
            held_resume,
            held_wakes,
            plugin_hooks,
            host_events,
            peer,
            permissions,
            resumed_checkin,
            run_notice,
            run_starts,
            run_tx,
            session_queue,
            store,
            run_id,
            continuation,
            run_epoch,
            ..
        } = self;
        let Picked {
            automatic,
            autopilots_run,
            origin,
            woken,
            run_kind,
            ..
        } = picked;
        let Deliveries { delivery, claim } = deliveries;
        *resumed_checkin = false;
        if autopilots_run && let Some(autopilot) = &autopilot {
            count_autopilot_continuation(autopilot, host_events);
        }
        continuation
            .get_or_insert_with(|| (input.mode.clone(), input.thinking.clone(), input.fast));
        *run_epoch = cancels.epoch();
        let background_messages = delivery
            .as_ref()
            .map_or(0, |delivery| delivery.messages.len());
        if let Some(delivery) = &delivery {
            input
                .preamble
                .splice(0..0, delivery.messages.iter().cloned());
        }
        let closes_interruption = run_notice.close();
        held_resume.supersede();
        // A run the space refuses leaves the reminder to the one that goes on.
        let reminder = (!refused).then(|| held_resume.take_reminder()).flatten();
        let resumed = reminder.is_some_and(|(nudge, resume)| {
            input.preamble.insert(0, nudge);
            input.resume |= resume;
            resume
        });
        let opened = match &mut *store.lock().await {
            Some(store) => {
                if let Err(error) = changes.run_started(&store.session).await {
                    warn!(%error, "reverted files not settled");
                }
                Some(store.open_run(resumed))
            }
            None => None,
        };
        if let Some(opened) = opened {
            match opened.acked().await {
                Err(error) => warn!(%error, "open run not recorded"),
                Ok(()) if !permissions.is_published() => {
                    publish_stored_permissions(store, permissions).await;
                }
                Ok(()) => {}
            }
        }
        let started_by = match claim.take() {
            Some(OutboxClaim { hook, fire_id, .. }) => StartedBy::Hook { hook, fire_id },
            None => origin.unwrap_or_else(|| wake_origin(woken, background_messages)),
        };
        let started_run = InteractiveRun {
            run_id: *run_id,
            started,
            automatic,
            started_by: Some(started_by.clone()),
            closes_interruption,
            task_event_ids: input
                .preamble
                .iter()
                .filter_map(|message| {
                    message
                        .task_event
                        .as_ref()
                        .map(|origin| origin.event_id.clone())
                })
                .collect(),
            hook_events: input
                .preamble
                .iter()
                .filter_map(|message| message.hook_event.clone())
                .collect(),
            mode: input.mode.clone(),
        };
        session_queue.hold_automatic_runs(*run_id);
        run_starts.publish(&started_run);
        if let Some(hooks) = plugin_hooks {
            hooks.turn_started();
        }
        if let Some(steward) = peer.steward() {
            steward.started(run_kind == RunKind::PeerWake, held_wakes.suppressed());
        }
        if *background_enabled {
            let _ = run_tx.send(started_run);
        }
        match (&hooks, &client_hooks) {
            (Some(hooks), Some(_)) => {
                hooks
                    .shared
                    .run_started(*run_id, started_by, hooks.shared.cost());
            }
            (Some(hooks), None) => {
                let title = session_title(store).await;
                hooks.run_started(*run_id, started_by, &title, goal);
            }
            (None, _) => {}
        }
    }

    /// Readies the turn the run's input starts.
    async fn prepare_turn(
        &mut self,
        input: AgentInput,
        batched: &mut Vec<AgentInput>,
        input_mode: &AgentMode,
        keeps_route: bool,
    ) -> Result<PreparedTurn, AgentError> {
        if let Some(message) = self.work_stop.latch.refusal() {
            return Err(AgentError::Tool {
                tool: SESSION_STOP.into(),
                message: message.into(),
            });
        }
        self.take_pick().await?;
        let route = self.assembler.route(input_mode, keeps_route).await?;
        batched.insert(0, input);
        self.assembler.prepare(&self.history, batched, route).await
    }

    /// Runs the agent through the prepared turn.
    async fn run_turn(
        &mut self,
        turn: PreparedTurn,
        batched: Vec<AgentInput>,
        event_tx: EventSender,
        cancel: &CancelToken,
        run_kind: RunKind,
    ) -> Result<DoneReason, AgentError> {
        let Self {
            queue_rx,
            answer_rx,
            assembler,
            autopilot,
            cancels,
            changes,
            code,
            goal,
            history,
            live_model,
            params,
            peer,
            run_end,
            sidecars,
            run_id,
            #[cfg(debug_assertions)]
            pick_hold,
            ..
        } = self;
        // A client that hands over its model slot records every pick there, so a switch
        // still pending as a run starts was meant for one that ended.
        if params.tab.model.is_some() {
            drop(cancels.control().live.take_pending());
        }
        #[cfg(debug_assertions)]
        let interrupts = Arc::new(HeldSteers {
            queue: Arc::clone(queue_rx),
            hold: Arc::clone(pick_hold),
        }) as Arc<dyn InterruptSource>;
        #[cfg(not(debug_assertions))]
        let interrupts = Arc::clone(queue_rx) as Arc<dyn InterruptSource>;
        let wiring = TurnWiring {
            event_tx,
            answers: Some(Arc::clone(answer_rx)),
            interrupts: Some(interrupts),
            cancel: cancel.clone(),
            goal: goal.clone(),
            code: code.clone(),
            cache_warmer: sidecars.cache_warmer(),
            autopilot: autopilot.clone(),
            retry_now: Some(cancels.control().retry_now.clone()),
            live: Some(cancels.control().live.clone()),
            peer_checkpoint: params.tab.peer_checkpoint || peer.current().is_some(),
        };

        sidecars.before_turn(assembler, &turn).await;
        if let Some(slot) = &params.tab.changes {
            changes.share(slot);
            assembler.base_mut().changes = changes.recorder.clone();
        }
        let mut agent = assembler.build_agent(history, turn, wiring);
        run_end.arm(*run_id);
        let result = run_inputs(&mut agent, batched, run_kind).await;
        let route = agent.conversation_route();
        drop(agent);
        // A client that hands over its model slot picks there, also while a run streams,
        // so the route the run ended on never overwrites its pick.
        if params.tab.model.is_none() {
            adopt_conversation_route(assembler, live_model, route);
        }
        assembler.finish_turn();
        result
    }

    /// Ends the run, and stops the session's work when the run did not end its turn. Work a
    /// refused turn left behind goes on, as its reports can still be answered. Whether the run
    /// was cancelled, and the limit that ended a turn that goes on by itself, whose work
    /// goes on too.
    async fn end_turn<'result>(
        &mut self,
        run: ArmedRun,
        stop: Task<bool>,
        cancel: &CancelToken,
        result: &'result Result<DoneReason, AgentError>,
    ) -> (bool, Option<&'result Refusal>) {
        // A stop that lands as the run ends is still a stop.
        let stopped = stop.cancel().await.unwrap_or_default();
        let cancelled = stopped || cancel.is_cancelled();
        run.finish();
        let resume_interrupted = self.assembler.base().config.resume_interrupted;
        let held = held_end(result, resume_interrupted, cancelled, || self.space_held());
        let Self {
            assembler,
            background,
            cancel_rx,
            cancels,
            held_resume,
            sidecars,
            work_stop,
            ..
        } = self;
        sidecars.after_turn(assembler);
        if let Some(refusal) = held {
            cancels.bump_epoch();
            held_resume.hold_turn(refusal);
        } else if cancelled || !matches!(result, Ok(DoneReason::EndTurn | DoneReason::Refusal)) {
            cancels.bump_epoch();
            cancel_rx.drain();
            work_stop.stop(background.as_ref()).await;
        }
        (cancelled, held)
    }

    /// Saves the run, and settles or owes what it delivered.
    async fn save_run(
        &mut self,
        result: &Result<DoneReason, AgentError>,
        input_mode: AgentMode,
        input_reasoning: (ThinkingConfig, bool),
        session_plan: Option<PlanTarget>,
        deliveries: Deliveries,
        error_tx: &EventSender,
    ) {
        let Self {
            assembler,
            background,
            #[cfg(test)]
            forward_hold,
            forwarder_flush,
            held_resume,
            held_wakes,
            history,
            peer,
            permissions,
            raw_tx,
            run_end,
            saved_run,
            store,
            work_stop,
            run_id,
            retry,
            owed_save,
            last_run,
            ..
        } = self;
        let Deliveries { mut delivery, .. } = deliveries;
        forwarder_flush.flushed().await;
        let staged = if let Some(store) = &mut *store.lock().await {
            store.set_mode(&input_mode);
            store.set_reasoning(&input_reasoning.0, input_reasoning.1);
            if let Some(plan) = session_plan {
                store.bind_plan(plan);
            }
            if matches!(result, Ok(DoneReason::Cancelled)) {
                store.kill_unfinished_subagents();
            }
            store.settle_open_run(
                held_resume.resume_owed()
                    || background
                        .as_ref()
                        .is_some_and(BackgroundTasks::interrupting),
            );
            held_wakes.save(&mut store.session.meta);
            Some(store.stage_run(
                saved_run,
                history,
                assembler.model_slot().load().model.spec(),
                permissions,
            ))
        } else {
            None
        };
        #[cfg(test)]
        forward_hold.release();
        // `None` without a store to save to, else whether the save went through.
        let mut saved = None;
        if let Some(staged) = staged {
            let stored = store_run(staged, *run_id).await;
            if let Err(error) = &stored {
                let _ = EventSender::new(raw_tx.clone(), *run_id).send(AgentEvent::Error {
                    message: format!("{PERSIST_FAILED}: {error}"),
                });
                owe_save(retry, &error.to_string(), &work_stop.reports);
            }
            saved = Some(stored.is_ok());
        }
        for done in run_end.release() {
            let _ = raw_tx.send_async(done).await;
        }
        match saved {
            Some(true) => {
                owed_save.take();
                settle_saved_delivery(
                    background.as_ref(),
                    peer.current().as_ref(),
                    history,
                    retry,
                    error_tx,
                    work_stop,
                )
                .await;
            }
            // What the run took stays claimed for the save's retry.
            Some(false) => {
                if let Some(delivery) = &mut delivery {
                    delivery.messages.clear();
                }
                *owed_save = Some(*run_id);
            }
            None => {
                if let Some(tasks) = &background {
                    if let Err(error) = tasks.finalize_messages(&[]).await {
                        warn!(%error, "background claim reconciliation after failed save failed");
                    }
                    let _ = error_tx.send(AgentEvent::Error {
                        message: SESSION_DATABASE_UNAVAILABLE.to_owned(),
                    });
                    work_stop.stop(background.as_ref()).await;
                }
            }
        }
        if let Some(steward) = peer.steward() {
            steward.rest(&session_title(store).await, held_wakes.suppressed());
        }
        *last_run = Some(*run_id);
        *run_id += 1;
    }

    /// Stops the session's work, drains its agents and saves the session for the last time.
    async fn shut_down(mut self, event_forwarder: Task<()>, host_relay: Option<Task<()>>) {
        // Hooks stop first, so no firing outlives the work it may have started, and
        // the final save keeps the stopped runtime's last controls. Active runs are
        // interrupted and their agents drained before the session is saved, so nothing
        // writes to it afterwards.
        let stopped = self
            .work
            .shutdown(|| self.subagent_cancels.cancel_all())
            .await;
        self.changes.release_preview().await;
        if let Some(relay) = host_relay {
            relay.await;
        }
        if let Err(message) = stopped {
            let _ = EventSender::new(self.agent_tx.clone(), self.run_id)
                .send(AgentEvent::Error { message });
        }
        drop(self.assembler);
        // Its warmer holds a sender for its last episode, which it emits
        // on drop.
        drop(self.sidecars);
        drop(self.agent_tx);
        event_forwarder.await;
        if let Some(store) = &mut *self.store.lock().await {
            store.sync_permissions(&self.permissions);
            // A stop sent as the session closed still holds wakes on the next load, unless
            // the close sent it.
            if self.cancel_rx.drain().count() > 0 && !self.session_queue.stopping() {
                change_wakes(&mut self.held_wakes, &self.host_events, |wakes| {
                    wakes.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
                });
                self.held_wakes.save(&mut store.session.meta);
            }
            if let Some(controls) = self.peer.controls() {
                store.session.meta.peer_controls = Some(controls);
            }
            if let Err(error) = store.barrier().acked().await {
                let _ =
                    EventSender::new(self.raw_tx.clone(), self.run_id).send(AgentEvent::Error {
                        message: format!("{PERSIST_FAILED}: {error}"),
                    });
            }
        }

        self.peer.shut();
        if let Some(handle) = self
            .params
            .mcp_handle
            .filter(|_| !self.params.tab.shares_mcp)
        {
            handle.shutdown().await;
        }
    }
}

/// Saves the session as it stands, as the memberships the hub's owner
/// changed, which every save reads from the live registration, need. A
/// session that writes no record keeps them only while it runs.
fn control_saver(store: Weak<Mutex<Option<SessionStore>>>) -> ControlSaver {
    Arc::new(move || -> ControlSaving {
        let store = store.upgrade();
        Box::pin(async move {
            let Some(store) = store else {
                return Ok(ControlSave::Pending);
            };
            let mut store = store.lock().await;
            let Some(store) = store.as_mut() else {
                return Ok(ControlSave::Ephemeral);
            };
            store
                .record_kept()
                .await
                .map_err(|error| error.to_string())?;
            Ok(if store.wrote {
                ControlSave::Saved
            } else {
                ControlSave::Ephemeral
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::subagent::BUILD_FROM_READ_ONLY;
    use crate::background::RestartSeen;
    use crate::restart::{
        NOTHING_AWAITS_RESUME, NUDGE_OPEN, ResumeOffer, StopCause, is_held_notice, nudge,
    };
    use crate::session::control::{PENDING_MESSAGE_ERR, QueueControl, STORED_MESSAGE_ERR};

    use std::collections::{HashMap, HashSet};
    use std::env;
    use std::fmt::Debug;
    #[cfg(unix)]
    use std::fs::Permissions;
    use std::future::Future;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::pin::Pin;
    use std::process::Command;
    use std::sync::Barrier as ThreadBarrier;
    #[cfg(debug_assertions)]
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use std::{fs, io, iter, mem, thread};

    use async_lock::MutexGuardArc;
    use caudra_browser::agent::AgentReply;
    use caudra_browser::hold::{HandBack, HandBackState};
    #[cfg(unix)]
    use caudra_config::MessagingConfig;
    use caudra_config::spaces::SpaceContext;
    use caudra_config::{
        CODE_TOOL_NAME, Effect, HooksConfig, PermissionRule, ResumeInterrupted, ToolKey,
    };
    use caudra_hooks::event::EventDetail;
    use caudra_hooks::limits::ROLLING_WINDOW_MS;
    use caudra_hooks::snapshot::{FiringStatus, WaitReason};
    use caudra_hooks::untrusted::Untrusted;

    #[cfg(unix)]
    use caudra_providers::PeerAudience;
    use caudra_providers::model::ThinkingSupport;
    #[cfg(unix)]
    use caudra_providers::model_registry::Binding;
    use caudra_providers::{
        AgentError, HistoryItem, HistoryItemKind, ImageMediaType, ModelPricing, OutputControls,
        ProviderEvent, RequestOptions, StandingReminderKind, StopReason, StreamResponse,
        TaskEventOrigin, active_history_items, expand_message, resolve_history_head,
    };
    use caudra_providers::{ContentBlock, Role};
    #[cfg(unix)]
    use caudra_providers::{ModelPurpose, model_registry};
    use caudra_storage::autopilot::StoredAutopilot;
    use caudra_storage::background::{
        ShellJobMetadata, StoredTranscript, TaskRecord, TranscriptWrite,
    };
    use caudra_storage::goal_log::GoalEnd;
    use caudra_storage::hub_managed::{
        HUB_MANAGED_DIR, SKILLS_DIR as HUB_SKILLS_DIR, SYSTEM_PROMPTS_DIR,
    };
    #[cfg(unix)]
    use caudra_storage::id::SessionId;
    use caudra_storage::id::{ControllerId, ItemId, MessageId, SpaceId};
    use caudra_storage::memory_collections::{Collection, CollectionDraft, CreatedBy};
    use caudra_storage::memory_journal::MemoryJournal;
    #[cfg(unix)]
    use caudra_storage::messages::{GroupPolicy, MessageLog};
    use caudra_storage::permission_state::PermissionRuleRecord;
    #[cfg(unix)]
    use caudra_storage::plans::PlanFile;
    use caudra_storage::projects::project_subdir;
    use caudra_storage::sessions::{
        MAX_TITLE_BYTES, PermissionMode, RuntimeRetry, SessionDatabase, StoredMode, StoredOpenRun,
        StoredPasteRange, StoredPlanTarget, StoredPromptAdmission, StoredQueuedDraft,
        StoredQueuedPrompt, StoredSeenVersions, StoredSubagent, StoredSubagentOutcome,
    };
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::thinking::StoredThinking;
    use caudra_storage::usage_ledger::{LedgerPurpose, UsageLedger};
    use caudra_storage::{StateDir, StorageError, now_epoch};

    use flume::Receiver;

    #[cfg(unix)]
    use jiff::Timestamp;
    use serde_json::json;
    use serde_json::{Map, Value};
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event as TracingEvent, Level, Metadata, Subscriber};

    use crate::agent::aside::{
        AsideChange, AsideEnd, AsideEvent, AsideOutcome, AsideQuestion, AsideReply, AsideStep,
        AsideStepKind, ConversationMark, SuggestForm, SuggestQuestion,
    };
    use crate::agent::change_recording::RecorderSlot;
    use crate::agent::change_recording::fixture::FakeChanges;
    use crate::agent::subagent::TaskIdentity;
    use crate::agent::task_runner::TaskRequest;
    use crate::background::{TaskDelivery, UNDELIVERED_GUIDANCE_FIELD};
    use crate::cancel::CancelToken;
    use crate::code::drawing::Scene;
    #[cfg(unix)]
    use crate::code::names::HOOK_MODULE;
    use crate::code::names::{DRAWING_MODULE, SHEET_MODULE};
    use crate::code::output::CANCELLED;
    use crate::code::resume::begin_test_run;
    #[cfg(unix)]
    use crate::code::runner::ScriptReply;
    use crate::code::runner::{
        RunFuture, ScriptCall, ScriptOutcome, ScriptResume, ScriptRun, ScriptRunner, install,
    };
    use crate::code::sheet::{Book, edit};
    use crate::code::versions::retraced;
    use crate::context::ContextReadiness;
    #[cfg(debug_assertions)]
    use crate::headless::Refuse;
    use crate::headless::params::TabRuntime;
    use crate::headless::test_support::{
        ANSWER, ARM_AT_SPAWN, ARMED_TRIGGER, ASIDE_QUESTION, AutomatedSession, CHANGE_PROMPT,
        CHILD_TASK, CONTROL_ANSWER, CONTROL_LABEL, CONTROL_RUN_ID, CONTROL_TASK_ID,
        CONTROLLER_LABEL, COURIER, CWD, ControllerPick, EVENT_WRITE_FAILED, EVENTS_CLOSED,
        FIRST_GOAL, FIRST_RUN, GOAL, GOAL_LIMIT, GOAL_SET_LOGGED, GOALS, GREETER, HOOK_MESSAGE,
        IDLE_CARRIES_RUN, IDLE_TRIGGER, LATER_PICKED_MODEL_SPEC, LOG_BODY, MAILED, MODEL_SPEC,
        NO_AUTOPILOT, NO_CONTROL_REPLY, NO_CONTROLS, NO_HOOKS, NO_MCP, NO_RUNTIME,
        OTHER_CONTROL_TASK_ID, OTHER_GOAL, PERMISSION_COMMAND, PERMISSION_REQUEST_ID,
        PERMISSION_TOOL, PICK_NOT_STORED, PICKED_MODEL_SPEC, PICKED_SPEC, PLAN_FILE_NAME,
        PLANNING_PROMPT, PROMPT, QUEUE_UNANSWERED, REFUSAL_NOTICED, RETRIED_PROMPT,
        RETRY_UNREPORTED, SECOND_PROMPT, SELECTED_MODEL_ID, SESSION_NEVER_STOPPED,
        STARTED_NAMES_ITS_RUN, STOP_FAILURE_UNREPORTED, SWAP_TAKEN, SWAPPED_ROOT, SettingsPath,
        TITLE_NEVER_ARRIVED, TURN_NEVER_ENDED, TestSession, WATCHER, admit_background_child,
        assistant, autopilot_params, await_control, background_child, barrier, child,
        claimed_texts, command, commit_pick, control_handle, controller, controller_pick,
        defer_goal_check_past_an_empty_pick, displayed, enable, ended_events,
        enforce_test_permission, eof, finished, fired_on, firing, fork_now, goal_met, hand_over,
        hand_settings, hold_requests, kicks_off, last_request_texts, logged_goals, loop_rested,
        mentions, message_body, notice, pending_permission, permission_manager, picked,
        picked_selection, prompt, queue_request, run_ended, run_turn, server_config, server_name,
        session_id, set_goal, shutdown_interactive, state_changes, status_after_shutdown, store_in,
        stored_as, stored_reopening, stored_selection, submit_interrupt, tab_session, text_answer,
        transition, turn_events, turn_run_id, unoffered_call, user_texts, vacate_async,
        wait_for_turn, within,
    };
    #[cfg(unix)]
    use crate::headless::test_support::{
        GROUP_WORK_TAKEN, MODE_MODEL_NOT_TAKEN, PEER_DIRECTORY_MODE, PEER_REQUEST,
        PRIVATE_DIRECTORY_MODE, defer_goal_check_past_an_empty_pick_after, group_member,
        next_selection, plan_ready, select_plan, sender, told, tool_done,
    };
    use crate::headless::{GuideError, SessionStore, SubmissionRefusal, Submitting, stored_mode};
    use crate::hold::tests::{Hold, limit, pause, spend_dollars};
    use crate::hooks::handle::HookHandle;
    use crate::hooks::manager::GOAL_ACTIVE;
    use crate::library::{self, Library, LibraryRoots, LiveSession};
    use crate::mcp::start_with_config;
    #[cfg(unix)]
    use crate::peers::{PeerHost, RequestIdentity, WorkAction, history_retention};
    use crate::permissions::{
        PermissionAnswer, PermissionLifetime, PermissionManager, PermissionRequest,
        RevokedRuleScope,
    };
    use crate::prompt::profile::{PROFILE_EXTENSION, PromptProfileCatalog, SystemPromptProfile};
    use crate::prompt::{PromptId, ResolvedSlots, Slot, SlotEntry};
    #[cfg(unix)]
    use crate::session::choice::ModelChoice;
    use crate::session::choice::{FAST_UNSUPPORTED, INVALID_MODEL};
    #[cfg(unix)]
    use crate::session::control::ModeSelected;
    use crate::session::control::{
        AgentCommand, AsideAdmission, AsideAsk, AsidePrompt, AsideRefusal, AsideRequest,
        AutopilotRequest, CancelOutcome, CancelTarget, ClientState, ControlReply, Controller,
        EMPTY_PROMPT_ERR, FORK_WHILE_CANCELLING, GoalAdmission, GoalRequest, LeaveOrder,
        LiveCommand, ModeModel, PLAN_TARGET_ERR, PlanChoice, QUESTION_WAITING, QueueItem,
        QueueLane, QueueOutcome, QueuePrompt, QueueRefusal, QueueRequest, QueuedMessage,
        RecoveredQueue, RestoreMode, RestoreOutcome, RestoreRefusal, RunControl, SessionCommand,
        SessionControl, SessionSettings, TaskGuideReceipt, TaskGuideState, TaskSwitched,
        UnsupportedControl,
    };
    use crate::session::goal::{self as goal_admission, GOAL_SUBMISSION_ERR};
    use crate::session::hooks::{
        RecordingHooks, SessionHooks, TOOL_DONE, TOOL_START, TURN_END, TURN_ERROR, TURN_START,
    };
    #[cfg(unix)]
    use crate::session::peer_steward::PeerHold;
    use crate::session::persist::{SessionWriter, turn_usage};
    use crate::session::restore_guard::{RestoreGuard, SiblingHold};
    use crate::session::scheduler::{DeliveryReport, STOP_FAILED_REFUSAL, StopLatch};
    use crate::session::session_queue::drafted_input;
    use crate::session::transition::{BoundarySwap, SwapRuntimes};
    use crate::session::turn::PromptSlotSource;
    use crate::session::{ClientHooks, NativeSubscription, PlanEntry, SelectedMode, SessionEvent};
    use crate::session_fork::{BeforePrompt, last_prompt};
    use crate::spaces::tests::space;
    use crate::task_guidance::GuidanceEnd;
    #[cfg(unix)]
    use crate::{
        template::Vars,
        tools::{DescriptionContext, native::peers::TOOL_NAMES as PEER_TOOL_NAMES},
    };

    use crate::tools::native::browser::{BrowserTool, testing::installed};
    use crate::tools::native::code::CODE_FIELD;
    use crate::tools::native::drawing::{self, CHANGED_HEADING as DRAWING_CHANGED};
    use crate::tools::native::memory::MemoryTool;
    use crate::tools::native::sheet::CHANGED_HEADING;
    use crate::tools::native::skill::{self, SKILL_FILE, SkillTool};
    use crate::tools::registry::{BoxFuture, Tool};
    #[cfg(unix)]
    use crate::tools::test_support::MOCK_TOOL_OUTPUT;
    use crate::tools::test_support::{NamedMock, stub_ctx_with};
    use crate::tools::{TASK_TOOL_NAME, TODOWRITE_TOOL_NAME, ToolRegistry};
    use crate::types::{QuestionEvent, SubagentInfo, ToolDoneEvent};
    use crate::{
        AgentConfig, AgentInput, ConversationControl, ImageSource, McpCommand, McpHandle,
        McpServerStatus, PermissionsConfig, PromptAdmission, QueueChangeRefusal, QueueDelivery,
        QueueItemId, SettingsChange, SteeringQueue, StoredSession, SubagentHistoryStore, TaskCard,
        ToolOutput, ToolOutputLines, steering_queue,
    };

    const BLANK_PROMPT: &str = "   ";

    const WAKE_TAB: &str = "tab_github-pulls";
    const WAKE_NOTE: &str = "Logged in, carry on";
    const WAKE_OUTCOME: &str = "Reply sent";

    const REMINDER_AS_PROMPT: &str = "a restarted task's first request must hold its history, then its resume reminder as the one new observation, then the standing reminders; its chat must announce no prompt and tell the reminder once, as an injected message it names";

    const PROMPT_IMAGE: &str = "aGVsbG8=";

    const OTHER_PLAN_FILE_NAME: &str = "other-plan.md";

    const STALE_CHANGE_APPLIED: &str =
        "a change against a stale revision leaves the queue as it was";

    const TASK_NEVER_SETTLED: &str = "the cancelled task never settled";

    const GUIDE_NOT_ANSWERED_AT_ONCE: &str = "a guide must answer before the caller's next step";

    const NO_GUIDANCE_ANNOUNCED: &str = "the session never announced the queued guidance";

    const FAILED_STATE: &str = "failed";

    const FAILED_TASK_ID: &str = "failed-task";

    const CANCELLED_STATE: &str = "cancelled";

    const CANCELLED_TASK_ID: &str = "cancelled-task";

    const NOT_REARMED: &str = "continuing a task a stop cancelled must reopen task admission";

    const NO_CONTINUED_ADMISSION: &str = "the session never announced the continued task";

    const MCP_SERVER: &str = "control-server";

    /// What the server loop publishes for two toggles and its own stop.
    const COMMANDS_AND_SHUTDOWN: u64 = 3;

    const CHOICE_PENDING: &str = "Finish the pending Plan submission choice first";

    const REFUSED_AS_THE_TUI_DOES: &str =
        "a goal the TUI refuses is refused by the runtime too, and the active one stays";

    #[test]
    fn a_busy_session_sets_the_goal_at_once_and_owes_its_kickoff_unqueued() {
        let (_temp, mut handle, _cancel) = control_handle();
        let _claims = handle.take_queue();
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle
            .queue
            .prompt(drafted_input(QueuedMessage {
                text: CONTROL_LABEL.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            }))
            .unwrap();

        assert_eq!(set_goal(&handle, CONTROL_ANSWER), GoalAdmission::Pending);

        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_ANSWER)
        );
        assert!(handle.goal.kickoff_pending());
        assert_eq!(
            handle.queue.sender().text_messages(),
            [CONTROL_LABEL.to_owned()]
        );
    }

    #[test_case(false, " ", QueueRefusal::AdmissionBlocked(GOAL_SUBMISSION_ERR.into()); "empty_condition")]
    #[test_case(true, CONTROL_ANSWER, QueueRefusal::Held; "held_queue")]
    fn a_refused_goal_keeps_the_active_one(paused: bool, condition: &str, refusal: QueueRefusal) {
        let (_temp, mut handle, _cancel) = control_handle();
        let _claims = handle.take_queue();
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle.queue.sender().set_paused(paused);

        assert_eq!(
            set_goal(&handle, condition),
            GoalAdmission::Refused(refusal)
        );

        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_LABEL)
        );
        assert!(handle.queue.sender().text_messages().is_empty());
    }

    /// The TUI asks a person how a Plan goal set over Build work starts, so it refuses a
    /// controller's.
    #[test]
    fn a_plan_goal_over_build_work_is_refused_for_a_choice() {
        let (_temp, mut handle, _cancel) = control_handle();
        let claims = handle.take_queue();
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle
            .mode_route
            .mode
            .store(Some(Arc::new(AgentMode::Plan(PLAN_FILE_NAME.into()))));
        handle.queue.prompt(prompt(PROMPT)).unwrap();
        assert!(!claims.claim_idle(FIRST_RUN).is_empty());

        assert_eq!(
            set_goal(&handle, CONTROL_ANSWER),
            GoalAdmission::Refused(QueueRefusal::PlanChoice),
            "{REFUSED_AS_THE_TUI_DOES}"
        );

        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_LABEL),
            "{REFUSED_AS_THE_TUI_DOES}"
        );
        assert!(!handle.goal.kickoff_pending(), "{REFUSED_AS_THE_TUI_DOES}");
        assert!(
            handle.queue.sender().text_messages().is_empty(),
            "{REFUSED_AS_THE_TUI_DOES}"
        );
    }

    enum PlanOutcome {
        Refused,
        Queued,
        Steered,
        Replaced,
    }

    enum Busy {
        Idle,
        Run,
        Background,
    }

    /// A controller's prompt that the session routes to Plan over Build work goes in as its plan
    /// choice says, as the TUI's dialog lets a person choose: refused to ask, queued next, or
    /// replacing the work. Without a choice it queues and waits for the work. With no work in
    /// hand it goes in as sent.
    #[test_case(Some(PlanChoice::Ask), Busy::Run, PlanOutcome::Refused ; "ask_is_refused")]
    #[test_case(Some(PlanChoice::Queue), Busy::Run, PlanOutcome::Queued ; "queue_waits_next")]
    #[test_case(Some(PlanChoice::Stop), Busy::Run, PlanOutcome::Replaced ; "stop_replaces_the_work")]
    #[test_case(None, Busy::Idle, PlanOutcome::Steered ; "no_choice_and_no_work_goes_in_as_sent")]
    #[test_case(None, Busy::Run, PlanOutcome::Queued ; "no_choice_over_a_run_queues_and_waits")]
    #[test_case(None, Busy::Background, PlanOutcome::Queued ; "no_choice_over_background_work_queues_and_waits")]
    #[test_case(Some(PlanChoice::Ask), Busy::Idle, PlanOutcome::Steered ; "no_work_needs_no_choice")]
    fn a_plan_prompt_over_build_work_takes_its_plan_choice(
        choice: Option<PlanChoice>,
        busy: Busy,
        expected: PlanOutcome,
    ) {
        let (_temp, mut handle, _cancel) = control_handle();
        let claims = handle.take_queue();
        let route = Arc::clone(&handle.mode_route);
        handle.queue = SessionQueue::new(
            handle.queue.sender().clone(),
            Arc::default(),
            Arc::new(move || route.mode.load_full().map(|mode| (*mode).clone())),
        );
        let planning = AgentMode::Plan(PLAN_FILE_NAME.into());
        handle.mode_route.mode.store(Some(Arc::new(planning)));
        let (trigger, _subagent) = CancelToken::new();
        match busy {
            Busy::Idle => {}
            Busy::Run => {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                assert!(!claims.claim_idle(FIRST_RUN).is_empty());
            }
            Busy::Background => {
                handle
                    .subagent_cancels
                    .insert(CHILD_TASK.to_owned(), trigger);
            }
        }

        let outcome = queue_request(&handle, |reply| QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(prompt(PLANNING_PROMPT))),
            admission: PromptAdmission::Steer,
            controller: Some(controller()),
            plan_choice: choice,
            reply,
        })
        .unwrap()
        .outcome;

        let matched = match expected {
            PlanOutcome::Refused => {
                matches!(outcome, QueueOutcome::Refused(QueueRefusal::PlanChoice))
            }
            PlanOutcome::Queued => matches!(outcome, QueueOutcome::Queued(_)),
            PlanOutcome::Steered => matches!(outcome, QueueOutcome::Steered(_)),
            PlanOutcome::Replaced => matches!(outcome, QueueOutcome::Replaced { .. }),
        };
        assert!(matched, "{outcome:?}");
        let waiting = handle.queue.sender().text_messages();
        assert_eq!(
            waiting.contains(&PLANNING_PROMPT.to_owned()),
            !matches!(expected, PlanOutcome::Refused)
        );
    }

    const MAIL_PUTS_NOTHING_AHEAD: &str =
        "waiting mail must not count as work ahead of a plan prompt: the prompt starts first";

    /// Mail that waits for a wake never runs ahead of a prompt, which starts first and takes it,
    /// so with a switch into plan pending a Plan goal is admitted and a plan prompt needs no
    /// choice.
    #[test_case(true ; "a_plan_goal")]
    #[test_case(false ; "a_plan_prompt")]
    fn waiting_mail_asks_no_plan_choice(goal: bool) {
        let (_temp, mut handle, _cancel) = control_handle();
        let _claims = handle.take_queue();
        let route = Arc::clone(&handle.mode_route);
        handle.queue = SessionQueue::new(
            handle.queue.sender().clone(),
            Arc::default(),
            Arc::new(move || route.mode.load_full().map(|mode| (*mode).clone())),
        );
        let mailbox = SessionMailbox::register(session_id());
        handle.shares.mailbox = Some(mailbox.clone());
        SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
        handle
            .mode_route
            .mode
            .store(Some(Arc::new(AgentMode::Plan(PLAN_FILE_NAME.into()))));
        assert!(mailbox.wake_pending(), "{MAIL_PUTS_NOTHING_AHEAD}");

        let admitted = if goal {
            matches!(
                set_goal(&handle, CONTROL_ANSWER),
                GoalAdmission::Started { .. }
            )
        } else {
            let outcome = queue_request(&handle, |reply| QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(Box::new(prompt(PLANNING_PROMPT))),
                admission: PromptAdmission::Steer,
                controller: Some(controller()),
                plan_choice: Some(PlanChoice::Ask),
                reply,
            })
            .unwrap()
            .outcome;
            matches!(outcome, QueueOutcome::Steered(_))
        };

        assert!(admitted, "{MAIL_PUTS_NOTHING_AHEAD}");
    }

    /// Sends `command` as a controller does, and waits for the reply.
    fn mcp_command(control: &dyn SessionControl, command: McpCommand) -> Result<(), ControlError> {
        let (reply, response) = ControlReply::channel();
        control
            .request(SessionCommand::Mcp { command, reply }.into())
            .unwrap();
        await_control(response)
    }

    /// The servers of a session: [`MCP_SERVER`] alone, disabled and without a program.
    fn disabled_server() -> McpHandle {
        let config = server_config(Path::new(MCP_SERVER));
        start_with_config(config, &SpaceContext::detached()).unwrap()
    }

    /// A controller's MCP command reaches the servers the session runs, as
    /// the TUI's does. One for a session without servers changes nothing.
    #[test]
    fn session_control_hands_mcp_commands_to_the_session_servers() {
        let (_temp, handle, cancel) = control_handle();
        let control: &dyn SessionControl = &handle;
        assert!(control.capabilities().supports(&UnsupportedControl::Mcp));
        assert!(mcp_command(control, enable(MCP_SERVER)).is_ok());
        let mcp = disabled_server();
        handle.mcp.replace(Some(mcp.clone()));

        assert!(mcp_command(control, enable(MCP_SERVER)).is_ok());

        assert!(matches!(
            smol::block_on(status_after_shutdown(&mcp, MCP_SERVER)),
            Some(McpServerStatus::Failed(_))
        ));
        assert!(cancel.is_empty());
    }

    /// Two controllers turning one server on and off at once are each
    /// answered, and the server takes both, in whichever order they came.
    #[test]
    fn two_controllers_toggling_one_mcp_server_both_reach_it() {
        let (_temp, handle, _cancel) = control_handle();
        let mcp = disabled_server();
        handle.mcp.replace(Some(mcp.clone()));
        let before = mcp.reader().load().generation;
        let start = ThreadBarrier::new(2);

        let replies = thread::scope(|scope| {
            [true, false]
                .map(|enabled| {
                    let (handle, start) = (&handle, &start);
                    scope.spawn(move || {
                        start.wait();
                        mcp_command(
                            handle,
                            McpCommand::Toggle {
                                server: MCP_SERVER.into(),
                                enabled,
                            },
                        )
                    })
                })
                .map(|controller| controller.join().unwrap())
        });

        assert!(replies.iter().all(Result::is_ok));
        smol::block_on(mcp.shutdown());
        assert_eq!(
            mcp.reader().load().generation,
            before + COMMANDS_AND_SHUTDOWN
        );
    }

    /// A session opened without servers takes up the ones its reloaded settings name, as a
    /// TUI tab does, and keeps them through later reloads.
    #[test]
    fn mcp_commands_reach_the_servers_reloaded_settings_first_named() {
        let (_temp, handle, _cancel) = control_handle();
        let settings = |mcp: &McpHandle| SessionSettings {
            config: AgentConfig::default(),
            prompt_profiles: Arc::default(),
            mcp: Some(mcp.clone()),
        };
        let first = disabled_server();
        let later = disabled_server();
        hand_settings(&handle, SettingsPath::Request, settings(&first));
        hand_settings(&handle, SettingsPath::Request, settings(&later));

        assert!(mcp_command(&handle, enable(MCP_SERVER)).is_ok());

        assert!(matches!(
            smol::block_on(status_after_shutdown(&first, MCP_SERVER)),
            Some(McpServerStatus::Failed(_))
        ));
        assert!(!matches!(
            smol::block_on(status_after_shutdown(&later, MCP_SERVER)),
            Some(McpServerStatus::Failed(_))
        ));
    }

    /// A tab that moves its session to another root hands over that root's servers, and
    /// every controller's MCP command reaches them from then on.
    #[test]
    fn mcp_commands_follow_the_servers_a_handed_local_swap_names() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                shares_mcp: true,
                ..TabRuntime::default()
            });
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn().await;
            let mcp = disabled_server();

            hand_over(
                &handle,
                Swap::Local {
                    cwd: other,
                    mcp: Some(Some(mcp.clone())),
                },
            )
            .await;
            let sent = mcp_command(&handle, enable(MCP_SERVER));
            let status = status_after_shutdown(&mcp, MCP_SERVER).await;
            shutdown_interactive(handle).await;

            assert!(sent.is_ok());
            assert!(matches!(status, Some(McpServerStatus::Failed(_))));
        });
    }

    /// What the session answers a removal asking it to leave, with the
    /// order the removal tells it to go with or, dropped, to stay.
    fn vacate(handle: &InteractiveHandle) -> (Result<(), ControlError>, LeaveOrder) {
        smol::block_on(vacate_async(handle))
    }

    fn send_input(handle: &InteractiveHandle) -> Result<(), ControlError> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::SendInput {
                    input: Box::new(prompt(CHANGE_PROMPT)),
                    reply,
                }
                .into(),
            )
            .unwrap();
        response.try_recv().expect(QUEUE_UNANSWERED)
    }

    /// A removal finding queued work answers busy and fences nothing, so
    /// the work stays and new prompts still queue.
    #[test]
    fn a_removal_while_work_waits_is_busy_and_fences_nothing() {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        handle.queue.prompt(prompt(CHANGE_PROMPT)).unwrap();

        let (refused, _order) = vacate(&handle);

        assert!(
            matches!(refused, Err(ControlError::Busy { .. })),
            "{refused:?}"
        );
        assert!(send_input(&handle).is_ok());
        assert_eq!(
            claimed_texts(&queue).first().map(String::as_str),
            Some(CHANGE_PROMPT)
        );
    }

    /// Once a session agreed to leave for one removal, a prompt and a
    /// second removal are both refused as being removed, and still are
    /// once it was told to go, until the host closes it.
    #[test]
    fn a_vacated_session_refuses_prompts_and_a_second_removal() {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();

        let (agreed, order) = vacate(&handle);
        let prompted = send_input(&handle);
        let (second, _second_order) = vacate(&handle);
        let gone = smol::block_on(order.go());

        assert!(agreed.is_ok(), "{agreed:?}");
        assert!(matches!(prompted, Err(ControlError::BeingRemoved)));
        assert!(matches!(second, Err(ControlError::BeingRemoved)));
        assert!(gone.is_ok(), "{gone:?}");
        assert!(matches!(
            send_input(&handle),
            Err(ControlError::BeingRemoved)
        ));
        assert!(claimed_texts(&queue).is_empty());
    }

    /// What `handle` answers `command` at once, its value dropped.
    fn answered_now<T>(
        handle: &InteractiveHandle,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    ) -> Result<(), ControlError> {
        let (reply, response) = ControlReply::channel();
        handle.request(command(reply).into()).unwrap();
        response.try_recv().expect(QUEUE_UNANSWERED).map(drop)
    }

    /// A session leaving for a removal refuses every kind of work a controller could start,
    /// each as being removed, and starts none of it, whichever host runs the session.
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::SendInput { input: Box::new(prompt(CHANGE_PROMPT)), reply }); "send_input")]
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::Compact { reply }); "compact")]
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::Run { command: AgentCommand::RetryNow, reply }); "run")]
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::Goal(GoalRequest::Set { condition: GOAL.into(), reply })); "goal")]
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::Autopilot { request: AutopilotRequest::Engage { goal: Some(GOAL.into()) }, reply }); "autopilot")]
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::Queue(QueueRequest::Submit { prompt: QueuePrompt::Prepared(Box::new(prompt(CHANGE_PROMPT))), admission: PromptAdmission::Queue, controller: None, plan_choice: None, reply })); "submit")]
    #[test_case(|handle| answered_now(handle, |reply| SessionCommand::Queue(QueueRequest::Compact { message_id: MessageId::generate(), controller: controller(), reply })); "queue_compact")]
    fn a_session_leaving_for_a_removal_refuses_work_of_every_kind(
        ask: fn(&InteractiveHandle) -> Result<(), ControlError>,
    ) {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        let (agreed, _order) = vacate(&handle);

        let refused = ask(&handle);

        assert!(agreed.is_ok(), "{agreed:?}");
        assert!(
            matches!(refused, Err(ControlError::BeingRemoved)),
            "{refused:?}"
        );
        assert!(queue.claim_idle(0).is_empty());
        assert!(handle.goal.snapshot().is_none());
    }

    enum QueueChange {
        Edit,
        Remove,
        Move,
    }

    #[test_case(QueueChange::Edit ; "edit")]
    #[test_case(QueueChange::Remove ; "remove")]
    #[test_case(QueueChange::Move ; "move")]
    fn session_control_refuses_a_queue_change_against_a_stale_revision(change: QueueChange) {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        let first = handle.queue.prompt(prompt(CHANGE_PROMPT)).unwrap();
        let stale = handle.queue.listing().revision;
        handle.queue.prompt(prompt(PROMPT)).unwrap();
        let current = handle.queue.listing().revision;
        let expected_revision = Some(stale);

        let refused = match change {
            QueueChange::Edit => queue_request(&handle, |reply| QueueRequest::Edit {
                id: first,
                expected_revision,
                input: Box::new(prompt(SECOND_PROMPT)),
                reply,
            })
            .map(drop),
            QueueChange::Remove => queue_request(&handle, |reply| QueueRequest::Remove {
                id: first,
                expected_revision,
                reply,
            })
            .map(drop),
            QueueChange::Move => queue_request(&handle, |reply| QueueRequest::Move {
                id: first,
                expected_revision,
                up: false,
                reply,
            })
            .map(drop),
        };

        assert!(matches!(
            refused,
            Err(ControlError::StaleQueue { expected, actual })
                if expected == stale && actual == current
        ));
        assert_eq!(
            claimed_texts(&queue),
            [CHANGE_PROMPT],
            "{STALE_CHANGE_APPLIED}"
        );
    }

    #[test_case(false => true ; "a_blank_prompt_is_refused")]
    #[test_case(true => false ; "an_image_without_text_is_queued")]
    fn a_submission_with_nothing_to_send_is_refused(image: bool) -> bool {
        let (_temp, mut handle, _cancel) = control_handle();
        let _queue = handle.take_queue();
        let input = AgentInput {
            images: image
                .then(|| ImageSource::new(ImageMediaType::Png, Arc::from(PROMPT_IMAGE)))
                .into_iter()
                .collect(),
            ..prompt(BLANK_PROMPT)
        };

        let admission = queue_request(&handle, |reply| QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(input)),
            admission: PromptAdmission::Queue,
            controller: None,
            plan_choice: None,
            reply,
        })
        .unwrap();

        let refused = matches!(
            &admission.outcome,
            QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail)) if detail == EMPTY_PROMPT_ERR
        );
        assert_eq!(handle.queue.listing().entries.is_empty(), refused);
        refused
    }

    #[test_case(AgentMode::Plan(OTHER_PLAN_FILE_NAME.into()) => true ; "a_prompt_planning_another_target_is_refused")]
    #[test_case(AgentMode::ReadOnly => true ; "a_read_only_prompt_while_the_session_plans_is_refused")]
    #[test_case(AgentMode::Plan(PLAN_FILE_NAME.into()) => false ; "a_prompt_planning_the_session_target_is_queued")]
    fn a_submission_planning_off_the_session_target_is_refused(mode: AgentMode) -> bool {
        let (_temp, mut handle, _cancel) = control_handle();
        let (sender, _receiver) = queue();
        handle.queue = SessionQueue::new(
            sender,
            Arc::default(),
            Arc::new(|| Some(AgentMode::Plan(PLAN_FILE_NAME.into()))),
        );
        let input = AgentInput {
            mode,
            ..prompt(PLANNING_PROMPT)
        };

        let admission = queue_request(&handle, |reply| QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(input)),
            admission: PromptAdmission::Queue,
            controller: None,
            plan_choice: None,
            reply,
        })
        .unwrap();

        matches!(
            &admission.outcome,
            QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail)) if detail == PLAN_TARGET_ERR
        )
    }

    enum Held {
        Active,
        Compacted,
        Nowhere,
    }

    #[test_case(Held::Active, false => true ; "a_prompt_naming_a_message_of_the_conversation")]
    #[test_case(Held::Compacted, false => true ; "a_prompt_naming_a_message_a_compaction_replaced")]
    #[test_case(Held::Nowhere, false => false ; "a_prompt_naming_a_new_message")]
    #[test_case(Held::Active, true => true ; "a_compaction_naming_a_message_of_the_conversation")]
    #[test_case(Held::Nowhere, true => false ; "a_compaction_naming_a_new_message")]
    fn a_submission_naming_a_message_the_conversation_holds_is_refused(
        held: Held,
        compaction: bool,
    ) -> bool {
        let (_temp, mut handle, _cancel) = control_handle();
        let _queue = handle.take_queue();
        let items = History::new(vec![Message::user(PLANNING_PROMPT.into())]).into_items();
        let stored = items[0].group_id;
        let (snapshot, message) = match held {
            Held::Active => (HistorySnapshot::new(items), stored),
            Held::Compacted => (
                HistorySnapshot {
                    archived: Arc::new(items),
                    ..HistorySnapshot::default()
                },
                stored,
            ),
            Held::Nowhere => (HistorySnapshot::new(items), MessageId::generate()),
        };
        handle.shares.history.store(Arc::new(snapshot));

        let admission = if compaction {
            queue_request(&handle, |reply| QueueRequest::Compact {
                message_id: message,
                controller: controller(),
                reply,
            })
        } else {
            queue_request(&handle, |reply| QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(Box::new(AgentInput {
                    message_id: Some(message),
                    ..prompt(PLANNING_PROMPT)
                })),
                admission: PromptAdmission::Queue,
                controller: None,
                plan_choice: None,
                reply,
            })
        }
        .unwrap();

        let refused = matches!(
            &admission.outcome,
            QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail))
                if *detail == format!("{STORED_MESSAGE_ERR}: {message}")
        );
        assert_eq!(handle.queue.listing().entries.is_empty(), refused);
        refused
    }

    /// A second prompt or compaction under the id of an entry still waiting is
    /// refused, so it never runs, or counts its spend, twice.
    #[test_case(false, false ; "a_prompt_after_a_prompt")]
    #[test_case(false, true ; "a_compaction_after_a_prompt")]
    #[test_case(true, false ; "a_prompt_after_a_compaction")]
    fn a_submission_naming_a_waiting_message_is_refused(first: bool, second: bool) {
        let (_temp, mut handle, _cancel) = control_handle();
        let _queue = handle.take_queue();
        let message = MessageId::generate();
        let submit = |compaction: bool| {
            if compaction {
                queue_request(&handle, |reply| QueueRequest::Compact {
                    message_id: message,
                    controller: controller(),
                    reply,
                })
            } else {
                queue_request(&handle, |reply| QueueRequest::Submit {
                    prompt: QueuePrompt::Prepared(Box::new(AgentInput {
                        message_id: Some(message),
                        ..prompt(PLANNING_PROMPT)
                    })),
                    admission: PromptAdmission::Queue,
                    controller: None,
                    plan_choice: None,
                    reply,
                })
            }
            .unwrap()
            .outcome
        };

        let queued = submit(first);
        let again = submit(second);

        assert!(matches!(queued, QueueOutcome::Queued(_)), "{queued:?}");
        assert!(
            matches!(
                &again,
                QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail))
                    if *detail == format!("{PENDING_MESSAGE_ERR}: {message}")
            ),
            "{again:?}"
        );
        assert_eq!(handle.queue.listing().entries.len(), 1);
    }

    #[test_case(false, false, true, true; "direct_rewind")]
    #[test_case(false, true, true, true; "direct_continuation")]
    #[test_case(true, false, true, true; "batch_rewind")]
    #[test_case(true, true, true, true; "batch_continuation")]
    #[test_case(false, false, false, true; "direct_recover_exact")]
    #[test_case(true, false, false, true; "batch_recover_exact")]
    #[test_case(false, false, false, false; "direct_missing_refuses_latest")]
    #[test_case(true, false, false, false; "batch_missing_refuses_latest")]
    fn reload_phrase_task_selects_typed_history_before_continuing(
        batch: bool,
        continued: bool,
        loaded: bool,
        durable: bool,
    ) {
        const TASK: &str = "happy-cute-tick";
        const LAUNCH: &str = "launch-call";
        const CONTINUATION: &str = "continuation-call";
        const NEXT: &str = "next-call";
        const RUNTIME: &str = "runtime-not-history";
        const STALE: &str = "wrong branch";
        const MISSING: &str = "selected task history version is unavailable";
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let mut history = History::default();
        let mut first_head = None;
        let database = SessionDatabase::open(&store.dir).unwrap();
        let tool_result = |call: &str| Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        for call in [LAUNCH, CONTINUATION] {
            let version = if batch {
                format!("{call}-child")
            } else {
                call.into()
            };
            let output: ToolOutput = serde_json::from_value(serde_json::json!({"Tasks": [{
                "task_id": TASK, "call_id": version, "invocation_id": RUNTIME,
                "root_call_id": call, "label": TASK, "state": "succeeded", "mode": "build",
                "background": true, "generation": 1, "created_at": 0, "updated_at": 0
            }]}))
            .unwrap();
            let output = if batch {
                serde_json::from_value(serde_json::json!({"Batch": {
                    "entries": [{"tool": "task", "summary": TASK, "status": "Success", "output": output}],
                    "text": ""
                }})).unwrap()
            } else {
                output
            };
            store.session.insert_tool_output(call.into(), output);
            if loaded || call == CONTINUATION {
                store.session.set_subagent_history(
                    version.clone(),
                    History::new(vec![Message::user(call.into())]).into_items(),
                    Some(crate::SubagentTaskSpec::version()),
                );
            }
            if durable || call == CONTINUATION {
                database
                    .save_background_task_runtime(
                        session_id(),
                        &TaskRecord {
                            payload: Default::default(),
                            owner: Default::default(),
                            created_at: 0,
                            updated_at: 0,
                            sequence: if call == LAUNCH { 1 } else { 2 },
                            task_id: TASK.into(),
                            invocation_id: format!("{RUNTIME}-{call}"),
                            root_call_id: call.into(),
                            generation: 1,
                            state: "succeeded".into(),
                            background: true,
                            receipt_accepted: true,
                            mode: "build".into(),
                            request: serde_json::json!({"call_id": version, "label": TASK}),
                            outcome: None,
                            output_ref: None,
                            spec: serde_json::to_value(crate::SubagentTaskSpec::default()).unwrap(),
                            events: Vec::new(),
                        },
                        &TranscriptWrite::Save(
                            StoredTranscript::new(
                                &serde_json::to_string(&[Message::user(call.into())]).unwrap(),
                            )
                            .unwrap(),
                        ),
                        &RuntimeRetry::new(None, &|| false),
                    )
                    .unwrap();
            }
            history.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    call,
                    if batch { "batch" } else { "task" },
                    serde_json::json!({}),
                )],
                ..Default::default()
            });
            history.push(tool_result(call));
            if call == LAUNCH {
                first_head = history.active_items().last().map(|item| item.id);
            }
        }
        for id in [TASK, RUNTIME] {
            store.session.set_subagent_history(
                id.into(),
                History::new(vec![Message::user(STALE.into())]).into_items(),
                Some(crate::SubagentTaskSpec::default()),
            );
        }
        store
            .session
            .replace_messages(history.active_items().to_vec());
        if !continued {
            store.session.meta.history_head = first_head;
            history = History::restored(
                active_history_items(store.session.messages(), first_head).unwrap(),
            )
            .unwrap();
        }
        store.save().unwrap();
        drop(store);

        let reopened = store_in(&tmp);
        let selected = if continued { CONTINUATION } else { LAUNCH };
        let version = if batch {
            format!("{selected}-child")
        } else {
            selected.into()
        };
        assert_eq!(
            reopened.subagent_history.selected_version(TASK).as_deref(),
            Some(version.as_str())
        );
        let provider = TestSession::new(false);
        let mode = AgentMode::Build;
        let mut ctx = stub_ctx_with(&mode, None, Some(NEXT));
        ctx.subagent_history = reopened.subagent_history.clone();
        ctx.provider = provider.provider.clone();
        let dir = reopened.dir.clone();
        let running = Arc::new(Mutex::new(Some(reopened)));
        ctx.subagent_history
            .bind_source(Arc::new(StoredTaskHistories(Arc::downgrade(&running))));
        let tasks = smol::block_on(BackgroundTasks::spawn(dir, session_id())).unwrap();
        let result = smol::block_on(tasks.execute(
            &ctx,
            TaskRequest {
                task: TaskIdentity::Continue(TASK.into()),
                call_id: NEXT.into(),
                prompt: Some(NEXT.into()),
                label: TASK.into(),
                mode: None,
                profile: None,
                model: Default::default(),
                limits: None,
                output_schema: None,
            },
            false,
        ));
        smol::block_on(tasks.shutdown()).unwrap();
        let mut reopened = running.lock_blocking().take().unwrap();
        if !loaded && !durable {
            assert!(
                matches!(result, Err(error) if error == format!("{MISSING}: {TASK} at {version}"))
            );
            assert!(provider.provider.requests.lock().unwrap().is_empty());
            assert!(
                !reopened
                    .subagent_history
                    .snapshot()
                    .records()
                    .contains_key(TASK)
            );
            return;
        }
        assert!(matches!(result.unwrap(), TaskDelivery::Foreground(outcome, _) if outcome.success));
        let requests = provider.provider.requests.lock().unwrap();
        let observed = &requests[0];
        assert!(
            observed
                .iter()
                .any(|message| message.user_text() == Some(selected))
        );
        assert!(
            observed
                .iter()
                .any(|message| message.user_text() == Some(NEXT))
        );
        assert!(
            !observed
                .iter()
                .any(|message| message.user_text() == Some(STALE))
        );
        if !continued {
            assert!(
                !observed
                    .iter()
                    .any(|message| message.user_text() == Some(CONTINUATION))
            );
        }
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                NEXT,
                "task",
                serde_json::json!({"task_id": TASK}),
            )],
            ..Default::default()
        });
        history.push(tool_result(NEXT));
        reopened
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();
        drop(reopened);

        let mut reopened = store_in(&tmp);
        reopened.load_task_history(TASK).unwrap();
        let lease = reopened
            .subagent_history
            .continue_task_with(TASK, Default::default())
            .unwrap();
        let messages = lease.history().unwrap();
        assert_eq!(messages[0].user_text(), Some(selected));
        assert!(
            messages
                .iter()
                .any(|message| message.user_text() == Some(NEXT))
        );
        assert_eq!(
            reopened.subagent_history.selected_version(TASK).as_deref(),
            Some(NEXT)
        );
    }

    const TASK_INJECTION_MISSING: &str = "turn ended without task injection";

    const TITLE_STILL_ASKED: &str =
        "the session must stop while its title request is still unanswered";

    const TITLE_NEVER_ASKED: &str = "the title was never asked for";

    const CONTEXT_UNPUBLISHED: &str = "the session published no context snapshot";

    /// Fails every request, as a provider that lost its connection does.
    struct FailingChild;

    impl Provider for FailingChild {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async { Err(AgentError::Channel) })
        }

        fn list_models(
            &self,
        ) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A background task `id` the main chat started, once it failed.
    async fn failed_background_child(tasks: &BackgroundTasks, id: &str) -> TaskCard {
        let task_id =
            admit_background_child(tasks, id, AgentMode::Build, Arc::new(FailingChild)).await;
        loop {
            let changed = tasks.listen();
            let card = tasks.resident_status(&task_id).unwrap();
            if card.state == FAILED_STATE {
                return card;
            }
            changed.await;
        }
    }

    #[test]
    fn interactive_events_broadcast_to_a_second_native_subscriber() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(false).await;
            let observer = handle.events.subscribe();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, async {
                loop {
                    let event = handle.event_rx.recv_sequenced_async().await.unwrap();
                    if event.sequence <= observer.snapshot.sequence {
                        continue;
                    }
                    let observed = observer.recv_sequenced_async().await.unwrap();
                    assert_eq!(observed.sequence, event.sequence);
                    assert_eq!(observed.epoch, event.epoch);
                    assert!(Arc::ptr_eq(&observed.envelope, &event.envelope));
                    if matches!(event.envelope.event, AgentEvent::Done { .. }) {
                        break;
                    }
                }
            })
            .await;
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn interactive_session_publishes_its_context_at_init_and_after_a_turn() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let latest = || {
                handle
                    .context_store()
                    .latest(&ContextKey::Main)
                    .expect(CONTEXT_UNPUBLISHED)
            };
            within(CONTEXT_UNPUBLISHED, async {
                while handle.context_store().latest(&ContextKey::Main).is_none() {
                    smol::future::yield_now().await;
                }
            })
            .await;
            let initial = latest();
            assert_eq!(initial.readiness, ContextReadiness::PreparedNextRequest);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            assert!(latest().usage.messages > initial.usage.messages);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn interactive_session_previews_its_own_tools() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let preview = handle.tools_preview();
            assert!(Arc::ptr_eq(&preview.registry, &session.registry));
            assert_eq!(
                preview.profile_name(),
                crate::prompt::profile::BUILTIN_PROFILE_NAME
            );
            shutdown_interactive(handle).await;
        });
    }

    /// A user's guidance a running task never read comes back with the task's result, as the
    /// agent's own does.
    #[test]
    fn a_users_guidance_a_task_never_read_comes_back_with_its_result() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_responses, _starts, task_id) = background_child(tasks, CONTROL_TASK_ID).await;
            within(
                NO_CONTROL_REPLY,
                request_guide(&handle, &task_id, false).recv_async(),
            )
            .await
            .unwrap()
            .unwrap();

            tasks.cancel(&task_id).await.unwrap();
            within(TASK_NEVER_SETTLED, async {
                loop {
                    let changed = tasks.listen();
                    if tasks.active_count() == 0 {
                        return;
                    }
                    changed.await;
                }
            })
            .await;
            let result = tasks.status(&task_id).unwrap().result.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(
                result[UNDELIVERED_GUIDANCE_FIELD],
                serde_json::json!([CHANGE_PROMPT])
            );
        });
    }

    /// A tab that lists what its tasks never read takes a user's unread guidance back instead
    /// of handing it to the agent.
    #[test]
    fn a_tab_session_withdraws_a_users_unread_guidance() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                guidance_end: GuidanceEnd::Withdraw,
                ..TabRuntime::default()
            });
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_responses, _starts, task_id) = background_child(tasks, CONTROL_TASK_ID).await;
            within(
                NO_CONTROL_REPLY,
                request_guide(&handle, &task_id, false).recv_async(),
            )
            .await
            .unwrap()
            .unwrap();
            let changes = handle.task_guidance.changes();

            tasks.cancel(&task_id).await.unwrap();
            let withdrawn = within(TASK_NEVER_SETTLED, async {
                loop {
                    let change = changes.recv_async().await.unwrap();
                    if !change.withdrawn.is_empty() {
                        return change.withdrawn;
                    }
                }
            })
            .await;
            within(TASK_NEVER_SETTLED, async {
                loop {
                    let changed = tasks.listen();
                    if tasks.active_count() == 0 {
                        return;
                    }
                    changed.await;
                }
            })
            .await;
            let result = tasks.status(&task_id).unwrap().result.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(
                withdrawn
                    .iter()
                    .map(|guidance| guidance.text.as_str())
                    .collect::<Vec<_>>(),
                [CHANGE_PROMPT]
            );
            assert_eq!(result.get(UNDELIVERED_GUIDANCE_FIELD), None);
        });
    }

    /// Asks the session to guide `task_id` with [`CHANGE_PROMPT`].
    fn request_guide(
        handle: &InteractiveHandle,
        task_id: &str,
        interrupt: bool,
    ) -> Receiver<Result<TaskGuideReceipt, ControlError>> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::GuideTask {
                    task_id: task_id.into(),
                    message: QueuedMessage {
                        text: CHANGE_PROMPT.into(),
                        images: Vec::new(),
                        mentions: Vec::new(),
                        commits: Vec::new(),
                        paste_ranges: Vec::new(),
                    },
                    interrupt,
                    reply,
                }
                .into(),
            )
            .unwrap();
        response
    }

    #[test_case(false; "guide")]
    #[test_case(true; "interrupt")]
    fn a_users_guidance_reaches_a_running_task_as_written_while_the_main_run_holds_the_turn(
        interrupt: bool,
    ) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (unanswered, scripted) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(scripted);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_responses, _starts, task_id) = background_child(tasks, CONTROL_TASK_ID).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let receipt = request_guide(&handle, &task_id, interrupt)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();
            assert_eq!(receipt.task_id, task_id);
            let queued = within(NO_GUIDANCE_ANNOUNCED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::TaskGuidanceQueued { text, .. } = envelope.event {
                        return text;
                    }
                }
            })
            .await;
            assert_eq!(queued, CHANGE_PROMPT);
            unanswered
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    #[test_case(false, PromptAdmission::Steer; "guide")]
    #[test_case(true, PromptAdmission::Interrupt; "interrupt")]
    fn a_users_guidance_reaches_a_live_subagent_as_written(
        interrupt: bool,
        admission: PromptAdmission,
    ) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let (queue, _receiver) = steering_queue();
            announce_live_subagent(&handle, &queue);
            let receipt = request_guide(&handle, CHILD_TASK, interrupt)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();
            assert_eq!(receipt.state, TaskGuideState::LiveSubagent);
            let entries = queue.entries();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].text, CHANGE_PROMPT);
            assert_eq!(entries[0].admission, admission);
            assert_eq!(
                handle
                    .task_guidance
                    .listing(CHILD_TASK)
                    .map(|listing| listing.items),
                Some(entries)
            );
            shutdown_interactive(handle).await;
        });
    }

    /// Tells the session's observers a live subagent of [`CHILD_TASK`] reads `queue`.
    fn announce_live_subagent(handle: &InteractiveHandle, queue: &SteeringQueue) {
        handle
            .events
            .publish(Envelope {
                event: AgentEvent::TextDelta {
                    text: ANSWER.into(),
                },
                subagent: Some(SubagentInfo {
                    steer_tx: Some(queue.clone()),
                    ..child()
                }),
                run_id: 0,
                task: None,
            })
            .unwrap();
    }

    /// Tells the session's observers the live subagent of [`CHILD_TASK`] closed.
    fn close_live_subagent(handle: &InteractiveHandle) {
        let child = child();
        handle
            .events
            .publish(Envelope {
                event: AgentEvent::SubagentHistory {
                    task_id: child.task_id,
                    root_tool_use_id: child.parent_tool_use_id.clone(),
                    parent_tool_use_id: child.parent_tool_use_id,
                    name: child.name,
                    model: String::new(),
                    messages: Vec::new(),
                    spec: None,
                },
                subagent: None,
                run_id: 0,
                task: None,
            })
            .unwrap();
    }

    const GUIDED_A_CLOSED_SUBAGENT: &str =
        "a guide to a live subagent that closed must take the stored path";

    #[test_case(true; "closed_by_its_history")]
    #[test_case(false; "its_queue_is_no_longer_read")]
    fn a_guide_after_a_live_subagent_closes_takes_the_stored_path(history: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let (queue, receiver) = steering_queue();
            announce_live_subagent(&handle, &queue);
            if history {
                close_live_subagent(&handle);
            } else {
                drop(receiver);
            }

            let answer = within(
                NO_CONTROL_REPLY,
                request_guide(&handle, CHILD_TASK, false).recv_async(),
            )
            .await
            .unwrap();

            assert!(
                matches!(
                    &answer,
                    Err(ControlError::Guide(GuideError::UnknownTask(task_id))) if task_id == CHILD_TASK
                ),
                "{GUIDED_A_CLOSED_SUBAGENT}: {answer:?}"
            );
            assert!(queue.entries().is_empty());
            shutdown_interactive(handle).await;
        });
    }

    /// A continued live subagent reads a queue of its own, so guidance reaches that one rather
    /// than the queue its ended invocation left behind.
    #[test]
    fn a_live_subagent_is_reached_through_the_registry_after_a_continuation() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let (ended, ended_receiver) = steering_queue();
            announce_live_subagent(&handle, &ended);
            drop(ended_receiver);
            let (continued, _continued_receiver) = steering_queue();
            announce_live_subagent(&handle, &continued);

            request_guide(&handle, CHILD_TASK, false)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();

            assert!(ended.entries().is_empty());
            assert_eq!(
                continued
                    .entries()
                    .into_iter()
                    .map(|entry| entry.text)
                    .collect::<Vec<_>>(),
                [CHANGE_PROMPT]
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_users_message_continues_a_failed_background_task_for_its_subscribers() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.tab.task_host = true;
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let failed = failed_background_child(tasks, FAILED_TASK_ID).await;

            let receipt = request_guide(&handle, &failed.task_id, false)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();

            assert_eq!(receipt.task_id, failed.task_id);
            let TaskGuideState::Continuing { call_id, outcome } = receipt.state else {
                panic!("expected a continuation, got {:?}", receipt.state);
            };
            let admitted = within(NO_CONTINUED_ADMISSION, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::TaskAdmitted(card) = envelope.event
                        && card.call_id == call_id
                    {
                        return card;
                    }
                }
            })
            .await;
            assert_eq!(admitted.task_id, failed.task_id);
            let continued = outcome.recv().await.unwrap().unwrap();
            assert_eq!(continued.task_id, failed.task_id);
            assert_eq!(continued.call_id, call_id);
            assert_ne!(continued.invocation_id, failed.invocation_id);
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_users_message_continues_a_task_a_stop_cancelled_and_reopens_admission() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.tab.task_host = true;
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_responses, _starts, task_id) = background_child(tasks, CANCELLED_TASK_ID).await;
            tasks.stop().await.unwrap();
            let cancelled = tasks.resident_status(&task_id).unwrap();
            assert_eq!(cancelled.state, CANCELLED_STATE);
            let stopped_generation = tasks.generation();

            let receipt = request_guide(&handle, &task_id, false)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();

            let TaskGuideState::Continuing { outcome, .. } = receipt.state else {
                panic!("expected a continuation, got {:?}", receipt.state);
            };
            assert!(tasks.generation() > stopped_generation, "{NOT_REARMED}");
            let continued = outcome.recv().await.unwrap().unwrap();
            assert_eq!(continued.task_id, task_id);
            assert_ne!(continued.invocation_id, cancelled.invocation_id);
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn background_reminders_do_not_repeat_by_default_or_wake_idle_parent() {
        const CHILD: &str = "reminder-child";
        const RESPONSE_GROUPS: u32 = 16;
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_child, _, task_id) = background_child(tasks, CHILD).await;
            for index in 0..=RESPONSE_GROUPS {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let run = handle.run_rx.recv_async().await.unwrap();
                assert!(!run.automatic);
                assert!(run.task_event_ids.is_empty());
                let requests = session.provider.requests.lock().unwrap();
                assert_eq!(requests.len(), index as usize + 1);
                let snapshots: Vec<_> = requests
                    .last()
                    .unwrap()
                    .iter()
                    .filter(|message| {
                        message.standing_reminder == Some(StandingReminderKind::BackgroundWork)
                    })
                    .collect();
                assert_eq!(snapshots.len(), 1);
                assert!(
                    snapshots
                        .last()
                        .unwrap()
                        .first_text_content()
                        .unwrap()
                        .contains(&task_id)
                );
                assert!(handle.run_rx.is_empty());
            }
            shutdown_interactive(handle).await;
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            let records = database.background_tasks(session_id()).unwrap();
            assert!(
                records
                    .iter()
                    .all(|record| record.events.iter().all(|event| !event.accepted))
            );
        });
    }

    #[test_case(false; "terminal_after_final_answer")]
    #[test_case(true; "report_while_sibling_active")]
    fn background_delivery_starts_another_parent_run_without_user_input(report: bool) {
        const CHILD: &str = "detached-child";
        const SIBLING: &str = "detached-sibling";
        const REPORT_CALL: &str = "report-call";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let first = handle.run_rx.recv_async().await.unwrap();
            assert!(!first.automatic);
            let (child, starts, task_id) = background_child(tasks, CHILD).await;
            let sibling = if report {
                Some(background_child(tasks, SIBLING).await)
            } else {
                None
            };
            child
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![if report {
                            ContentBlock::tool_use(
                                REPORT_CALL,
                                "report_to_parent",
                                serde_json::json!({"message": ANSWER}),
                            )
                        } else {
                            ContentBlock::Text {
                                text: ANSWER.into(),
                            }
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(if report {
                        StopReason::ToolUse
                    } else {
                        StopReason::EndTurn
                    }),
                    ..Default::default()
                })
                .unwrap();
            if report {
                starts.recv_async().await.unwrap();
            }
            let (text, origin) = wait_for_task_injection(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let second = handle.run_rx.recv_async().await.unwrap();
            assert!(second.automatic);
            assert!(second.run_id > first.run_id);
            assert_eq!(second.task_event_ids.len(), 1);
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, PROMPT]);
            {
                let requests = session.provider.requests.lock().unwrap();
                let message = requests
                    .last()
                    .unwrap()
                    .iter()
                    .find(|message| message.task_event.as_ref() == Some(&origin))
                    .unwrap();
                assert_eq!(message.user_text(), Some(text.as_str()));
            }
            assert_eq!(origin.task_id, task_id);
            assert_eq!(origin.event_id, second.task_event_ids[0]);
            assert_eq!(
                origin.invocation_id,
                tasks.status(&task_id).unwrap().invocation_id
            );
            assert!(text.contains(ANSWER));
            assert!(!text.contains(&origin.invocation_id));
            assert!(!text.contains(&origin.event_id));
            assert!(!text.contains("tool_output"));
            if report {
                assert_eq!(tasks.active_count(), 2);
            }
            shutdown_interactive(handle).await;
            drop(sibling);
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &second.task_event_ids[0])
                    .unwrap()
            );
        });
    }

    /// A background task that fails reports back as one that finishes does, so its idle parent
    /// wakes on the failure without a prompt and the report is accepted once.
    #[test]
    fn a_failed_background_task_wakes_its_idle_parent() {
        const CHILD: &str = "failing-child";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let first = handle.run_rx.recv_async().await.unwrap();
            let task_id =
                admit_background_child(tasks, CHILD, AgentMode::Build, Arc::new(FailingChild))
                    .await;
            let (_, origin) = wait_for_task_injection(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let woken = handle.run_rx.recv_async().await.unwrap();
            assert!(woken.automatic);
            assert_eq!(woken.started_by, Some(StartedBy::Background));
            assert!(woken.run_id > first.run_id);
            assert_eq!(woken.task_event_ids, [origin.event_id.as_str()]);
            assert_eq!(origin.task_id, task_id);
            assert_eq!(tasks.resident_status(&task_id).unwrap().state, FAILED_STATE);
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, PROMPT]);
            shutdown_interactive(handle).await;
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap()
            );
        });
    }

    fn handed_over() -> AgentReply {
        let handed_over = HandBack {
            hold: Some("hld_1".to_owned()),
            ..HandBack::waiting(WAKE_TAB)
        };
        AgentReply::Ok(serde_json::to_value(handed_over).unwrap())
    }

    fn approval_waits() -> AgentReply {
        AgentReply::Ok(
            serde_json::json!({"tab": WAKE_TAB, "approval": "apr_send-reply-1", "status": "waiting"}),
        )
    }

    /// The user answering a tab the agent waits for, after the call that asked ended, wakes the
    /// idle session once with what they did: a hand-back with their note, or an approved op with
    /// its outcome.
    #[test_case(
        serde_json::json!({"action": "handoff", "reason": "log in"}),
        handed_over(),
        HandBack { state: HandBackState::HandedBack, note: Some(WAKE_NOTE.to_owned()), ..HandBack::waiting(WAKE_TAB) },
        WAKE_NOTE ; "hand_back"
    )]
    #[test_case(
        serde_json::json!({"action": "perform", "op": "click", "element": "e1", "guard": "g", "approve": "send the reply"}),
        approval_waits(),
        HandBack { state: HandBackState::Approved, outcome: Some(serde_json::json!({"said": WAKE_OUTCOME})), ..HandBack::waiting(WAKE_TAB) },
        WAKE_OUTCOME ; "approved_op"
    )]
    fn the_users_answer_wakes_the_idle_session_once(
        call: Value,
        asked: AgentReply,
        back: HandBack,
        said: &str,
    ) {
        const CALL: &str = "handoff-call";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let first = handle.run_rx.recv_async().await.unwrap();
            let (fake, _turn) = installed(None, asked);
            let mut ctx = stub_ctx_with(&AgentMode::Build, None, Some(CALL));
            ctx.background = Some(tasks.clone());
            let handoff = BrowserTool.parse(&call).unwrap().execute(&ctx).await;
            assert!(!handoff.is_error, "{:?}", handoff.output);
            tasks
                .settle_launches(&[Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: CALL.into(),
                        content: String::new(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Default::default()
                }])
                .await
                .unwrap();
            fake.awaited.recv_async().await.unwrap();

            fake.hand_back
                .send(AgentReply::Ok(serde_json::to_value(back).unwrap()))
                .unwrap();

            let (text, origin) = wait_for_task_injection(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let woken = handle.run_rx.recv_async().await.unwrap();
            assert!(woken.automatic);
            assert!(woken.run_id > first.run_id);
            assert_eq!(woken.task_event_ids, [origin.event_id.as_str()]);
            assert!(text.contains(said), "{text}");
            shutdown_interactive(handle).await;
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, PROMPT]);
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap()
            );
        });
    }

    /// A background task that finishes before anyone prompted the session wakes it all the same,
    /// and its report is accepted once.
    #[test]
    fn a_background_task_wakes_a_session_nobody_prompted() {
        const CHILD: &str = "unprompted-child";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let task_id =
                admit_background_child(tasks, CHILD, AgentMode::Build, Arc::new(FailingChild))
                    .await;
            let (_, origin) = within(
                UNPROMPTED_WAKE_MISSED,
                wait_for_task_injection(&handle.event_rx),
            )
            .await;
            within(UNPROMPTED_WAKE_MISSED, wait_for_turn(&handle.event_rx)).await;
            let woken = handle.run_rx.recv_async().await.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(
                woken.started_by,
                Some(StartedBy::Background),
                "{UNPROMPTED_WAKE_MISSED}"
            );
            assert_eq!(origin.task_id, task_id, "{UNPROMPTED_WAKE_MISSED}");
            assert_eq!(
                woken.task_event_ids,
                [origin.event_id.as_str()],
                "{UNPROMPTED_WAKE_MISSED}"
            );
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap(),
                "{UNPROMPTED_WAKE_MISSED}"
            );
        });
    }

    /// A session records what a turn spent and said whether or not anyone
    /// reads its events: a client stream that drops mid-turn still leaves
    /// the turn's spend in the ledger once and its answer saved.
    #[test]
    fn a_turn_whose_client_stream_drops_is_ledgered_once_and_saved() {
        const INPUT_TOKENS: u64 = 120;
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, scripted) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(scripted);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            drop(handle.event_rx);
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    usage: TokenUsage {
                        input: INPUT_TOKENS,
                        ..TokenUsage::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;

            let chat = UsageLedger::open(&session.state_dir)
                .unwrap()
                .lifetime()
                .unwrap()
                .by_purpose
                .into_iter()
                .find(|slice| slice.label == LedgerPurpose::Chat.storage_name())
                .unwrap();
            assert_eq!((chat.turns, chat.input), (1, INPUT_TOKENS));
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert!(stored.messages().iter().any(|item| matches!(
                &item.kind,
                HistoryItemKind::AssistantText { text, .. } if text == ANSWER
            )));
        });
    }

    #[test_case(false; "acp_opt_out")]
    #[test_case(true; "sdk_opt_in")]
    fn background_capability_requires_explicit_session_opt_in(enabled: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(enabled).await;
            assert_eq!(handle.background.is_some(), enabled);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_session_stops_without_waiting_for_its_title() {
        smol::block_on(async {
            let session = TestSession {
                titles: true,
                ..TestSession::new(false)
            };
            let (hold, held) = flume::bounded(0);
            *session.provider.title_hold.lock().unwrap() = Some(hold);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            within(TITLE_NEVER_ASKED, held.recv_async()).await.unwrap();

            within(SESSION_NEVER_STOPPED, shutdown_interactive(handle)).await;

            assert!(!held.is_disconnected(), "{TITLE_STILL_ASKED}");
        });
    }

    /// Waits for the title the session generated.
    async fn titled(handle: &InteractiveHandle) -> String {
        within(TITLE_NEVER_ARRIVED, async {
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                if let AgentEvent::SessionTitle {
                    title: Some(title), ..
                } = envelope.event
                {
                    break title;
                }
            }
        })
        .await
    }

    #[test]
    fn a_title_answered_before_the_session_stops_is_stored() {
        smol::block_on(async {
            let session = TestSession {
                titles: true,
                ..TestSession::new(false)
            };
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let titled = titled(&handle).await;

            within(SESSION_NEVER_STOPPED, shutdown_interactive(handle)).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.title, titled);
        });
    }

    #[test]
    fn busy_report_is_acknowledged_from_saved_history_without_an_idle_claim() {
        const CHILD: &str = "busy-child";
        const REPORT_CALL: &str = "busy-report";
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let tasks = handle.background.as_ref().unwrap();
            let (child, starts, task_id) = background_child(tasks, CHILD).await;
            child
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            REPORT_CALL,
                            "report_to_parent",
                            serde_json::json!({"message": ANSWER}),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            starts.recv_async().await.unwrap();
            assert!(tasks.has_pending());
            let answer = || StreamResponse {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: ANSWER.into(),
                    }],
                    ..Default::default()
                },
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            };
            responses.send(answer()).unwrap();
            session.started.recv_async().await.unwrap();
            assert!(!tasks.has_pending());
            let origin = {
                let requests = session.provider.requests.lock().unwrap();
                requests
                    .last()
                    .unwrap()
                    .iter()
                    .find_map(|message| message.task_event.as_ref().cloned())
                    .unwrap()
            };
            let (text, injected_origin) = wait_for_task_injection(&handle.event_rx).await;
            assert_eq!(injected_origin, origin);
            assert_eq!(origin.task_id, task_id);
            assert!(text.contains(ANSWER));
            responses.send(answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().collect();
            assert_eq!(runs.len(), 1);
            assert!(runs[0].task_event_ids.is_empty());
            shutdown_interactive(handle).await;
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap()
            );
            let record = database
                .background_tasks(session_id())
                .unwrap()
                .into_iter()
                .find(|record| record.task_id == task_id)
                .unwrap();
            assert!(
                record
                    .events
                    .iter()
                    .any(|event| event.event_id == origin.event_id && event.accepted)
            );
        });
    }

    #[test]
    fn stopping_background_work_suppresses_late_wakes_and_next_user_turn_is_not_cancelled() {
        const CHILD: &str = "stopped-child";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let tasks = handle.background.as_ref().unwrap();
            let _child = background_child(tasks, CHILD).await;
            tasks.stop().await.unwrap();
            assert_eq!(tasks.active_count(), 0);
            assert!(!tasks.has_pending());
            handle.stop_work().unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, SECOND_PROMPT]);
            assert!(handle.run_rx.try_iter().all(|run| !run.automatic));
            shutdown_interactive(handle).await;
        });
    }

    const PROMPT_AFTER_STOP_CANCELLED: &str =
        "a prompt sent after an idle stop must run, never be cancelled by that stop";

    const STOP_NEVER_HELD: &str = "the loop must reach its queue after an idle stop";

    const RACED_STOP_LEFT_WORK: &str =
        "an idle stop that raced the next prompt must still stop the session's work";

    const STOPPED_CHILD: &str = "stopped-child";

    /// The ordering of an idle stop racing the next prompt: the loop found no stop waiting and
    /// is about to claim when the stop and then the prompt arrive.
    #[test_case(|handle| assert_eq!(handle.cancel_run(CancelTarget::Current), CancelOutcome::Idle) ; "a_tabs_stop_while_idle")]
    #[test_case(|handle| handle.run_command(AgentCommand::CancelAll).unwrap() ; "cancelling_every_run")]
    fn a_prompt_sent_right_after_an_idle_stop_runs(stop: fn(&InteractiveHandle)) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let _child = background_child(tasks, STOPPED_CHILD).await;
            let (held, release) = handle.pick_hold.arm_claim();
            handle.queue.sender().wake_dispatch();
            within(STOP_NEVER_HELD, held.recv_async()).await.unwrap();
            stop(&handle);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            release.send(()).unwrap();
            let reason = run_ended(&handle.event_rx).await;
            assert_eq!(
                (reason, session.provider.user_prompts()),
                (DoneReason::EndTurn, vec![PROMPT.to_owned()]),
                "{PROMPT_AFTER_STOP_CANCELLED}"
            );
            assert_eq!(tasks.active_count(), 0, "{RACED_STOP_LEFT_WORK}");
            shutdown_interactive(handle).await;
        });
    }

    /// The loop found no stop waiting and is about to claim when the prompt and then a stop
    /// arrive: the stop came after the prompt, so it stops the prompt's run.
    #[test]
    fn a_stop_sent_after_a_prompt_was_queued_cancels_its_run() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let (held, release) = handle.pick_hold.arm_claim();
            handle.queue.sender().wake_dispatch();
            within(STOP_NEVER_HELD, held.recv_async()).await.unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.stop_work().unwrap();
            release.send(()).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::Cancelled);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_stop_sent_during_a_run_cancels_that_run() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let (_responses, answers) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answers);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.stop_work().unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::Cancelled);
            shutdown_interactive(handle).await;
        });
    }

    const STEERS_NEVER_HELD: &str = "the run must look for steers after its answer";

    const STEER_ENDED_WITH_THE_RUN: &str =
        "a steer the run had not taken when a boundary ended it must run next, never end with it";

    const BOUNDARY_LEFT_THE_QUEUE: &str =
        "a restore must move the queue past the run before it, as a tab's boundary does";

    /// The run, held as it looks for steers once its answer is in, hears a profile switch end
    /// it before it takes the steer waiting: the steer waits for the next run.
    #[test]
    fn a_steer_waiting_when_a_profile_switch_ends_the_run_runs_next() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, answers) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answers);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.steer(prompt(SECOND_PROMPT)).unwrap();
            let (held, release) = handle.pick_hold.arm_steers();
            responses.send(text_answer()).unwrap();
            within(STEERS_NEVER_HELD, held.recv_async()).await.unwrap();

            transition(&handle, profile_switch()).await.unwrap();
            release.send(()).unwrap();
            responses.send(text_answer()).unwrap();
            let ended = run_ended(&handle.event_rx).await;
            let next = within(STEER_ENDED_WITH_THE_RUN, run_ended(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                (ended, next, session.provider.user_prompts()),
                (
                    DoneReason::Cancelled,
                    DoneReason::EndTurn,
                    vec![PROMPT.to_owned(), SECOND_PROMPT.to_owned()]
                ),
                "{STEER_ENDED_WITH_THE_RUN}"
            );
        });
    }

    #[test_case(RestoreKind::Rewind; "rewind")]
    #[test_case(RestoreKind::Revert; "revert")]
    fn a_restore_moves_the_queue_past_the_run_before_it(kind: RestoreKind) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, message) = spawn_after_a_prompt(&session).await;
            let item = stored_prompt_item(&session.state_dir, message);
            let ran = handle.queue.generations().current();

            let outcome = restore_now(&handle, kind, item).await;
            let waits_under = handle.queue.generations().current();
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    outcome,
                    Ok(RestoreOutcome::Rewound(_) | RestoreOutcome::Applied)
                ),
                "{outcome:?}"
            );
            assert!(waits_under > ran, "{BOUNDARY_LEFT_THE_QUEUE}");
        });
    }

    const MAILED_AGAIN: &str = "the deploy is waiting on review";

    const WOKEN_ONCE: &str = "a mailbox wake must start one run and reach the model once";

    const PROMPT_BEFORE_WAKE: &str = "a queued prompt must start before a wake that has not";

    const HELD_UNTIL_PROMPT: &str = "a suppressed session must hold wakes until a prompt";

    const RESUMED_ONCE: &str = "a cut-off turn must resume on its own, once";

    const UNPROMPTED_WAKE_MISSED: &str =
        "a background task that finishes before any prompt must wake the session";

    const LEFT_FOR_A_PROMPT: &str =
        "without automatic resuming, what was cut off waits for a client's prompt";
    const PROMPT_ENDS_OFFER: &str = "a client's prompt must end the resume a tab offers";

    const STOP_HOLDS_WAKES: &str = "a stop must hold wakes and save why, at rest or mid-run";

    const CLOSE_KEEPS_WAKES: &str =
        "the stop that closes a session must not hold its wakes on the next load";

    fn stored_mentions(items: &[HistoryItem], text: &str) -> usize {
        items
            .iter()
            .filter(|item| matches!(&item.kind, HistoryItemKind::User { text: said, .. } if said.contains(text)))
            .count()
    }

    #[test]
    fn a_mailbox_wake_starts_one_run_and_is_never_delivered_twice() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true, false], "{WOKEN_ONCE}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .map(|request| mentions(request, MAILED))
                    .collect::<Vec<_>>(),
                [1, 1],
                "{WOKEN_ONCE}"
            );
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                stored_mentions(stored.messages(), MAILED),
                1,
                "{WOKEN_ONCE}"
            );
        });
    }

    #[test]
    fn a_wake_that_arrives_with_a_queued_prompt_rides_with_the_prompt() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false, false], "{PROMPT_BEFORE_WAKE}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, RETRIED_PROMPT],
                "{PROMPT_BEFORE_WAKE}"
            );
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[1], MAILED), 1, "{PROMPT_BEFORE_WAKE}");
        });
    }

    #[test]
    fn a_background_completion_during_a_run_never_starts_ahead_of_a_queued_prompt() {
        const CHILD: &str = "queued-behind-child";
        const REPORTED: &str = "the flaky test is fixed";
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            child
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: REPORTED.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            tasks.notified().await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false], "{PROMPT_BEFORE_WAKE}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, PROMPT, SECOND_PROMPT],
                "{PROMPT_BEFORE_WAKE}"
            );
            let requests = session.provider.requests.lock().unwrap();
            let reported: Vec<_> = requests
                .iter()
                .map(|request| mentions(request, REPORTED))
                .collect();
            assert_eq!(reported, [0, 1, 1], "{PROMPT_BEFORE_WAKE}");
        });
    }

    #[test]
    fn a_suppressed_session_holds_wakes_until_a_prompt_clears_it() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let mut stored = SessionStore::open_in(
                session.state_dir.clone(),
                session_id(),
                &session.project.to_string_lossy(),
                MODEL_SPEC,
            )
            .unwrap();
            let mut held = WakeSuppression::default();
            held.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
            held.save(&mut stored.session.meta);
            stored.save().unwrap();
            drop(stored);
            let handle = session.spawn_session(true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            SessionMailbox::notify(session_id(), MAILED_AGAIN.into(), true).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, true], "{HELD_UNTIL_PROMPT}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[0], MAILED), 1, "{HELD_UNTIL_PROMPT}");
            assert_eq!(
                mentions(&requests[1], MAILED_AGAIN),
                1,
                "{HELD_UNTIL_PROMPT}"
            );
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(!meta.automatic_wakes_suppressed, "{HELD_UNTIL_PROMPT}");
        });
    }

    #[test]
    fn a_stop_suppresses_wakes_and_saves_the_suppression() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.stop_work().unwrap();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.stop_work().unwrap();
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false], "{STOP_HOLDS_WAKES}");
            assert_eq!(session.provider.user_prompts(), [PROMPT, SECOND_PROMPT]);
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[1], MAILED), 1, "{STOP_HOLDS_WAKES}");
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(meta.automatic_wakes_suppressed, "{STOP_HOLDS_WAKES}");
            assert_eq!(
                meta.wakes_suppressed_reason.as_deref(),
                Some(WAKES_SUPPRESSED_STOP_REQUESTED),
                "{STOP_HOLDS_WAKES}"
            );
        });
    }

    #[test_case(false ; "at_rest")]
    #[test_case(true ; "mid_run")]
    fn the_stop_that_closes_a_session_leaves_its_wakes_free(mid_run: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let _responses = mid_run.then(|| hold_requests(&session));
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            if mid_run {
                session.started.recv_async().await.unwrap();
            } else {
                wait_for_turn(&handle.event_rx).await;
            }
            handle.queue.fence_for_stop();
            handle.stop_work().unwrap();
            shutdown_interactive(handle).await;

            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(!meta.automatic_wakes_suppressed, "{CLOSE_KEEPS_WAKES}");
        });
    }

    const WAKES_UNPUBLISHED: &str =
        "the runtime must tell its controllers each time the wakes it holds move, and only then";

    /// A stop between runs holds the wakes, a second stop changes nothing, and the prompt
    /// after them lets the wakes go.
    #[test]
    fn a_stop_and_the_prompt_after_it_publish_the_wakes_the_session_holds() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            for _ in 0..2 {
                loop_rested(&handle).await;
                handle.stop_work().unwrap();
            }
            loop_rested(&handle).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let mut published = Vec::new();
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                match &envelope.event {
                    AgentEvent::SessionState(change) => {
                        if let SessionStateChange::Wakes(wakes) = &**change {
                            published.push((wakes.suppressed(), wakes.reason().map(str::to_owned)));
                        }
                    }
                    AgentEvent::Done { .. } if envelope.subagent.is_none() => break,
                    _ => {}
                }
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                published,
                [
                    (true, Some(WAKES_SUPPRESSED_STOP_REQUESTED.to_owned())),
                    (false, None)
                ],
                "{WAKES_UNPUBLISHED}"
            );
        });
    }

    const PROVIDER_FAILED: &str = "the provider failed the run";

    /// The wakes the session publishes next, held or not and why.
    async fn next_wakes(events: &NativeSubscription) -> (bool, Option<String>) {
        loop {
            if let AgentEvent::SessionState(change) =
                events.recv_async().await.expect(EVENTS_CLOSED).event
                && let SessionStateChange::Wakes(wakes) = *change
            {
                return (wakes.suppressed(), wakes.reason().map(str::to_owned));
            }
        }
    }

    #[test]
    fn a_failed_run_and_the_prompt_after_it_publish_the_wakes_the_session_holds() {
        smol::block_on(async {
            let session = TestSession::new(false);
            session
                .provider
                .errors
                .lock()
                .unwrap()
                .push(AgentError::Config {
                    message: PROVIDER_FAILED.into(),
                });
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let failed = within(WAKES_UNPUBLISHED, next_wakes(&handle.event_rx)).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            let prompted = within(WAKES_UNPUBLISHED, next_wakes(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                [failed, prompted],
                [
                    (true, Some(WAKES_SUPPRESSED_RUN_ERROR.to_owned())),
                    (false, None)
                ],
                "{WAKES_UNPUBLISHED}"
            );
        });
    }

    const WAKE_AFTER_A_FAILED_SAVE: &str =
        "a run whose save failed ended cleanly, so it holds no wakes and a wake starts a run";

    /// The run ends cleanly and its save fails, as a locked database fails it. The save is
    /// owed and retried, which is no run that ended badly.
    #[test]
    fn a_wake_after_a_run_whose_save_failed_starts_a_run() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            SessionWriter::shared(&session.state_dir)
                .fail_next_save_sync(StorageError::Io(io::Error::other(EVENT_WRITE_FAILED)).into());
            responses.send(text_answer()).unwrap();
            let (mut errors, mut held) = (Vec::new(), Vec::new());
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                match envelope.event {
                    AgentEvent::Error { message } => errors.push(message),
                    AgentEvent::SessionState(change) => {
                        if let SessionStateChange::Wakes(wakes) = *change {
                            held.push(wakes.suppressed());
                        }
                    }
                    AgentEvent::Done { .. } if envelope.subagent.is_none() => break,
                    _ => {}
                }
            }
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            responses.send(text_answer()).unwrap();
            within(WAKE_AFTER_A_FAILED_SAVE, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(
                errors.iter().any(|error| error.starts_with(PERSIST_FAILED)),
                "{WAKE_AFTER_A_FAILED_SAVE}: {errors:?}"
            );
            assert!(held.is_empty(), "{WAKE_AFTER_A_FAILED_SAVE}: {held:?}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .map(|request| mentions(request, MAILED))
                    .collect::<Vec<_>>(),
                [0, 1],
                "{WAKE_AFTER_A_FAILED_SAVE}"
            );
        });
    }

    const SPACE: &str = "Release";

    const HELD_BACK: &str =
        "a held space starts nothing by itself, and what waited runs once it opens";

    const PAUSED_SHELL: &str = "a pause cancels a background shell, which reports after the resume";

    const SHELL_CALL: &str = "background-shell";

    const SHELL_COMMAND: &str = "make watch";

    const SHELL_TIMEOUT_MS: u64 = 120_000;

    /// Puts `session` into a space of its own.
    fn in_a_space(session: TestSession) -> (TestSession, SpaceId) {
        let space = space(&session.state_dir, SPACE);
        let session = TestSession {
            space: Some(space),
            ..session
        };
        (session, space)
    }

    /// How many runs started by the time the loop rests.
    async fn started_at_rest(handle: &InteractiveHandle) -> usize {
        within(HELD_BACK, loop_rested(handle)).await;
        handle.run_rx.drain().count()
    }

    /// Starts a background shell of the main agent that runs until something cancels it, and
    /// names its task.
    async fn background_shell(tasks: &BackgroundTasks) -> String {
        let metadata = ShellJobMetadata {
            call_id: SHELL_CALL.into(),
            root_call_id: SHELL_CALL.into(),
            command: SHELL_COMMAND.into(),
            workdir: CWD.into(),
            timeout_ms: SHELL_TIMEOUT_MS,
            mode: AgentMode::Build.name().into(),
            eta: None,
        };
        let history = SubagentHistoryStore::default();
        let admitted = tasks
            .main_scope()
            .admit_shell(metadata, &history, |cancel, _| async move {
                cancel.cancelled().await;
                ToolDoneEvent::error(SHELL_CALL.into(), CANCELLED)
            })
            .await
            .unwrap();
        let launched = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: SHELL_CALL.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        tasks.settle_launches(&[launched]).await.unwrap();
        admitted.task_id
    }

    #[test_case(Hold::Pause; "paused")]
    #[test_case(Hold::SpentBudget; "spent")]
    fn a_wake_waits_while_its_space_is_held(hold: Hold) {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            hold.begin(&session.state_dir, space);
            let handle = session.spawn_session(true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            let early = started_at_rest(&handle).await;
            hold.end(&session.state_dir, space);
            within(HELD_BACK, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(early, 0, "{HELD_BACK}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[0], MAILED), 1, "{HELD_BACK}");
        });
    }

    /// The loop was past the space when it paused, so only the look at the pick holds the
    /// second wake.
    #[test]
    fn a_pause_between_two_wakes_holds_the_second() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let handle = session.spawn_session(true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            within(HELD_BACK, wait_for_turn(&handle.event_rx)).await;
            let first = started_at_rest(&handle).await;
            pause(&session.state_dir, space, true);
            SessionMailbox::notify(session_id(), MAILED_AGAIN.into(), true).unwrap();
            let early = started_at_rest(&handle).await;
            pause(&session.state_dir, space, false);
            within(HELD_BACK, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!([first, early], [1, 0], "{HELD_BACK}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[1], MAILED_AGAIN), 1, "{HELD_BACK}");
        });
    }

    /// How many runs started by the time the loop took up all hook news, which reaches it before
    /// the firing of a hook armed after that news goes out.
    async fn started_after_hook_news(
        session: &AutomatedSession,
        handle: &InteractiveHandle,
    ) -> usize {
        let hooks = handle.hooks.current().expect(NO_HOOKS);
        hooks.request(session.arming(WATCHER)).await.unwrap();
        let fired = firing(&handle.event_rx, WATCHER, FiringStatus::Completed);
        within(HELD_BACK, fired).await;
        started_at_rest(handle).await
    }

    /// The turn rate holds the second message until the clock moves on, so all news of it reaches
    /// a loop that was past the space as the hold began. A budget holds the space, since a paused
    /// one would not let hooks run.
    #[test]
    fn a_hook_prompt_held_after_its_pick_runs_after_the_raise() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let state = session.state_dir.clone();
            let session = AutomatedSession::serving(session);
            session.script(WATCHER, &[ARMED_TRIGGER], &[], LOG_BODY);
            for messenger in [COURIER, GREETER] {
                session.script(
                    messenger,
                    &[ARMED_TRIGGER],
                    &[ARM_AT_SPAWN],
                    &message_body(),
                );
            }
            let one_turn = HooksConfig {
                turns_per_hour: 1,
                ..HooksConfig::default()
            };
            let handle = session.spawn(one_turn).await;
            let sent = firing(&handle.hook_events, GREETER, FiringStatus::Completed);
            within(HELD_BACK, sent).await;
            within(HELD_BACK, wait_for_turn(&handle.event_rx)).await;
            let first = started_after_hook_news(&session, &handle).await;
            Hold::SpentBudget.begin(&state, space);
            session.clock.advance(TURN_WINDOW);
            let early = started_after_hook_news(&session, &handle).await;
            Hold::SpentBudget.end(&state, space);
            let run = within(HELD_BACK, handle.run_rx.recv_async()).await.unwrap();
            within(HELD_BACK, wait_for_turn(&handle.event_rx)).await;
            eof(handle).await;

            assert_eq!([first, early], [1, 0], "{HELD_BACK}");
            assert_eq!(run.hook_events.len(), 1, "{HELD_BACK}");
        });
    }

    #[test]
    fn a_pause_cancels_the_shells_of_an_idle_session() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            let shell = background_shell(tasks).await;
            pause(&session.state_dir, space, true);
            within(PAUSED_SHELL, tasks.notified()).await;
            let state = tasks.resident_status(&shell).unwrap().state;
            let early = started_at_rest(&handle).await;
            pause(&session.state_dir, space, false);
            let reported = wait_for_task_injection(&handle.event_rx);
            let (_, origin) = within(PAUSED_SHELL, reported).await;
            within(PAUSED_SHELL, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(state, CANCELLED_STATE, "{PAUSED_SHELL}");
            assert_eq!(early, 0, "{HELD_BACK}");
            assert_eq!(origin.task_id, shell, "{PAUSED_SHELL}");
        });
    }

    /// The session claims an item as its poll does. It works in General, which the hub of the
    /// group knows too.
    #[cfg(unix)]
    #[test]
    fn a_held_session_gives_its_group_work_back() {
        const GIVEN_BACK: &str = "a held session leaves the work of its group to other members";
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = TestSession {
                space: Some(GENERAL),
                ..group_member(&source, false)
            };
            pause(&session.state_dir, GENERAL, true);
            let handle = session.spawn().await;
            source.publish().await;
            let peer = handle.peer().current().expect(GIVEN_BACK);
            let offered = peer.acquire_work().await.unwrap();
            within(GIVEN_BACK, async {
                while peer.has_pending() {
                    loop_rested(&handle).await;
                }
            })
            .await;
            let early = started_at_rest(&handle).await;
            let taken = source.member().acquire_work().await.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(early, 0, "{HELD_BACK}");
            assert!(offered && taken, "{GIVEN_BACK}: {offered}, {taken}");
        });
    }

    /// The hub of the group knows General too.
    #[cfg(unix)]
    #[test]
    fn a_held_session_tells_its_peers_its_new_mode() {
        const MODE_UNTOLD: &str = "the peers of a held session must hear of a changed mode";
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = TestSession {
                space: Some(GENERAL),
                ..group_member(&source, false)
            };
            pause(&session.state_dir, GENERAL, true);
            let handle = session.spawn().await;
            let peer = handle.peer().current().expect(MODE_UNTOLD);
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            handle
                .select_mode(StoredMode::Plan, plan.plan_target(), ModeModel::Kept, None)
                .await
                .unwrap();
            within(MODE_UNTOLD, told(&peer, |peer| peer.mode == plan)).await;
            shutdown_interactive(handle).await;
        });
    }

    const REFUSAL_REASON: &str = "This request was declined because it could enable cyber harm.";
    const HELD_TURN: &str =
        "a turn a limit stopped goes on by itself once, as soon as the limit lets it";

    const DROPPED_TURN: &str =
        "a turn a person stopped or took back never goes on, not after a reopening either";

    const OFFER_KEPT: &str = "a stop leaves what `ask` offers to continue";

    const SPACE_PAUSED: &str = "The space \"Release\" is paused";

    const SPACE_SPENT: &str = "The space \"Release\" has spent its budget of";

    const FAILED_MARKER: &str = "[Run failed: ";

    const RESUMED_SUMMARY: &str = "main turn";

    /// Costs money, unlike [`FREE_SPEC`].
    const PRICED_SPEC: &str = "openai/gpt-5.6-sol";

    const FREE_SPEC: &str = "ollama/llama3";

    /// Which of the runs started so far nobody prompted.
    fn automatic_runs(handle: &InteractiveHandle) -> Vec<bool> {
        handle.run_rx.try_iter().map(|run| run.automatic).collect()
    }

    fn stored_open_run(session: &TestSession) -> Option<StoredOpenRun> {
        StoredSession::load(session_id(), &session.state_dir)
            .unwrap()
            .meta
            .open_run
    }

    /// How often the last request says each of `texts`.
    fn last_mentions<const TEXTS: usize>(
        session: &TestSession,
        texts: [&str; TEXTS],
    ) -> [usize; TEXTS] {
        let requests = session.provider.requests.lock().unwrap();
        let last = requests.last().unwrap();
        texts.map(|text| mentions(last, text))
    }

    /// What the work under way failed with. The loop can rest before the error is passed on.
    async fn errors_at_rest(handle: &InteractiveHandle) -> Vec<String> {
        let first = within(HELD_TURN, async {
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                if let AgentEvent::Error { message } = envelope.event {
                    break message;
                }
            }
        })
        .await;
        within(HELD_TURN, loop_rested(handle)).await;
        iter::once(first).chain(errors(handle)).collect()
    }

    /// Prompts a session whose space is held, and answers what its run failed with.
    async fn refused(handle: &InteractiveHandle, text: &str) -> Vec<String> {
        handle.queue.prompt(prompt(text)).unwrap();
        errors_at_rest(handle).await
    }

    /// Waits for the run that takes up the turn `PROMPT` started, which ended with `notices`,
    /// and checks that it is the only one and reads why the turn stopped.
    async fn goes_on_once(session: &TestSession, handle: InteractiveHandle, notices: &[String]) {
        within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
        within(HELD_TURN, loop_rested(&handle)).await;
        let runs = automatic_runs(&handle);
        shutdown_interactive(handle).await;

        assert!(
            matches!(notices, [notice] if is_held_notice(notice)),
            "{HELD_TURN}: {notices:?}"
        );
        assert_eq!(runs, [false, true], "{HELD_TURN}");
        assert_eq!(
            last_mentions(session, [PROMPT, NUDGE_OPEN, FAILED_MARKER]),
            [1, 1, 0],
            "{HELD_TURN}"
        );
        assert_eq!(stored_open_run(session), None, "{HELD_TURN}");
    }

    #[test]
    fn a_cut_turn_goes_on_after_the_resume() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let _unanswered = hold_requests(&session);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let requested = session.started.recv_async();
            within(HELD_TURN, requested).await.unwrap();
            pause(&session.state_dir, space, true);
            let notices = errors_at_rest(&handle).await;
            *session.provider.responses.lock().unwrap() = None;
            pause(&session.state_dir, space, false);
            goes_on_once(&session, handle, &notices).await;
        });
    }

    #[test]
    fn a_refused_turn_goes_on_after_a_raise() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            Hold::SpentBudget.begin(&session.state_dir, space);
            let handle = session.spawn_session(true).await;
            let notices = refused(&handle, PROMPT).await;
            Hold::SpentBudget.end(&session.state_dir, space);
            goes_on_once(&session, handle, &notices).await;
        });
    }

    /// A turn that failed stops the session's work, which starts none until a person's prompt.
    #[test]
    fn a_resumed_turn_can_start_tasks() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            crate::tools::native::register(&session.registry).unwrap();
            let answers = hold_requests(&session);
            let call = task_call(FIRST_CALL, TASK_PROMPTS[0]);
            answers.send(calling(vec![call])).unwrap();
            answers.send(text_answer()).unwrap();
            route(&session, TASK_PROMPTS[0], vec![text_answer()]);
            Hold::SpentBudget.begin(&session.state_dir, space);
            let handle = session.spawn_session(true).await;
            refused(&handle, PROMPT).await;
            Hold::SpentBudget.end(&session.state_dir, space);
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let asked = session.provider.user_prompts();
            assert!(
                asked.iter().any(|asked| asked == TASK_PROMPTS[0]),
                "{HELD_TURN}: {asked:?}"
            );
        });
    }

    /// The pause cuts off a turn beside the task, whose end leaves the wakes of the session on.
    #[test]
    fn a_task_that_a_pause_ended_reports_after_the_resume() {
        const REQUESTS: usize = 4;
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            crate::tools::native::register(&session.registry).unwrap();
            let answers = hold_requests(&session);
            let (_unanswered, task_answers) = flume::unbounded();
            session
                .provider
                .routes
                .lock()
                .unwrap()
                .push((TASK_PROMPTS[0].to_owned(), task_answers));
            let task = serde_json::json!({
                "description": TASK_DESCRIPTION,
                "prompt": TASK_PROMPTS[0],
                "background": true,
            });
            let call = ContentBlock::tool_use(FIRST_CALL, TASK_TOOL_NAME, task);
            answers.send(calling(vec![call])).unwrap();
            answers.send(text_answer()).unwrap();
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            for _ in 0..REQUESTS {
                let requested = session.started.recv_async();
                within(HELD_TURN, requested).await.unwrap();
            }
            pause(&session.state_dir, space, true);
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            within(HELD_TURN, tasks.notified()).await;
            errors_at_rest(&handle).await;
            *session.provider.responses.lock().unwrap() = None;
            pause(&session.state_dir, space, false);
            let reported = wait_for_task_injection(&handle.event_rx);
            let (report, _) = within(HELD_TURN, reported).await;
            shutdown_interactive(handle).await;

            assert!(report.contains(SPACE_PAUSED), "{report}");
        });
    }

    /// The main chat is told that the task goes on, so it waits for the report.
    #[test]
    fn a_task_reopened_in_a_paused_space_reports_after_the_resume() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                seed_store: Some(cut_off_task),
                ..TestSession::new(false)
            });
            pause(&session.state_dir, space, true);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            within(HELD_TURN, tasks.notified()).await;
            let early = started_at_rest(&handle).await;
            pause(&session.state_dir, space, false);
            let reported = wait_for_task_injection(&handle.event_rx);
            let (report, origin) = within(HELD_TURN, reported).await;
            shutdown_interactive(handle).await;

            assert_eq!(early, 0, "{HELD_BACK}");
            assert_eq!(origin.task_id, CUT_OFF_TASK, "{HELD_TURN}");
            assert!(report.contains(SPACE_PAUSED), "{report}");
        });
    }

    #[test]
    fn a_cut_off_task_stays_down_in_a_space_that_blocks_tasks_by_now() {
        const TASK_BLOCKED: &str = "The space \"Release\" blocks the tool task";
        const BLOCKED_RESTART: &str =
            "a task its space blocks by now stays down, and the main chat reads why";
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                seed_store: Some(cut_off_task),
                ..TestSession::new(false)
            });
            let limits = serde_json::json!({"tools": {"except": [TASK_TOOL_NAME]}});
            limit(&session.state_dir, space, limits);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.clone().expect(NO_RUNTIME);
            let reported = wait_for_task_injection(&handle.event_rx);
            let (report, origin) = within(BLOCKED_RESTART, reported).await;
            let restarts = tasks.restarts_seen();
            shutdown_interactive(handle).await;

            let refusals: Vec<_> = restarts
                .iter()
                .map(|seen| seen.refusal.as_deref())
                .collect();
            assert_eq!(refusals, [Some(TASK_BLOCKED)], "{BLOCKED_RESTART}");
            assert_eq!(origin.task_id, CUT_OFF_TASK, "{BLOCKED_RESTART}");
            assert!(report.contains(TASK_BLOCKED), "{BLOCKED_RESTART}: {report}");
        });
    }

    /// The turn goes on while the shell runs, which a budget leaves alone.
    #[test]
    fn a_spent_budget_leaves_background_shells_running() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.clone().expect(NO_RUNTIME);
            let shell = background_shell(&tasks).await;
            Hold::SpentBudget.begin(&session.state_dir, space);
            refused(&handle, PROMPT).await;
            Hold::SpentBudget.end(&session.state_dir, space);
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            let running = tasks.running_shells();
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, true], "{HELD_TURN}");
            assert!(
                matches!(running.as_slice(), [(task, _)] if *task == shell),
                "{HELD_TURN}: {running:?}"
            );
        });
    }

    fn refused_answer() -> StreamResponse {
        StreamResponse {
            stop_reason: Some(StopReason::Refusal),
            refusal: Some(REFUSAL_REASON.into()),
            ..StreamResponse::default()
        }
    }

    #[test]
    fn a_refused_turn_leaves_background_shells_running() {
        const REFUSED_TURN: &str = "a refused turn ends alone";
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.clone().expect(NO_RUNTIME);
            let shell = background_shell(&tasks).await;
            responses.send(refused_answer()).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let ended = within(REFUSED_TURN, run_ended(&handle.event_rx)).await;
            within(REFUSED_TURN, loop_rested(&handle)).await;
            let running = tasks.running_shells();
            shutdown_interactive(handle).await;

            assert_eq!(ended, DoneReason::Refusal);
            assert!(
                matches!(running.as_slice(), [(task, _)] if *task == shell),
                "{REFUSED_TURN}: {running:?}"
            );
        });
    }

    #[test]
    fn a_second_prompt_leaves_the_reminder_to_the_resumed_run() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            pause(&session.state_dir, space, true);
            let handle = session.spawn_session(true).await;
            for text in [PROMPT, SECOND_PROMPT] {
                refused(&handle, text).await;
            }
            pause(&session.state_dir, space, false);
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false, true], "{HELD_TURN}");
            assert_eq!(
                last_mentions(&session, [PROMPT, SECOND_PROMPT, NUDGE_OPEN]),
                [1, 1, 1],
                "{HELD_TURN}"
            );
        });
    }

    /// A tab lets each turn of its session go, and finds the queue paused after a run that
    /// failed.
    #[test_case(false; "in_a_session_on_its_own")]
    #[test_case(true; "in_a_tab")]
    fn queued_prompts_are_answered_by_one_run(gated: bool) {
        const PROMPTS: [&str; 3] = [PROMPT, SECOND_PROMPT, THIRD_PROMPT];
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let _unanswered = hold_requests(&session);
            let handle = session.spawn_session(true).await;
            let controller = gated.then(ControllerId::generate);
            let let_next_turn_go = || {
                if let Some(controller) = controller {
                    handle.queue.allow_next_turn(controller, true);
                }
            };
            let_next_turn_go();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let requested = session.started.recv_async();
            within(HELD_TURN, requested).await.unwrap();
            for text in &PROMPTS[1..] {
                handle.queue.prompt(prompt(text)).unwrap();
            }
            pause(&session.state_dir, space, true);
            let mut notices = Vec::new();
            while notices.len() < PROMPTS.len() {
                notices.extend(errors_at_rest(&handle).await);
                let_next_turn_go();
            }
            *session.provider.responses.lock().unwrap() = None;
            pause(&session.state_dir, space, false);
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            within(HELD_TURN, loop_rested(&handle)).await;
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert!(
                notices.iter().all(|notice| is_held_notice(notice)),
                "{notices:?}"
            );
            assert_eq!(runs, [false, false, false, true], "{HELD_TURN}");
            assert_eq!(last_mentions(&session, PROMPTS), [1, 1, 1], "{HELD_TURN}");
        });
    }

    /// What a person does to a session that holds a turn.
    #[derive(Clone, Copy)]
    enum Intervenes {
        Stops,
        StopsThroughTheSdk,
        StopsTheNextPrompt,
        Rewinds,
    }

    impl Intervenes {
        async fn act(self, handle: &InteractiveHandle) {
            match self {
                Self::Stops => handle.stop_work().unwrap(),
                Self::StopsThroughTheSdk => handle.interrupt().await.unwrap(),
                Self::StopsTheNextPrompt => {
                    let next = CancelTarget::Run(handle.cancels.min_run_id());
                    let stopped = handle.cancels.cancel(next);
                    assert!(
                        matches!(stopped, CancelOutcome::Cancelled { .. }),
                        "{stopped:?}"
                    );
                    handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
                }
                Self::Rewinds => {
                    handle.rewind(None).await.unwrap();
                }
            }
        }
    }

    #[test_case(Intervenes::Stops, false; "stopped")]
    #[test_case(Intervenes::Stops, true; "stopped_after_a_reopening")]
    #[test_case(Intervenes::StopsThroughTheSdk, false; "stopped_through_the_sdk")]
    #[test_case(Intervenes::StopsTheNextPrompt, false; "stopped_at_the_next_prompt")]
    #[test_case(Intervenes::Rewinds, false; "rewound")]
    #[test_case(Intervenes::Rewinds, true; "rewound_after_a_reopening")]
    fn a_stop_or_a_rewind_drops_a_held_turn(person: Intervenes, reopened: bool) {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                resume_stored: true,
                ..TestSession::new(false)
            });
            pause(&session.state_dir, space, true);
            let mut handle = session.spawn_session(true).await;
            refused(&handle, PROMPT).await;
            if reopened {
                shutdown_interactive(handle).await;
                handle = session.spawn_session(true).await;
            }
            within(DROPPED_TURN, person.act(&handle)).await;
            within(DROPPED_TURN, loop_rested(&handle)).await;
            errors(&handle);
            let stored = stored_open_run(&session);
            pause(&session.state_dir, space, false);
            handle.queue.prompt(prompt(THIRD_PROMPT)).unwrap();
            within(DROPPED_TURN, wait_for_turn(&handle.event_rx)).await;
            within(DROPPED_TURN, loop_rested(&handle)).await;
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(stored, None, "{DROPPED_TURN}");
            assert!(!runs.contains(&true), "{DROPPED_TURN}: {runs:?}");
            assert_eq!(last_mentions(&session, [NUDGE_OPEN]), [0], "{DROPPED_TURN}");
        });
    }

    #[test]
    fn a_stop_leaves_what_ask_offers_to_continue() {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                resume_interrupted: ResumeInterrupted::Ask,
                ..TestSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(true).await;
            handle.stop_work().unwrap();
            within(OFFER_KEPT, loop_rested(&handle)).await;
            let stored = stored_open_run(&session);
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(OFFER_KEPT, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(stored.is_some(), "{OFFER_KEPT}");
            assert_eq!(last_mentions(&session, [NUDGE_OPEN]), [1], "{OFFER_KEPT}");
        });
    }

    #[test]
    fn a_closed_session_goes_on_when_opened_again() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                resume_stored: true,
                ..TestSession::new(false)
            });
            pause(&session.state_dir, space, true);
            let handle = session.spawn_session(true).await;
            refused(&handle, PROMPT).await;
            shutdown_interactive(handle).await;
            pause(&session.state_dir, space, false);
            let handle = session.spawn_session(true).await;
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            within(HELD_TURN, loop_rested(&handle)).await;
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true], "{HELD_TURN}");
            assert_eq!(
                last_mentions(&session, [PROMPT, NUDGE_OPEN, FAILED_MARKER]),
                [1, 1, 0],
                "{HELD_TURN}"
            );
            assert_eq!(stored_open_run(&session), None, "{HELD_TURN}");
        });
    }

    /// The prompt after the reopening is refused too, and leaves the reminder of the reopening
    /// to the run that goes on.
    #[test]
    fn a_session_reopened_while_held_goes_on_after_the_resume() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                resume_stored: true,
                ..TestSession::new(false)
            });
            pause(&session.state_dir, space, true);
            let handle = session.spawn_session(true).await;
            refused(&handle, PROMPT).await;
            shutdown_interactive(handle).await;
            let handle = session.spawn_session(true).await;
            let early = started_at_rest(&handle).await;
            refused(&handle, SECOND_PROMPT).await;
            pause(&session.state_dir, space, false);
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(early, 0, "{HELD_BACK}");
            assert_eq!(runs, [false, true], "{HELD_TURN}");
            let reopened = nudge(StopCause::Shutdown, true, &[], Some(RESUMED_SUMMARY)).unwrap();
            assert_eq!(
                last_mentions(&session, [PROMPT, SECOND_PROMPT, NUDGE_OPEN, &reopened]),
                [1, 1, 1, 1],
                "{HELD_TURN}"
            );
        });
    }

    #[test_case(ResumeInterrupted::Ask; "ask")]
    #[test_case(ResumeInterrupted::Off; "off")]
    fn without_auto_a_refused_turn_only_ends(resume_interrupted: ResumeInterrupted) {
        const ONLY_ENDS: &str = "without `auto` a turn a limit stopped ends like a failed one";
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                resume_interrupted,
                ..TestSession::new(false)
            });
            pause(&session.state_dir, space, true);
            let handle = session.spawn_session(true).await;
            let errors = refused(&handle, PROMPT).await;
            let owed = handle.restored.resume_owed();
            shutdown_interactive(handle).await;

            assert_eq!(errors, [SPACE_PAUSED], "{ONLY_ENDS}");
            assert!(!owed, "{ONLY_ENDS}");
            assert_eq!(stored_open_run(&session), None, "{ONLY_ENDS}");
        });
    }

    /// The model that compacts a conversation can be out of budget while the one that answers
    /// is not.
    #[test]
    fn a_budget_another_model_spent_holds_no_turn() {
        const NOT_HELD: &str = "a turn whose own model still runs ends like a failed one";
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                model: Model::from_spec(FREE_SPEC).unwrap(),
                ..TestSession::new(false)
            });
            spend_dollars(&session.state_dir, space);
            let context = SpaceContext::enter(&session.state_dir, None, space).unwrap();
            let other = Model::from_spec(PRICED_SPEC).unwrap();
            let spent = held_back(&context, &other).unwrap();
            let refusal = spent.to_string();
            session.provider.errors.lock().unwrap().push(spent.into());
            let handle = session.spawn_session(true).await;
            let ended = refused(&handle, PROMPT).await;
            let owed = handle.restored.resume_owed();
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(ended, [refusal], "{NOT_HELD}");
            assert_eq!(runs, [false], "{NOT_HELD}");
            assert!(!owed, "{NOT_HELD}");
        });
    }

    fn slot_on(session: &TestSession, spec: &str) -> Arc<ModelSlot> {
        Arc::new(ModelSlot {
            model: Model::from_spec(spec).unwrap(),
            provider: Arc::clone(&session.provider) as Arc<dyn Provider>,
            home: None,
        })
    }

    /// The person picks a model the budget lets run and prompts again.
    #[test_case(false; "in_a_session_on_its_own")]
    #[test_case(true; "in_a_tab")]
    fn a_prompt_on_a_model_that_runs_takes_up_the_held_turn(in_a_tab: bool) {
        smol::block_on(async {
            let free = Model::from_spec(FREE_SPEC).unwrap();
            let (mut session, space) = in_a_space(TestSession {
                model: free.clone(),
                ..TestSession::new(false)
            });
            if in_a_tab {
                (session, _) = slotted(session);
            }
            spend_dollars(&session.state_dir, space);
            let handle = session.spawn_session(true).await;
            let shares = handle.shares();
            for slot in [&shares.model_slot, &shares.effective_model_slot] {
                slot.store(slot_on(&session, PRICED_SPEC));
            }
            let notices = refused(&handle, PROMPT).await;
            if in_a_tab {
                shares.model_slot.store(slot_on(&session, FREE_SPEC));
            } else {
                handle.set_model(free).await.unwrap();
            }
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(HELD_TURN, wait_for_turn(&handle.event_rx)).await;
            within(HELD_TURN, loop_rested(&handle)).await;
            let runs = automatic_runs(&handle);
            shutdown_interactive(handle).await;

            assert!(
                matches!(notices.as_slice(), [notice] if is_held_notice(notice)),
                "{HELD_TURN}: {notices:?}"
            );
            assert_eq!(runs, [false, false], "{HELD_TURN}");
            assert_eq!(
                last_mentions(&session, [PROMPT, SECOND_PROMPT, NUDGE_OPEN]),
                [1, 1, 1],
                "{HELD_TURN}"
            );
        });
    }

    #[test]
    fn a_session_whose_first_turn_was_held_gets_its_title() {
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession {
                titles: true,
                ..TestSession::new(false)
            });
            pause(&session.state_dir, space, true);
            let handle = session.spawn_session(true).await;
            refused(&handle, PROMPT).await;
            pause(&session.state_dir, space, false);
            let titled = titled(&handle).await;
            within(SESSION_NEVER_STOPPED, shutdown_interactive(handle)).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.title, titled);
        });
    }

    /// A tab finds the queue of its session paused after a run that failed.
    #[test]
    fn a_compaction_a_budget_refused_leaves_the_queue_and_the_work_alone() {
        const LEFT_ALONE: &str = "a limit that passes ends the compaction and nothing beside it";
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let handle = session.spawn_session(true).await;
            let controller = ControllerId::generate();
            handle.queue.allow_next_turn(controller, true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(LEFT_ALONE, wait_for_turn(&handle.event_rx)).await;
            within(LEFT_ALONE, loop_rested(&handle)).await;
            let tasks = handle.background.clone().expect(NO_RUNTIME);
            let shell = background_shell(&tasks).await;
            Hold::SpentBudget.begin(&session.state_dir, space);
            handle.queue.allow_next_turn(controller, true);
            handle.queue.compact(None, None).unwrap();
            let ended = errors_at_rest(&handle).await;
            let running = tasks.running_shells();
            let paused = handle.queue.sender().controller_paused();
            shutdown_interactive(handle).await;

            assert!(
                matches!(ended.as_slice(), [error] if error.starts_with(SPACE_SPENT)),
                "{LEFT_ALONE}: {ended:?}"
            );
            assert!(
                matches!(running.as_slice(), [(task, _)] if *task == shell),
                "{LEFT_ALONE}: {running:?}"
            );
            assert!(!paused, "{LEFT_ALONE}");
        });
    }

    #[test]
    fn a_pause_cuts_off_a_compaction() {
        const CUT_OFF: &str = "a pause ends a compaction whose summary is still being written";
        smol::block_on(async {
            let (session, space) = in_a_space(TestSession::new(false));
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(CUT_OFF, wait_for_turn(&handle.event_rx)).await;
            let _unanswered = hold_requests(&session);
            handle.queue.compact(None, None).unwrap();
            let requested = session.started.recv_async();
            within(CUT_OFF, requested).await.unwrap();
            pause(&session.state_dir, space, true);
            let ended = errors_at_rest(&handle).await;
            shutdown_interactive(handle).await;

            assert_eq!(ended, [SPACE_PAUSED], "{CUT_OFF}");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_held_turn_leaves_the_messages_of_peers_on() {
        const PEERS_STILL_WAKE: &str =
            "a message of a peer still wakes a session that holds a turn";
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = TestSession {
                space: Some(GENERAL),
                ..group_member(&source, false)
            };
            pause(&session.state_dir, GENERAL, true);
            let handle = session.spawn().await;
            refused(&handle, PROMPT).await;
            let peer = handle.peer().current().expect(PEERS_STILL_WAKE);
            let suppressed = peer.wakes_suppressed();
            shutdown_interactive(handle).await;

            assert!(!suppressed, "{PEERS_STILL_WAKE}");
        });
    }

    /// A session reopened on a turn a stop cut off, as the store keeps it.
    fn store_interrupted(session: &TestSession) {
        let mut stored = SessionStore::open_in(
            session.state_dir.clone(),
            session_id(),
            &session.project.to_string_lossy(),
            MODEL_SPEC,
        )
        .unwrap();
        stored.session.meta.open_run = Some(StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: Some(0),
        });
        stored.save().unwrap();
    }

    #[test]
    fn an_interrupted_turn_resumes_on_load_once() {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                ..TestSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(true).await;
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let (open, _) = handle.interrupted.read(false);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true, false], "{RESUMED_ONCE}");
            assert!(!open, "{RESUMED_ONCE}");
            assert_eq!(
                session.provider.requests.lock().unwrap().len(),
                2,
                "{RESUMED_ONCE}"
            );
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(meta.open_run, None, "{RESUMED_ONCE}");
        });
    }

    /// Under `ask` a tab that resumes nothing itself has the session resume the cut-off turn:
    /// one run, which a second ask, from another tab, does not repeat.
    #[test]
    fn an_interrupted_turn_a_tab_asks_the_session_to_resume_runs_once() {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                resume_interrupted: ResumeInterrupted::Ask,
                ..TestSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(true).await;
            handle.restored.resume().unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.restored.resume().unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let (open, _) = handle.interrupted.read(false);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true, false], "{RESUMED_ONCE}");
            assert!(!open, "{RESUMED_ONCE}");
            assert_eq!(
                session.provider.requests.lock().unwrap().len(),
                2,
                "{RESUMED_ONCE}"
            );
        });
    }

    /// With no person to ask, `ask` and `off` leave what was cut off open
    /// until a client's prompt starts a run.
    #[test_case(ResumeInterrupted::Ask ; "ask")]
    #[test_case(ResumeInterrupted::Off ; "off")]
    fn an_interrupted_turn_waits_for_a_prompt_unless_resuming_is_automatic(
        resume_interrupted: ResumeInterrupted,
    ) {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                resume_interrupted,
                ..TestSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(true).await;
            let (open_before, _) = handle.interrupted.read(false);
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let (open_after, _) = handle.interrupted.read(false);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false], "{LEFT_FOR_A_PROMPT}");
            assert_eq!(
                session.provider.user_prompts(),
                [SECOND_PROMPT],
                "{LEFT_FOR_A_PROMPT}"
            );
            assert!(open_before && !open_after, "{LEFT_FOR_A_PROMPT}");
        });
    }

    #[test]
    fn a_prompt_before_any_resume_ends_the_resume_tabs_offer() {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                resume_interrupted: ResumeInterrupted::Ask,
                ..TestSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let offer = handle.restored.resume_offer();
            let asked = handle.restored.resume();
            shutdown_interactive(handle).await;

            assert_eq!(offer, ResumeOffer::Superseded, "{PROMPT_ENDS_OFFER}");
            assert_eq!(
                asked,
                Err(NOTHING_AWAITS_RESUME.to_owned()),
                "{PROMPT_ENDS_OFFER}"
            );
            assert_eq!(
                session.provider.user_prompts(),
                [SECOND_PROMPT],
                "{PROMPT_ENDS_OFFER}"
            );
        });
    }

    const CUT_OFF_TASK: &str = "cut-off-task";

    const PLAN_FILE: &str = "plan.md";

    const FALLBACK_REFUSED: &str = "a session no tab built a task host for must restart a resumed task in its own mode and plan, refused in plan mode as a tab's task host refuses it";

    /// A build task of the main chat a shutdown cut off while it ran, just now.
    fn cut_off_task(store: &mut SessionStore) {
        cut_off_task_in(store, StoredMode::Build);
    }

    /// A task of the main chat in `mode` a shutdown cut off while it ran, just now.
    fn cut_off_task_in(store: &mut SessionStore, mode: StoredMode) {
        cut_off_task_holding(store, mode, &[Message::user(PROMPT.into())]);
    }

    /// A task of the main chat in `mode` a shutdown cut off while it ran, just now, with
    /// `messages` saved.
    fn cut_off_task_holding(store: &mut SessionStore, mode: StoredMode, messages: &[Message]) {
        let mode = serde_json::to_value(mode).unwrap();
        store.save().unwrap();
        let transcript = serde_json::json!(messages).to_string();
        SessionDatabase::open(&store.dir)
            .unwrap()
            .save_background_task_runtime(
                session_id(),
                &TaskRecord {
                    payload: Default::default(),
                    owner: Default::default(),
                    created_at: 1,
                    updated_at: now_epoch(),
                    sequence: 1,
                    task_id: CUT_OFF_TASK.into(),
                    invocation_id: CUT_OFF_TASK.into(),
                    root_call_id: CUT_OFF_TASK.into(),
                    generation: 1,
                    state: "running".into(),
                    background: true,
                    receipt_accepted: true,
                    mode: mode.as_str().unwrap().into(),
                    request: serde_json::json!({"call_id": CUT_OFF_TASK, "label": CUT_OFF_TASK, "prompt": PROMPT}),
                    outcome: None,
                    output_ref: None,
                    spec: serde_json::json!({ "mode": mode }),
                    events: Vec::new(),
                },
                &TranscriptWrite::Save(StoredTranscript::new(&transcript).unwrap()),
                &RuntimeRetry::new(None, &|| false),
            )
            .unwrap();
    }

    #[test]
    fn a_resume_without_a_tab_task_host_restarts_in_the_sessions_mode_and_plan() {
        smol::block_on(async {
            let session = TestSession {
                resume_interrupted: ResumeInterrupted::Ask,
                seed_store: Some(cut_off_task),
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let planning = AgentMode::Plan(session.project.join(PLAN_FILE));
            handle
                .shares()
                .execution_mode
                .store(Arc::new(planning.clone()));
            let background = handle.background.clone().expect(FALLBACK_REFUSED);
            handle.restored.resume().unwrap();
            let restarts = within(FALLBACK_REFUSED, async {
                loop {
                    let restarts = background.restarts_seen();
                    if !restarts.is_empty() {
                        return restarts;
                    }
                    smol::future::yield_now().await;
                }
            })
            .await;
            let built_host = handle.task_host().is_some();
            shutdown_interactive(handle).await;

            assert!(!built_host, "{FALLBACK_REFUSED}");
            let [restart] = restarts.as_slice() else {
                panic!("{FALLBACK_REFUSED}: {restarts:?}");
            };
            assert_eq!(
                (
                    &restart.task_id,
                    &restart.mode,
                    &restart.plan,
                    &restart.refusal
                ),
                (
                    &CUT_OFF_TASK.to_owned(),
                    &planning,
                    &planning.plan_target(),
                    &Some(BUILD_FROM_READ_ONLY.to_owned()),
                ),
                "{FALLBACK_REFUSED}"
            );
        });
    }

    const RESTART_REASONING_LOST: &str = "a restarted task must run at the session's reasoning, whether the session restarts it as it opens or a tab resumes it";

    #[test_case(ResumeInterrupted::Auto; "as_the_session_opens")]
    #[test_case(ResumeInterrupted::Ask; "as_a_tab_resumes_it")]
    fn an_interrupted_task_restarts_at_the_sessions_reasoning(resume: ResumeInterrupted) {
        smol::block_on(async {
            let mut session = TestSession {
                resume_interrupted: resume,
                seed_store: Some(cut_off_task),
                thinking: ThinkingConfig::Adaptive,
                ..TestSession::new(false)
            };
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn_session(true).await;
            let background = handle.background.clone().expect(RESTART_REASONING_LOST);
            if resume == ResumeInterrupted::Ask {
                handle.restored.resume().unwrap();
            }
            let restarts = within(RESTART_REASONING_LOST, restarted(&background)).await;
            shutdown_interactive(handle).await;

            let thinking: Vec<_> = restarts.iter().map(|restart| &restart.thinking).collect();
            assert_eq!(
                thinking,
                [&ThinkingConfig::Adaptive],
                "{RESTART_REASONING_LOST}"
            );
        });
    }

    const PENDING_PLAN_LOST: &str = "a session reopened before its move into plan took effect must keep it pending, restart its recovered tasks in build, and adopt plan once they finish";

    const NOTHING_TO_RESTORE: &str = "a reopen must restore the modes its record keeps with nothing left to adopt, and select nothing for a front end that selects its own mode";

    const CHECKIN_CALLED_OFF: &str = "a front end selecting the mode in force or the record's pending plan as it starts must not call off the check-in a resumed engagement owes";

    const SELECTION_SAVED: &str = "selecting the mode in force changes nothing a save keeps, so it must neither save nor call off runs";

    const RESTART_UNHELD: &str = "a move into plan must wait for a restart that waits for its admission, and be adopted once the restarted task finishes";

    const SEED_NOT_OVERRIDDEN: &str = "a front end selecting build as it starts must leave build in force over a pending plan, call off the runs owed, and stop nothing";

    const MOVE_OUT_OF_PLAN: &str = "a session reopened while a move out of plan waited must restart its tasks in plan, the mode in force";

    const HELD_SELECTION_UNSAVED: &str = "a selection that a current run or the work a move into plan waits for holds must be saved before it answers";

    const UNSELECTED_RUN: &str = "a session whose front end selects its own mode must hold every run nobody prompted until that front end's first selection lands or fails";

    #[cfg(unix)]
    const SHARED_DIRECTORY_MODE: u32 = 0o775;

    const MAILED_REPORT_UNHELD: &str = "a move into plan must wait for a mailed report while wakes deliver, until the wake run takes it in build, and not while wakes are held";

    const CODE_RUN_UNENDED: &str = "an interrupt must cancel a resumed code run that holds a move into plan, which is then adopted";

    const STOP_UNDRAINED: &str = "a stop while a restart waits for its admission must refuse the restart and stop counting it as work";

    /// A record saved while a move into plan waited: plan selected, build in force.
    fn plan_pending(store: &mut SessionStore) {
        let plan = Path::new(&store.session.cwd).join(PLAN_FILE);
        let meta = &mut store.session.meta;
        meta.mode = Some(StoredMode::Plan);
        meta.execution_mode = Some(StoredMode::Build);
        meta.plan_path = Some(plan.to_string_lossy().into_owned());
    }

    fn errors(handle: &InteractiveHandle) -> Vec<String> {
        iter::from_fn(|| handle.event_rx.try_recv().ok())
            .filter_map(|envelope| match envelope.event {
                AgentEvent::Error { message } => Some(message),
                _ => None,
            })
            .collect()
    }

    fn plan_pending_with_a_cut_off_task(store: &mut SessionStore) {
        plan_pending(store);
        cut_off_task(store);
    }

    fn legacy_plan(store: &mut SessionStore) {
        plan_pending(store);
        store.session.meta.execution_mode = None;
    }

    fn plan_in_force(store: &mut SessionStore) {
        plan_pending(store);
        store.session.meta.execution_mode = Some(StoredMode::Plan);
    }

    /// A record saved while a move out of plan waited, with a task in `mode` a shutdown cut off.
    fn build_pending_with_a_cut_off_task_in(store: &mut SessionStore, mode: StoredMode) {
        plan_in_force(store);
        store.session.meta.mode = Some(StoredMode::Build);
        cut_off_task_in(store, mode);
    }

    fn build_pending_with_a_cut_off_build_task(store: &mut SessionStore) {
        build_pending_with_a_cut_off_task_in(store, StoredMode::Build);
    }

    fn build_pending_with_a_cut_off_plan_task(store: &mut SessionStore) {
        build_pending_with_a_cut_off_task_in(store, StoredMode::Plan);
    }

    /// A record left in build with autopilot engaged on an active goal.
    fn engaged(store: &mut SessionStore) {
        store.goal.set(GOAL).unwrap();
        let meta = &mut store.session.meta;
        meta.execution_mode = Some(StoredMode::Build);
        meta.autopilot = Some(Box::new(StoredAutopilot {
            engaged: true,
            engagement: 1,
            owns_goal: true,
            engaged_at_ms: None,
            continuations: RESUMED_CONTINUATIONS,
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
            elapsed_ms: 0,
            retries: 0,
            last_end: None,
        }));
        store.save().unwrap();
    }

    /// The restarts `background` ran, once it ran one.
    async fn restarted(background: &BackgroundTasks) -> Vec<RestartSeen> {
        loop {
            let restarts = background.restarts_seen();
            if !restarts.is_empty() {
                return restarts;
            }
            smol::future::yield_now().await;
        }
    }

    async fn until_planning(handle: &InteractiveHandle) {
        while !handle.shares().execution_mode.load().is_planning() {
            smol::future::yield_now().await;
        }
    }

    /// A session reopened on a cut-off task and resumed while every admission is held, so its
    /// restart waits for its admission until the guard drops.
    async fn resumed_with_admissions_held(
        session: &TestSession,
    ) -> (InteractiveHandle, BackgroundTasks, MutexGuardArc<()>) {
        let handle = session.spawn_session(true).await;
        let background = handle.background.clone().expect(RESTART_UNHELD);
        within(RESTART_UNHELD, loop_rested(&handle)).await;
        let admissions = background.hold_admissions().await;
        handle.restored.resume().unwrap();
        within(RESTART_UNHELD, loop_rested(&handle)).await;
        (handle, background, admissions)
    }

    fn resumable_cut_off_task() -> TestSession {
        TestSession {
            resume_interrupted: ResumeInterrupted::Ask,
            seed_store: Some(cut_off_task),
            ..TestSession::new(false)
        }
    }

    /// The provider answers nothing until the recovered task was seen waiting, so it is still
    /// running then, and the session shows build in force from its first snapshot until plan is
    /// adopted; with nothing recovered, plan is adopted before any answer. A front end
    /// that selects its own mode, as the SDK does, selects plan as it starts.
    #[test_case(true, false; "once_its_recovered_tasks_finish")]
    #[test_case(false, false; "at_once_with_nothing_recovered")]
    #[test_case(true, true; "as_a_front_end_selecting_it_at_its_start")]
    fn a_reopened_pending_plan_is_adopted(recovered: bool, selects_own_mode: bool) {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(match recovered {
                    true => plan_pending_with_a_cut_off_task,
                    false => plan_pending,
                }),
                tab: TabRuntime {
                    selects_own_mode,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let (answers, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn_session(true).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            if selects_own_mode {
                handle
                    .select_mode(StoredMode::Plan, plan.plan_target(), ModeModel::Kept, None)
                    .await
                    .unwrap();
            }
            let background = handle.background.clone().expect(PENDING_PLAN_LOST);
            let recovering = match recovered {
                true => {
                    let restarts = within(PENDING_PLAN_LOST, restarted(&background)).await;
                    within(PENDING_PLAN_LOST, session.started.recv_async())
                        .await
                        .unwrap();
                    let held = !handle.shares().execution_mode.load().is_planning();
                    let shown = handle.events.snapshot().state.selection.in_force;
                    *session.provider.responses.lock().unwrap() = None;
                    answers.send(text_answer()).unwrap();
                    let modes: Vec<_> = restarts.into_iter().map(|restart| restart.mode).collect();
                    Some((held, shown, modes))
                }
                false => None,
            };
            within(PENDING_PLAN_LOST, until_planning(&handle)).await;
            within(PENDING_PLAN_LOST, loop_rested(&handle)).await;
            let in_force = handle.shares().execution_mode.load_full();
            let shown = handle.events.snapshot().state.selection.in_force;
            let errors = errors(&handle);
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            shutdown_interactive(handle).await;

            assert_eq!(
                recovering,
                recovered.then(|| (true, Some(SelectedMode::Build), vec![AgentMode::Build])),
                "{PENDING_PLAN_LOST}"
            );
            assert_eq!(
                (&*in_force, shown, meta.execution_mode, errors),
                (&plan, None, Some(StoredMode::Plan), Vec::new()),
                "{PENDING_PLAN_LOST}"
            );
        });
    }

    /// A record from before the mode in force was kept restores nothing, a front end that
    /// selects its own mode gets only the mode in force, and a session reopened in plan has plan
    /// both selected and in force: in each, nothing waits to be adopted.
    #[test_case(legacy_plan, false, false, false; "a_legacy_record")]
    #[test_case(plan_pending, true, false, false; "a_front_end_selecting_in_build")]
    #[test_case(plan_in_force, true, false, true; "a_front_end_selecting_in_plan")]
    #[test_case(plan_in_force, false, true, true; "a_session_reopened_in_plan")]
    fn a_reopen_leaves_nothing_to_adopt_for(
        seed: fn(&mut SessionStore),
        selects_own_mode: bool,
        selected: bool,
        planning: bool,
    ) {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(seed),
                tab: TabRuntime {
                    selects_own_mode,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            within(NOTHING_TO_RESTORE, loop_rested(&handle)).await;
            let seeded = (
                handle.mode_route.mode.load_full(),
                handle.mode_route.adoption().is_some(),
                handle.shares().execution_mode.load().is_planning(),
                errors(&handle),
            );
            shutdown_interactive(handle).await;

            let plan = Arc::new(AgentMode::Plan(session.project.join(PLAN_FILE)));
            assert_eq!(
                seeded,
                (selected.then_some(plan), false, planning, Vec::new()),
                "{NOTHING_TO_RESTORE}"
            );
        });
    }

    fn engaged_with_plan_pending(store: &mut SessionStore) {
        plan_pending(store);
        engaged(store);
    }

    /// A front end that opens as the session's controller holds the goal's runs until it
    /// speaks, so its selection comes before the check-in a resumed engagement owes. Selecting
    /// the record's pending plan changes nothing, so it calls off nothing, and with no work to
    /// finish plan is adopted before the check-in runs.
    #[test_case(engaged, StoredMode::Build; "the_mode_in_force")]
    #[test_case(engaged_with_plan_pending, StoredMode::Plan; "a_pending_plan")]
    fn a_resumed_engagement_checks_in_after_its_front_end_selects(
        seed: fn(&mut SessionStore),
        mode: StoredMode,
    ) {
        smol::block_on(async {
            let controller = ControllerId::generate();
            let session = TestSession {
                seed_store: Some(seed),
                tab: TabRuntime {
                    controller: Some(controller),
                    selects_own_mode: true,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session
                .spawn_with(false, None, Some(autopilot_params()))
                .await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            let named = (mode == StoredMode::Plan)
                .then(|| plan.plan_target())
                .flatten();
            handle
                .select_mode(mode, named, ModeModel::Kept, None)
                .await
                .unwrap();
            let epoch = handle.cancels.epoch();
            handle.queue.allow_automatic_runs(controller, true, None);
            handle.goal_deferral.wake();
            within(CHECKIN_CALLED_OFF, session.started.recv_async())
                .await
                .unwrap();
            let running = (
                handle.mode_route.plan_pending(),
                handle.shares().execution_mode.load().is_planning(),
            );
            let checkin = agent::goal_checkin_message(GOAL);
            let checked_in = session
                .provider
                .requests
                .lock()
                .unwrap()
                .last()
                .is_some_and(|request| {
                    request
                        .iter()
                        .any(|message| message.first_text_content() == Some(checkin.as_str()))
                });
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            within(CHECKIN_CALLED_OFF, turn_events(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                (epoch, checked_in, running),
                (0, true, (false, mode == StoredMode::Plan)),
                "{CHECKIN_CALLED_OFF}"
            );
        });
    }

    /// A fresh session's front end selecting build as it starts, as the SDK does, asks the
    /// writer for nothing and calls off nothing.
    #[test]
    fn a_fresh_start_selecting_the_mode_in_force_saves_nothing() {
        smol::block_on(async {
            let session = TestSession {
                tab: TabRuntime {
                    selects_own_mode: true,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            within(SELECTION_SAVED, loop_rested(&handle)).await;
            let paused = handle.writer.upgrade().unwrap().pause();
            within(
                SELECTION_SAVED,
                handle.select_mode(StoredMode::Build, None, ModeModel::Kept, None),
            )
            .await
            .unwrap();
            let passes = paused.passes().try_iter().count();
            drop(paused);
            let epoch = handle.cancels.epoch();
            shutdown_interactive(handle).await;

            assert_eq!((passes, epoch), (0, 0), "{SELECTION_SAVED}");
        });
    }

    /// A record left in build on a turn a stop cut off, with no plan.
    fn cut_off_turn(store: &mut SessionStore) {
        store.session.meta.open_run = Some(StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: Some(0),
        });
    }

    fn plan_in_force_with_a_cut_off_turn(store: &mut SessionStore) {
        plan_in_force(store);
        cut_off_turn(store);
    }

    /// A cut-off turn in a project whose state directory others may write to, where no plan
    /// can be created whatever the umask.
    fn cut_off_turn_in_a_shared_project(store: &mut SessionStore) {
        cut_off_turn(store);
        let project = store
            .dir
            .persistent_path()
            .join(project_subdir(Path::new(&store.session.cwd)));
        fs::create_dir_all(&project).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&project, Permissions::from_mode(SHARED_DIRECTORY_MODE)).unwrap();
    }

    /// The cut-off turn resumes on its own, so only the front end's selection holds it: it
    /// resumes in build once `--yolo` selects build over plan, and in build, the mode in force,
    /// once a move into plan fails because the session cannot create its plan.
    #[test_case(plan_in_force_with_a_cut_off_turn, StoredMode::Build, true; "a_selection")]
    #[test_case(cut_off_turn_in_a_shared_project, StoredMode::Plan, false; "a_failed_selection")]
    fn no_automatic_run_starts_before_its_front_end_selects(
        seed: fn(&mut SessionStore),
        mode: StoredMode,
        selects: bool,
    ) {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                seed_store: Some(seed),
                tab: TabRuntime {
                    selects_own_mode: true,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            within(UNSELECTED_RUN, loop_rested(&handle)).await;
            let unselected = session.provider.requests.lock().unwrap().len();
            let selected = within(
                UNSELECTED_RUN,
                handle.select_mode(mode, None, ModeModel::Kept, None),
            )
            .await
            .is_ok();
            within(UNSELECTED_RUN, wait_for_turn(&handle.event_rx)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let planned = last_request_texts(&session)
                .iter()
                .any(|text| text.contains(crate::prompt::PLAN_MODE_MARKER));
            shutdown_interactive(handle).await;

            assert_eq!(
                (unselected, selected, runs, planned),
                (0, selects, vec![true], false),
                "{UNSELECTED_RUN}"
            );
        });
    }

    fn wakes_suppressed(store: &mut SessionStore) {
        let mut held = WakeSuppression::default();
        held.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
        held.save(&mut store.session.meta);
    }

    /// A report mailed during a prompted run, as a restarted `code` run mails one, waits for
    /// the wake run that takes it, which runs in build before plan is adopted. With wakes held
    /// it starts no run, so plan is adopted at once.
    #[test_case(true; "while_wakes_deliver")]
    #[test_case(false; "while_wakes_are_held")]
    fn a_mailed_report_holds_a_move_into_plan_until_a_run_takes_it(wakes_deliver: bool) {
        smol::block_on(async {
            let session = TestSession {
                seed_store: (!wakes_deliver).then_some(wakes_suppressed as fn(&mut SessionStore)),
                ..TestSession::new(false)
            };
            let (answers, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn_session(true).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            let selecting =
                handle.select_mode(StoredMode::Plan, plan.plan_target(), ModeModel::Kept, None);
            let woken = if wakes_deliver {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                within(MAILED_REPORT_UNHELD, session.started.recv_async())
                    .await
                    .unwrap();
                SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
                within(MAILED_REPORT_UNHELD, selecting).await.unwrap();
                answers.send(text_answer()).unwrap();
                within(MAILED_REPORT_UNHELD, session.started.recv_async())
                    .await
                    .unwrap();
                let held = (
                    handle.mode_route.plan_pending(),
                    handle.shares().execution_mode.load().is_planning(),
                );
                answers.send(text_answer()).unwrap();
                Some(held)
            } else {
                within(MAILED_REPORT_UNHELD, loop_rested(&handle)).await;
                SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
                within(MAILED_REPORT_UNHELD, selecting).await.unwrap();
                None
            };
            within(MAILED_REPORT_UNHELD, until_planning(&handle)).await;
            within(MAILED_REPORT_UNHELD, loop_rested(&handle)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let wake_requests: Vec<_> = session
                .provider
                .requests
                .lock()
                .unwrap()
                .iter()
                .skip(1)
                .map(|request| {
                    (
                        mentions(request, MAILED),
                        request.iter().any(|message| {
                            message
                                .first_text_content()
                                .is_some_and(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
                        }),
                    )
                })
                .collect();
            shutdown_interactive(handle).await;

            assert_eq!(
                (woken, runs, wake_requests),
                match wakes_deliver {
                    true => (Some((true, false)), vec![false, true], vec![(1, false)]),
                    false => (None, Vec::new(), Vec::new()),
                },
                "{MAILED_REPORT_UNHELD}"
            );
        });
    }

    /// Parks every resumed run until it is cancelled, telling the test once it parked. The first
    /// [`install`] in a process wins, so it relies on nextest's process per test.
    struct ParkedRunner(flume::Sender<()>);

    impl ScriptRunner for ParkedRunner {
        fn run(&self, _run: ScriptRun) -> RunFuture {
            Box::pin(async { ScriptOutcome::default() })
        }

        fn resume(&self, resume: ScriptResume) -> RunFuture {
            let parked = self.0.clone();
            Box::pin(async move {
                parked.send(()).unwrap();
                resume.cancel.cancelled().await;
                ScriptOutcome::default()
            })
        }
    }

    const CODE_CALL: &str = "cut-off-code-call";

    const CODE_RUN: &str = "cut-off-code-run";

    const CODE_SNIPPET: &str = "return 1;";

    /// 1 January 3000.
    const FAR_DEADLINE_MS: u64 = 32_503_680_000_000;

    /// A record saved while a move into plan waited, with a `code` run a crash cut off that
    /// stops at `deadline_unix_ms`.
    fn plan_pending_with_a_code_run_until(store: &mut SessionStore, deadline_unix_ms: Option<u64>) {
        plan_pending(store);
        store.save().unwrap();
        begin_test_run(
            &store.dir,
            session_id(),
            CODE_RUN,
            Some(CODE_CALL),
            deadline_unix_ms,
        );
    }

    fn plan_pending_with_a_code_run(store: &mut SessionStore) {
        plan_pending_with_a_code_run_until(store, Some(FAR_DEADLINE_MS));
    }

    fn plan_pending_with_a_code_run_without_a_deadline(store: &mut SessionStore) {
        plan_pending_with_a_code_run_until(store, None);
    }

    /// The runner parks the resumed run until a cancel reaches it, so only the interrupt ends
    /// it.
    #[test_case(plan_pending_with_a_code_run; "with_its_deadline")]
    #[test_case(plan_pending_with_a_code_run_without_a_deadline; "without_a_deadline")]
    fn an_interrupt_ends_a_resumed_code_run_and_lets_plan_in(seed: fn(&mut SessionStore)) {
        smol::block_on(async {
            let (parks, parked) = flume::unbounded();
            install(Arc::new(ParkedRunner(parks)));
            let session = TestSession {
                history: vec![
                    Message::user(PROMPT.into()),
                    Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            CODE_CALL,
                            CODE_TOOL_NAME,
                            serde_json::json!({ CODE_FIELD: CODE_SNIPPET }),
                        )],
                        ..Default::default()
                    },
                ],
                seed_store: Some(seed),
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let background = handle.background.clone().expect(CODE_RUN_UNENDED);
            within(CODE_RUN_UNENDED, parked.recv_async()).await.unwrap();
            within(CODE_RUN_UNENDED, loop_rested(&handle)).await;
            let running = (
                handle.mode_route.plan_pending(),
                handle.shares().execution_mode.load().is_planning(),
                background.work().active,
            );
            within(CODE_RUN_UNENDED, handle.interrupt()).await.unwrap();
            within(CODE_RUN_UNENDED, until_planning(&handle)).await;
            let detail = SessionDatabase::open(&session.state_dir)
                .unwrap()
                .load_script_run(CODE_RUN)
                .unwrap()
                .and_then(|row| row.detail);
            let errors = errors(&handle);
            shutdown_interactive(handle).await;

            assert_eq!(
                (running, errors),
                ((true, false, true), Vec::new()),
                "{CODE_RUN_UNENDED}"
            );
            assert!(
                detail.is_some_and(|detail| detail.contains(CANCELLED)),
                "{CODE_RUN_UNENDED}"
            );
        });
    }

    /// The provider holds every answer, so the run or the restarted task still runs when the
    /// record is read.
    #[test_case(true; "while_a_run_is_current")]
    #[test_case(false; "while_work_holds_a_move_into_plan")]
    fn a_held_selection_is_saved_before_it_answers(run_current: bool) {
        smol::block_on(async {
            let session = match run_current {
                true => TestSession::new(false),
                false => resumable_cut_off_task(),
            };
            let (answers, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let (handle, admissions) = match run_current {
                true => {
                    let handle = session.spawn_session(true).await;
                    handle.queue.prompt(prompt(PROMPT)).unwrap();
                    within(HELD_SELECTION_UNSAVED, session.started.recv_async())
                        .await
                        .unwrap();
                    (handle, None)
                }
                false => {
                    let (handle, _, admissions) = resumed_with_admissions_held(&session).await;
                    (handle, Some(admissions))
                }
            };
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            within(
                HELD_SELECTION_UNSAVED,
                handle.select_mode(StoredMode::Plan, plan.plan_target(), ModeModel::Kept, None),
            )
            .await
            .unwrap();
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            let held = !handle.shares().execution_mode.load().is_planning();
            if let Some(admissions) = admissions {
                drop(admissions);
                within(HELD_SELECTION_UNSAVED, session.started.recv_async())
                    .await
                    .unwrap();
            }
            *session.provider.responses.lock().unwrap() = None;
            answers.send(text_answer()).unwrap();
            within(HELD_SELECTION_UNSAVED, until_planning(&handle)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                (held, meta.mode, meta.execution_mode),
                (true, Some(StoredMode::Plan), Some(StoredMode::Build)),
                "{HELD_SELECTION_UNSAVED}"
            );
        });
    }

    /// The restart cannot be admitted while admissions are held, so only its hold counts it as
    /// work that a move into plan waits for.
    #[test]
    fn a_restart_waiting_for_its_admission_holds_a_move_into_plan() {
        smol::block_on(async {
            let session = resumable_cut_off_task();
            let (answers, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let (handle, background, admissions) = resumed_with_admissions_held(&session).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            within(
                RESTART_UNHELD,
                handle.select_mode(StoredMode::Plan, plan.plan_target(), ModeModel::Kept, None),
            )
            .await
            .unwrap();
            within(RESTART_UNHELD, loop_rested(&handle)).await;
            let held = (
                handle.shares().execution_mode.load().is_planning(),
                handle.mode_route.plan_pending(),
            );
            drop(admissions);
            within(RESTART_UNHELD, session.started.recv_async())
                .await
                .unwrap();
            *session.provider.responses.lock().unwrap() = None;
            answers.send(text_answer()).unwrap();
            within(RESTART_UNHELD, until_planning(&handle)).await;
            let modes: Vec<_> = background
                .restarts_seen()
                .into_iter()
                .map(|restart| restart.mode)
                .collect();
            shutdown_interactive(handle).await;

            assert_eq!(
                (held, modes),
                ((false, true), vec![AgentMode::Build]),
                "{RESTART_UNHELD}"
            );
        });
    }

    /// A task cut off with nothing said yet.
    fn cut_off_with_nothing_said(store: &mut SessionStore) {
        cut_off_task_holding(store, StoredMode::Build, &[]);
    }

    /// A task cut off after an earlier restart, whose reminder its history keeps.
    fn cut_off_after_a_restart(store: &mut SessionStore) {
        cut_off_task_holding(store, StoredMode::Build, &restarted_before());
    }

    fn restarted_before() -> Vec<Message> {
        vec![
            Message::user(PROMPT.into()),
            assistant(ANSWER),
            Message::observation(task_reminder()),
            assistant(ANSWER),
        ]
    }

    /// The reminder a task cut off with nothing of its own left open restarts with, its stop
    /// unannounced as a crash's is.
    fn task_reminder() -> String {
        nudge(StopCause::Crash, true, &[], None).unwrap()
    }

    /// What a request says of a message: whether it is the user's side, what it says, and
    /// whether it is the harness's.
    fn said(message: &Message) -> (bool, Option<&str>, bool) {
        (
            matches!(message.role, Role::User),
            message.first_text_content(),
            message.is_observation(),
        )
    }

    /// A restarted task's first request is its history, then its reminder as the one new
    /// observation, then the standing reminders. Its chat announces no prompt, and tells the
    /// reminder once, as an injected message it names.
    #[test_case(cut_off_with_nothing_said, Vec::new(); "with_nothing_said")]
    #[test_case(cut_off_after_a_restart, restarted_before(); "after_an_earlier_restart")]
    fn a_restarted_task_reads_its_reminder_as_an_observation(
        seed: fn(&mut SessionStore),
        kept: Vec<Message>,
    ) {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(seed),
                ..resumable_cut_off_task()
            };
            let handle = session.spawn_session(true).await;
            let background = handle.background.clone().expect(REMINDER_AS_PROMPT);
            handle.restored.resume().unwrap();
            let restarts = within(REMINDER_AS_PROMPT, restarted(&background)).await;
            within(REMINDER_AS_PROMPT, async {
                while background.work().active {
                    smol::future::yield_now().await;
                }
            })
            .await;
            let task_envelopes: Vec<_> = iter::from_fn(|| handle.event_rx.try_recv().ok())
                .filter(|envelope| envelope.subagent.is_some())
                .collect();
            shutdown_interactive(handle).await;

            let reminder = task_reminder();
            let refusals: Vec<_> = restarts
                .into_iter()
                .map(|restart| restart.refusal)
                .collect();
            let announced: Vec<_> = task_envelopes
                .iter()
                .filter_map(|envelope| envelope.subagent.as_ref())
                .map(|task| task.prompt.as_deref())
                .collect();
            let told: Vec<_> = task_envelopes
                .iter()
                .filter_map(|envelope| match &envelope.event {
                    AgentEvent::Injected {
                        text, message_id, ..
                    } if *text == reminder => Some(message_id.is_some()),
                    _ => None,
                })
                .collect();
            let prompted = task_envelopes.iter().any(|envelope| {
                matches!(&envelope.event, AgentEvent::ChildUserMessage { text, .. } if *text == reminder)
            });
            let requests = session.provider.requests.lock().unwrap();
            let first = requests.first().expect(REMINDER_AS_PROMPT);
            let (history, rest) = first.split_at(kept.len().min(first.len()));
            let Some((read, standing)) = rest.split_first() else {
                panic!("{REMINDER_AS_PROMPT}: {first:#?}");
            };
            assert_eq!(refusals, [None], "{REMINDER_AS_PROMPT}");
            assert!(
                announced.iter().all(Option::is_none),
                "{REMINDER_AS_PROMPT}: {announced:?}"
            );
            assert_eq!(told, [true], "{REMINDER_AS_PROMPT}");
            assert!(!prompted, "{REMINDER_AS_PROMPT}");
            assert_eq!(
                history.iter().map(said).collect::<Vec<_>>(),
                kept.iter().map(said).collect::<Vec<_>>(),
                "{REMINDER_AS_PROMPT}"
            );
            assert_eq!(
                said(read),
                (true, Some(reminder.as_str()), true),
                "{REMINDER_AS_PROMPT}"
            );
            assert!(
                standing.iter().all(|message| message.is_observation()
                    && message.first_text_content() != Some(reminder.as_str())),
                "{REMINDER_AS_PROMPT}: {standing:#?}"
            );
        });
    }

    #[test]
    fn stop_on_a_reopened_session_drains_recovered_tasks() {
        smol::block_on(async {
            let session = resumable_cut_off_task();
            let (handle, background, admissions) = resumed_with_admissions_held(&session).await;
            let held = background.work().active;
            let stopping = smol::spawn({
                let background = background.clone();
                async move { background.stop().await }
            });
            within(STOP_UNDRAINED, async {
                while !background.stopping() {
                    smol::future::yield_now().await;
                }
            })
            .await;
            drop(admissions);
            let stopped = within(STOP_UNDRAINED, stopping).await;
            let [restart] = within(STOP_UNDRAINED, restarted(&background))
                .await
                .try_into()
                .expect(STOP_UNDRAINED);
            within(STOP_UNDRAINED, async {
                while background.work().active {
                    smol::future::yield_now().await;
                }
            })
            .await;
            shutdown_interactive(handle).await;

            assert_eq!(
                (held, stopped, restart.refusal.is_some()),
                (true, Ok(()), true),
                "{STOP_UNDRAINED}"
            );
        });
    }

    const PLAN_PROMPT_UNHELD: &str =
        "a prompt in plan must wait while work outside plan can still finish, then run in plan";

    /// Whether `request` runs in plan, by the last mode it was told it runs in.
    fn runs_in_plan(request: &[Message]) -> bool {
        request
            .iter()
            .rev()
            .filter_map(Message::first_text_content)
            .find(|text| {
                text.contains(crate::prompt::PLAN_MODE_MARKER)
                    || text.contains(crate::prompt::BUILD_MODE_MARKER)
            })
            .is_some_and(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
    }

    /// Each main request: whether it ran in plan, and which of `texts` it carried.
    fn requests_carrying(session: &TestSession, texts: &[&str]) -> Vec<(bool, Vec<bool>)> {
        session
            .provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| {
                (
                    runs_in_plan(request),
                    texts
                        .iter()
                        .map(|text| mentions(request, text) > 0)
                        .collect(),
                )
            })
            .collect()
    }

    async fn until_requested(session: &TestSession, text: &str) {
        while !session
            .provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| mentions(request, text) > 0)
        {
            smol::future::yield_now().await;
        }
    }

    /// A session with a background task running and a move into plan pending on it.
    async fn plan_pending_on_a_task(
        session: &TestSession,
    ) -> (InteractiveHandle, flume::Sender<StreamResponse>) {
        let handle = session.spawn_session(true).await;
        let tasks = handle.background.clone().expect(PLAN_PROMPT_UNHELD);
        let (child, _, _) = background_child(&tasks, CHILD_TASK).await;
        let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
        handle.set_mode(plan, PermissionMode::Ask).await.unwrap();
        (handle, child)
    }

    /// The task's report runs in build while the prompt in plan waits, and the prompt runs in
    /// plan once the report ran.
    #[test]
    fn a_waiting_plan_prompt_lets_reports_run_first() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, child) = plan_pending_on_a_task(&session).await;
            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let waiting = (
                requests_carrying(&session, &[]),
                handle.queue.sender().len(),
            );

            child.send(text_answer()).unwrap();
            within(
                PLAN_PROMPT_UNHELD,
                until_requested(&session, PLANNING_PROMPT),
            )
            .await;
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let requests = requests_carrying(&session, &[PLANNING_PROMPT]);
            shutdown_interactive(handle).await;

            assert_eq!(waiting, (Vec::new(), 1), "{PLAN_PROMPT_UNHELD}");
            assert_eq!(
                (runs, requests),
                (
                    vec![true, false],
                    vec![(false, vec![false]), (true, vec![true])]
                ),
                "{PLAN_PROMPT_UNHELD}"
            );
        });
    }

    /// A Build prompt queued behind the waiting prompt in plan keeps its place, and the task's
    /// report still runs first.
    #[test]
    fn a_build_prompt_behind_a_waiting_plan_prompt_neither_starts_nor_blocks_reports() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, child) = plan_pending_on_a_task(&session).await;
            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            handle
                .queue
                .push(QueueItem::prepared(
                    prompt(SECOND_PROMPT),
                    handle.queue.generations().current(),
                    PromptAdmission::Queue,
                    None,
                ))
                .unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let waiting = (
                requests_carrying(&session, &[]),
                handle.queue.sender().len(),
            );

            child.send(text_answer()).unwrap();
            within(PLAN_PROMPT_UNHELD, until_requested(&session, SECOND_PROMPT)).await;
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let requests = requests_carrying(&session, &[PLANNING_PROMPT, SECOND_PROMPT]);
            shutdown_interactive(handle).await;

            assert_eq!(waiting, (Vec::new(), 2), "{PLAN_PROMPT_UNHELD}");
            assert_eq!(
                requests
                    .iter()
                    .map(|(_, carried)| carried.as_slice())
                    .collect::<Vec<_>>(),
                [[false, false], [true, false], [true, true]],
                "{PLAN_PROMPT_UNHELD}"
            );
            assert_eq!(
                requests
                    .iter()
                    .take(2)
                    .map(|(plans, _)| *plans)
                    .collect::<Vec<_>>(),
                [false, true],
                "{PLAN_PROMPT_UNHELD}"
            );
        });
    }

    /// The SDK selects its mode as it starts and sends its prompts through the queue.
    #[test]
    fn an_sdk_plan_prompt_waits_for_background_work() {
        smol::block_on(async {
            let session = TestSession {
                tab: TabRuntime {
                    selects_own_mode: true,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.clone().expect(PLAN_PROMPT_UNHELD);
            let (child, _, _) = background_child(&tasks, CHILD_TASK).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            handle
                .select_mode(StoredMode::Plan, plan.plan_target(), ModeModel::Kept, None)
                .await
                .unwrap();
            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let waiting = (requests_carrying(&session, &[]), tasks.active_count());

            child.send(text_answer()).unwrap();
            within(
                PLAN_PROMPT_UNHELD,
                until_requested(&session, PLANNING_PROMPT),
            )
            .await;
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let requests = requests_carrying(&session, &[PLANNING_PROMPT]);
            shutdown_interactive(handle).await;

            assert_eq!(waiting, (Vec::new(), 1), "{PLAN_PROMPT_UNHELD}");
            assert_eq!(
                requests,
                [(false, vec![false]), (true, vec![true])],
                "{PLAN_PROMPT_UNHELD}"
            );
        });
    }

    #[test]
    fn two_waiting_plan_prompts_batch_once_open() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, child) = plan_pending_on_a_task(&session).await;
            handle
                .queue
                .sender()
                .set_delivery(QueueDelivery::TogetherNextTurn);
            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let waiting = (
                requests_carrying(&session, &[]),
                handle.queue.sender().len(),
            );

            child.send(text_answer()).unwrap();
            within(
                PLAN_PROMPT_UNHELD,
                until_requested(&session, PLANNING_PROMPT),
            )
            .await;
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let requests = requests_carrying(&session, &[PLANNING_PROMPT, SECOND_PROMPT]);
            shutdown_interactive(handle).await;

            assert_eq!(waiting, (Vec::new(), 2), "{PLAN_PROMPT_UNHELD}");
            assert_eq!(
                requests,
                [(false, vec![false, false]), (true, vec![true, true])],
                "{PLAN_PROMPT_UNHELD}"
            );
        });
    }

    const KEPT_PLAN_PROMPT: &str = "a prompt in plan kept across a switch back to build must \
        refuse a takeover, wait for the work, and then run in plan, edited or not";

    /// Row 16a: the switch back adopts build at once and the prompt keeps its plan stamp, which
    /// an edit keeps too.
    #[test_case(false; "as_sent")]
    #[test_case(true; "edited")]
    fn a_kept_plan_prompt_after_a_switch_back_refuses_takeover_and_waits_for_the_work(
        edited: bool,
    ) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, child) = plan_pending_on_a_task(&session).await;
            let kept = handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            handle
                .set_mode(AgentMode::Build, PermissionMode::Ask)
                .await
                .unwrap();

            let takeover = take_over_with(&handle, kept);
            let text = if edited {
                let edit = queue_request(&handle, |reply| QueueRequest::Edit {
                    id: kept,
                    expected_revision: None,
                    input: Box::new(prompt(SECOND_PROMPT)),
                    reply,
                });
                assert!(matches!(edit, Ok(true)), "{KEPT_PLAN_PROMPT}: {edit:?}");
                SECOND_PROMPT
            } else {
                PLANNING_PROMPT
            };
            within(KEPT_PLAN_PROMPT, loop_rested(&handle)).await;
            let waiting = (
                requests_carrying(&session, &[]),
                handle.queue.sender().len(),
            );
            child.send(text_answer()).unwrap();
            within(KEPT_PLAN_PROMPT, until_requested(&session, text)).await;
            within(KEPT_PLAN_PROMPT, loop_rested(&handle)).await;
            let requests = requests_carrying(&session, &[text]);
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    takeover,
                    Err(ControlError::QueueRefused(QueueChangeRefusal::PlanChoice))
                ),
                "{KEPT_PLAN_PROMPT}: {takeover:?}"
            );
            assert_eq!(waiting, (Vec::new(), 1), "{KEPT_PLAN_PROMPT}");
            assert_eq!(
                requests,
                [(false, vec![false]), (true, vec![true])],
                "{KEPT_PLAN_PROMPT}"
            );
        });
    }

    const HELD_PLAN_PROMPT_SENT: &str = "a held prompt in plan must not be sent on while the \
        session routes prompts to build, and must stay held";

    #[test]
    fn a_held_plan_prompt_is_not_sent_on_after_a_switch_back() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, child) = plan_pending_on_a_task(&session).await;
            let kept = handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            handle
                .set_mode(AgentMode::Build, PermissionMode::Ask)
                .await
                .unwrap();

            let held = queue_request(&handle, |reply| QueueRequest::Hold {
                id: kept,
                expected_revision: None,
                reply,
            });
            let sent = queue_request(&handle, |reply| QueueRequest::Release {
                id: kept,
                expected_revision: None,
                reply,
            });
            within(HELD_PLAN_PROMPT_SENT, loop_rested(&handle)).await;
            let held_lanes: Vec<_> = handle
                .queue
                .listing()
                .entries
                .iter()
                .map(|entry| matches!(entry.lane, QueueLane::Held))
                .collect();
            let requests = requests_carrying(&session, &[]);
            child.send(text_answer()).unwrap();
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    (held, sent),
                    (
                        Ok(true),
                        Err(ControlError::QueueRefused(QueueChangeRefusal::PlanChoice))
                    )
                ),
                "{HELD_PLAN_PROMPT_SENT}"
            );
            assert_eq!(
                (held_lanes, requests),
                (vec![true], Vec::new()),
                "{HELD_PLAN_PROMPT_SENT}"
            );
        });
    }

    /// A record saved while a move into plan waited on a task a shutdown cut off, with a
    /// prompt in plan that was still queued.
    fn plan_pending_with_a_cut_off_task_and_a_plan_prompt(store: &mut SessionStore) {
        store.session.meta.queued_messages = vec![StoredQueuedPrompt {
            text: PLANNING_PROMPT.into(),
            mode: Some(StoredMode::Plan),
            images: Vec::new(),
            paste_ranges: Vec::new(),
        }];
        plan_pending_with_a_cut_off_task(store);
    }

    /// The restored prompt comes back held, and once released it waits while the recovered
    /// task's request is out, then runs in plan. The provider answers nothing until then.
    #[test]
    fn a_restored_plan_prompt_waits_for_recovered_tasks() {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(plan_pending_with_a_cut_off_task_and_a_plan_prompt),
                ..TestSession::new(false)
            };
            let (answers, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn_session(true).await;
            let background = handle.background.clone().expect(PLAN_PROMPT_UNHELD);
            within(PLAN_PROMPT_UNHELD, restarted(&background)).await;
            within(PLAN_PROMPT_UNHELD, session.started.recv_async())
                .await
                .unwrap();
            let restored = handle
                .queue
                .listing()
                .entries
                .iter()
                .find(|entry| matches!(entry.lane, QueueLane::Held))
                .map(|entry| entry.id)
                .expect(PLAN_PROMPT_UNHELD);
            queue_request(&handle, |reply| QueueRequest::Release {
                id: restored,
                expected_revision: None,
                reply,
            })
            .unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let waiting = (
                requests_carrying(&session, &[PLANNING_PROMPT]),
                handle.queue.sender().len(),
            );

            *session.provider.responses.lock().unwrap() = None;
            answers.send(text_answer()).unwrap();
            within(
                PLAN_PROMPT_UNHELD,
                until_requested(&session, PLANNING_PROMPT),
            )
            .await;
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let requests = requests_carrying(&session, &[PLANNING_PROMPT]);
            shutdown_interactive(handle).await;

            assert_eq!(
                waiting,
                (vec![(false, vec![false])], 1),
                "{PLAN_PROMPT_UNHELD}"
            );
            assert_eq!(
                requests.last(),
                Some(&(true, vec![true])),
                "{PLAN_PROMPT_UNHELD}"
            );
        });
    }

    /// The runner parks the resumed run until a cancel reaches it, so only the interrupt ends
    /// it, and the prompt that waited for it runs in plan.
    #[test]
    fn a_gated_prompt_waits_for_a_restarted_code_run_until_an_interrupt() {
        smol::block_on(async {
            let (parks, parked) = flume::unbounded();
            install(Arc::new(ParkedRunner(parks)));
            let session = TestSession {
                history: vec![
                    Message::user(PROMPT.into()),
                    Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            CODE_CALL,
                            CODE_TOOL_NAME,
                            serde_json::json!({ CODE_FIELD: CODE_SNIPPET }),
                        )],
                        ..Default::default()
                    },
                ],
                seed_store: Some(plan_pending_with_a_code_run),
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            within(PLAN_PROMPT_UNHELD, parked.recv_async())
                .await
                .unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let waiting = (
                requests_carrying(&session, &[PLANNING_PROMPT]),
                handle.queue.sender().len(),
            );

            within(PLAN_PROMPT_UNHELD, handle.interrupt())
                .await
                .unwrap();
            within(
                PLAN_PROMPT_UNHELD,
                until_requested(&session, PLANNING_PROMPT),
            )
            .await;
            within(PLAN_PROMPT_UNHELD, loop_rested(&handle)).await;
            let requests = requests_carrying(&session, &[PLANNING_PROMPT]);
            shutdown_interactive(handle).await;

            assert!(
                waiting.0.iter().all(|(_, carried)| carried == &[false]) && waiting.1 == 1,
                "{PLAN_PROMPT_UNHELD}: {waiting:?}"
            );
            assert_eq!(
                requests.last(),
                Some(&(true, vec![true])),
                "{PLAN_PROMPT_UNHELD}"
            );
        });
    }

    /// The restarted task waits on the provider, so it still runs as the selection lands.
    #[test]
    fn a_startup_selection_overrides_the_seed() {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(plan_pending_with_a_cut_off_task),
                tab: TabRuntime {
                    selects_own_mode: true,
                    ..TabRuntime::default()
                },
                ..TestSession::new(false)
            };
            let (answers, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn_session(true).await;
            let background = handle.background.clone().expect(SEED_NOT_OVERRIDDEN);
            let restarts = within(SEED_NOT_OVERRIDDEN, restarted(&background)).await;
            within(SEED_NOT_OVERRIDDEN, session.started.recv_async())
                .await
                .unwrap();
            handle
                .select_mode(StoredMode::Build, None, ModeModel::Kept, None)
                .await
                .unwrap();
            within(SEED_NOT_OVERRIDDEN, loop_rested(&handle)).await;
            let selected = (
                handle.shares().execution_mode.load_full(),
                handle.mode_route.mode.load_full(),
                handle.cancels.epoch(),
                background.active_count(),
                errors(&handle),
            );
            *session.provider.responses.lock().unwrap() = None;
            answers.send(text_answer()).unwrap();
            shutdown_interactive(handle).await;

            let build = Arc::new(AgentMode::Build);
            assert_eq!(
                selected,
                (Arc::clone(&build), Some(build), 1, 1, Vec::new()),
                "{SEED_NOT_OVERRIDDEN}"
            );
            assert_eq!(
                restarts
                    .into_iter()
                    .map(|restart| restart.mode)
                    .collect::<Vec<_>>(),
                [AgentMode::Build],
                "{SEED_NOT_OVERRIDDEN}"
            );
        });
    }

    #[test_case(build_pending_with_a_cut_off_build_task, Some(BUILD_FROM_READ_ONLY); "a_build_task")]
    #[test_case(build_pending_with_a_cut_off_plan_task, None; "a_plan_task")]
    fn a_reopened_move_out_of_plan_restarts_its_tasks_in_plan(
        seed: fn(&mut SessionStore),
        refusal: Option<&str>,
    ) {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(seed),
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let background = handle.background.clone().expect(MOVE_OUT_OF_PLAN);
            let restarts = within(MOVE_OUT_OF_PLAN, restarted(&background)).await;
            shutdown_interactive(handle).await;

            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            let [restart] = restarts.as_slice() else {
                panic!("{MOVE_OUT_OF_PLAN}: {restarts:?}");
            };
            assert_eq!(
                (&restart.mode, restart.refusal.as_deref()),
                (&plan, refusal),
                "{MOVE_OUT_OF_PLAN}"
            );
        });
    }

    #[cfg(unix)]
    const PEERED: &str = "the schema migration landed";

    #[cfg(unix)]
    const PEER_QUEUED: &str = "queued";

    #[cfg(unix)]
    const PEER_DELIVERED: &str = "delivered";

    #[cfg(unix)]
    const PEER_WOKEN_ONCE: &str = "a peer message must wake an idle session once";

    /// A peer message to an idle session starts one run, which reaches the model once, and
    /// the next prompt's run carries it as history alone. A quiet one starts no run and never
    /// reaches the model.
    #[cfg(unix)]
    #[test_case(false, PEER_QUEUED, &[true, false], &[1, 1]; "wakes_once")]
    #[test_case(true, PEER_DELIVERED, &[false], &[0]; "quiet_never_wakes")]
    fn a_peer_message_wakes_an_idle_session_once(
        quiet: bool,
        status: &str,
        automatic: &[bool],
        mentioned: &[usize],
    ) {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
            let session = TestSession {
                peer_host: Some(Arc::clone(&host)),
                messaging: MessagingConfig {
                    inbound: caudra_config::InboundPolicy::Accept,
                    ..MessagingConfig::default()
                },
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let sender = host
                .register(PeerDescriptor {
                    session_id: SessionId::generate(),
                    name: PEER_REQUEST.into(),
                    cwd,
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound: caudra_config::InboundPolicy::Auto,
                    blocked: false,
                    busy: false,
                })
                .unwrap();
            let target = sender
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .find(|peer| peer.cwd == session.project)
                .expect(PEER_WOKEN_ONCE)
                .target;
            let receipt = sender
                .send_named(
                    &target,
                    PEERED,
                    None,
                    quiet,
                    RequestIdentity::call(PEER_REQUEST),
                )
                .await
                .unwrap();
            if !quiet {
                within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            }
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(receipt.status, status, "{PEER_WOKEN_ONCE}");
            assert_eq!(runs, automatic, "{PEER_WOKEN_ONCE}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .map(|request| mentions(request, PEERED))
                    .collect::<Vec<_>>(),
                mentioned,
                "{PEER_WOKEN_ONCE}"
            );
        });
    }

    #[cfg(unix)]
    const MOVED_PEER: &str = "a local cd must register the session's peer again where it moved";

    #[cfg(unix)]
    const SWAP_MESSAGE: &str =
        "a message sent across a move must be refused with its reason or reach the session";

    #[cfg(unix)]
    const BEFORE_MOVE: &str = "before-move";

    #[cfg(unix)]
    const AFTER_MOVE: &str = "after-move";

    /// A messaging host in a private directory, with the directory.
    #[cfg(unix)]
    fn messaging_host() -> (tempfile::TempDir, Arc<PeerHost>, PathBuf) {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
            .tempdir()
            .unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
        (directory, host, cwd)
    }

    /// The address `sender` reaches `handle`'s session at, as discovery lists it now.
    #[cfg(unix)]
    async fn session_target(sender: &PeerSession, handle: &InteractiveHandle) -> String {
        let session = handle.peer().current().unwrap().session_id();
        sender
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|peer| peer.session_id == session)
            .unwrap()
            .target
    }

    const HELD_MOVE_REFUSED: &str =
        "a move handed a link's hold takes the session's tasks over from it";
    const HELD_MOVE_KEPT: &str = "a move lets go of the hold it was handed once it ends";

    /// A move a link hands its hold to takes the session's tasks over from that hold rather
    /// than holding them anew, which the link's hold would refuse, and lets go once it ends
    /// (R-6HOLD).
    #[test]
    fn a_move_handed_a_links_hold_takes_the_tasks_over_and_lets_go() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.clone().expect(NO_RUNTIME);
            let held = TransitionHold::hold(Some(&tasks)).await.unwrap();

            let moved = transition(
                &handle,
                Transition::HeldRebind {
                    target: Box::new(WorkspaceRebindTarget::Local {
                        cwd: other,
                        permissions: PermissionsConfig::default(),
                    }),
                    held,
                },
            )
            .await;
            let let_go = tasks.suspend().is_ok();
            shutdown_interactive(handle).await;

            assert!(moved.is_ok(), "{HELD_MOVE_REFUSED}: {moved:?}");
            assert!(let_go, "{HELD_MOVE_KEPT}");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_local_cd_moves_the_sessions_peer_entry() {
        smol::block_on(async {
            let (_directory, host, cwd) = messaging_host();
            let session = TestSession {
                peer_host: Some(Arc::clone(&host)),
                ..TestSession::new(false)
            };
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn().await;
            let sender = sender(&host, cwd);

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let listed: Vec<_> = sender
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .map(|peer| peer.cwd)
                .filter(|listed| *listed == other || *listed == session.project)
                .collect();
            shutdown_interactive(handle).await;

            assert_eq!(listed, [other]);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_local_cd_registers_the_sessions_peer_again_where_it_moved() {
        smol::block_on(async {
            let (_directory, host, cwd) = messaging_host();
            let session = TestSession {
                peer_host: Some(Arc::clone(&host)),
                ..TestSession::new(false)
            };
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn().await;
            let sender = sender(&host, cwd);
            let before = session_target(&sender, &handle).await;

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let moved = handle.peer().current().map(|peer| peer.descriptor().cwd);
            let stale = sender
                .send(
                    &before,
                    PEER_REQUEST,
                    None,
                    RequestIdentity::call(BEFORE_MOVE),
                )
                .await
                .unwrap();
            let after = session_target(&sender, &handle).await;
            let reached = sender
                .send(
                    &after,
                    PEER_REQUEST,
                    None,
                    RequestIdentity::call(AFTER_MOVE),
                )
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(moved, Some(other), "{MOVED_PEER}");
            assert_eq!(
                (stale.status.as_str(), stale.reason.as_deref()),
                (
                    crate::peers::STATUS_REFUSED,
                    Some(crate::peers::STALE_TARGET)
                ),
                "{SWAP_MESSAGE}"
            );
            assert_ne!(
                reached.status,
                crate::peers::STATUS_REFUSED,
                "{SWAP_MESSAGE}"
            );
        });
    }

    /// The servers a session moved to: the ones its host starts for the new directory.
    #[test]
    fn a_local_cd_starts_the_mcp_servers_of_the_new_directory() {
        smol::block_on(async {
            let (started_tx, started) = flume::unbounded();
            let session = TestSession {
                mcp_start: Some(Arc::new(move |cwd: PathBuf| {
                    started_tx.send(cwd.clone()).unwrap();
                    Box::pin(async move {
                        start_with_config(server_config(&cwd), &SpaceContext::detached())
                    })
                })),
                ..TestSession::new(false)
            };
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn().await;

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let servers: Vec<String> = handle
                .mcp
                .current()
                .expect(NO_MCP)
                .reader()
                .load()
                .infos
                .iter()
                .map(|info| info.name.clone())
                .collect();
            shutdown_interactive(handle).await;

            assert_eq!(started.try_iter().collect::<Vec<_>>(), vec![other.clone()]);
            assert_eq!(servers, [server_name(&other)]);
        });
    }

    /// The boundary a cd opens names where the session works now, so a
    /// host showing it follows the move.
    #[test]
    fn a_local_cd_publishes_where_the_session_moved_at_its_boundary() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn().await;
            let watcher = handle.events.subscribe();

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let boundary = loop {
                if let SessionEvent::Boundary(snapshot) = watcher.try_recv_event().unwrap() {
                    break snapshot;
                }
            };
            shutdown_interactive(handle).await;

            assert_eq!(boundary.cwd, Some(other));
        });
    }

    const PROMPT_FIRST: &str = "a prompt sent during a goal run must start before the goal goes on";

    const EVALUATED_AFTER_PROMPT: &str =
        "the goal must be evaluated at the end of the prompt's run";

    #[test]
    fn a_deferred_goal_checks_in_once_its_work_settles() {
        const CHILD: &str = "goal-child";
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.goal.set(GOAL).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let _child = background_child(tasks, CHILD).await;
            responses.send(text_answer()).unwrap();
            let deferred = turn_events(&handle.event_rx).await;
            assert!(
                deferred
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalDeferred { .. }))
            );

            tasks.stop().await.unwrap();
            session.started.recv_async().await.unwrap();
            let checkin = agent::goal_checkin_message(GOAL);
            assert!(
                session
                    .provider
                    .requests
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .iter()
                    .any(|message| message.first_text_content() == Some(checkin.as_str()))
            );
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let checked = turn_events(&handle.event_rx).await;
            assert!(
                checked
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. }))
            );

            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            assert_eq!(runs, [false, true, false]);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_prompt_sent_during_a_goal_run_starts_first_and_its_run_evaluates_the_goal() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            handle.goal.set(GOAL).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            let next = session.provider.requests.lock().unwrap()[1].clone();
            assert!(
                next.iter()
                    .any(|message| message.first_text_content() == Some(SECOND_PROMPT)),
                "{PROMPT_FIRST}"
            );
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let goal_run = turn_events(&handle.event_rx).await;
            let prompt_run = turn_events(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert!(
                goal_run
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalDeferred { .. }))
                    && !goal_run
                        .iter()
                        .any(|event| matches!(event, AgentEvent::GoalEvaluating { .. })),
                "{PROMPT_FIRST}"
            );
            assert_eq!(runs, [false, false], "{PROMPT_FIRST}");
            assert!(
                prompt_run
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. })),
                "{EVALUATED_AFTER_PROMPT}"
            );
        });
    }

    const LATER_GOAL_WINS: &str =
        "of two goals set at once the later must replace the earlier and kick off after its run";

    const PICKED_RUN_FIRST: &str =
        "a goal set once an automatic run is picked must wait for that run and kick off after it";

    const GOALS_ANNOUNCED: &str = "each controller must see each goal set, once and in order";

    fn consumed(events: &[AgentEvent], condition: &str) -> bool {
        events.iter().any(
            |event| matches!(event, AgentEvent::QueueItemConsumed { text, .. } if text == condition),
        )
    }

    /// The goals the events announced set, in order.
    fn goals_set(events: &[AgentEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::SessionState(change) => match &**change {
                    SessionStateChange::Goal { goal: Some(goal) } => Some(goal.condition.as_str()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    #[test]
    fn of_two_goals_set_at_once_the_later_replaces_the_earlier_and_kicks_off_after_its_run() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            let controllers = [handle.events.subscribe(), handle.events.subscribe()];
            let barrier = std::sync::Barrier::new(controllers.len());

            let admissions = std::thread::scope(|scope| {
                [GOAL, OTHER_GOAL]
                    .map(|condition| {
                        let (handle, barrier) = (&handle, &barrier);
                        scope.spawn(move || {
                            barrier.wait();
                            (condition, set_goal(handle, condition))
                        })
                    })
                    .map(|thread| thread.join().unwrap())
            });
            let [(earlier, kickoff_run)] = admissions
                .iter()
                .filter_map(|(condition, admission)| match admission {
                    GoalAdmission::Started { run_id } => Some((*condition, *run_id)),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .try_into()
                .expect(LATER_GOAL_WINS);
            let [later] = admissions
                .iter()
                .filter(|(_, admission)| *admission == GoalAdmission::Pending)
                .map(|(condition, _)| *condition)
                .collect::<Vec<_>>()
                .try_into()
                .expect(LATER_GOAL_WINS);
            assert_eq!(handle.goal.active_condition().as_deref(), Some(later));

            session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            let kickoff = session.provider.requests.lock().unwrap()[1].clone();
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let mut seen = Vec::new();
            for controller in &controllers {
                seen.push((run_turn(controller).await, turn_events(controller).await));
            }
            shutdown_interactive(handle).await;

            assert!(kicks_off(&kickoff, later), "{LATER_GOAL_WINS}");
            for ((_, first), _) in &seen {
                assert_eq!(goals_set(first), [earlier, later], "{GOALS_ANNOUNCED}");
            }
            for ((first_run, first), second) in &seen {
                assert_eq!(*first_run, kickoff_run, "{STARTED_NAMES_ITS_RUN}");
                assert!(consumed(first, earlier), "{LATER_GOAL_WINS}");
                assert!(
                    !first
                        .iter()
                        .any(|event| matches!(event, AgentEvent::GoalEvaluating { .. })),
                    "{LATER_GOAL_WINS}"
                );
                assert!(consumed(second, later), "{LATER_GOAL_WINS}");
                assert!(finished(second, later), "{LATER_GOAL_WINS}");
            }
            assert_eq!(
                logged_goals(&session.state_dir),
                [
                    (FIRST_GOAL, earlier.to_owned(), Some(GoalEnd::Replaced)),
                    (FIRST_GOAL + 1, later.to_owned(), Some(GoalEnd::Met)),
                ],
                "{LATER_GOAL_WINS}"
            );
        });
    }

    #[test]
    fn a_goal_set_while_an_automatic_run_is_picked_waits_for_that_run() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(true).await;
            let (held, release) = handle.pick_hold.arm();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            held.recv_async().await.unwrap();
            let gated = handle.queue.sender().dispatch_locked();

            let admission = std::thread::scope(|scope| {
                let (admitting_tx, admitting) = flume::bounded(1);
                let handle = &handle;
                let admitted = scope.spawn(move || {
                    admitting_tx.send(()).unwrap();
                    set_goal(handle, GOAL)
                });
                admitting.recv().unwrap();
                release.send(()).unwrap();
                admitted.join().unwrap()
            });
            for response in [text_answer(), text_answer(), goal_met()] {
                responses.send(response).unwrap();
            }
            turn_events(&handle.event_rx).await;
            let kickoff_turn = turn_events(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let kickoff = session.provider.requests.lock().unwrap()[1].clone();
            shutdown_interactive(handle).await;

            assert!(gated, "{PICKED_RUN_FIRST}");
            assert_eq!(admission, GoalAdmission::Pending, "{PICKED_RUN_FIRST}");
            assert_eq!(runs, [true, false], "{PICKED_RUN_FIRST}");
            assert!(kicks_off(&kickoff, GOAL), "{PICKED_RUN_FIRST}");
            assert!(finished(&kickoff_turn, GOAL), "{PICKED_RUN_FIRST}");
        });
    }

    const PICKED_SHOWS_PROCESSING: &str =
        "a run the session picked shows as processing from its pick, before it begins";

    #[test]
    fn a_run_the_session_picks_shows_as_processing_from_its_pick() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let (held, release) = handle.pick_hold.arm();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            held.recv_async().await.unwrap();
            let processing = handle.queue.sender().is_processing();
            release.send(()).unwrap();
            turn_events(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert!(processing, "{PICKED_SHOWS_PROCESSING}");
        });
    }

    #[test]
    fn prompts_queued_during_a_run_start_after_it_in_order() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();

            for _ in 0..3 {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, RETRIED_PROMPT]
            );
        });
    }

    #[test]
    fn together_next_turn_hands_the_waiting_prompts_to_one_run() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            queue_request(&handle, |reply| QueueRequest::SetDelivery {
                delivery: QueueDelivery::TogetherNextTurn,
                expected_revision: None,
                reply,
            })
            .unwrap();

            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            shutdown_interactive(handle).await;

            let requests = session.provider.requests.lock().unwrap();
            let [_, batched] = requests.as_slice() else {
                panic!("expected two requests, got {}", requests.len());
            };
            let texts = user_texts(batched);
            let [second, retried] = [SECOND_PROMPT, RETRIED_PROMPT]
                .map(|prompt| texts.iter().position(|text| text.contains(prompt)));
            assert!(
                second.is_some() && second < retried,
                "one run takes both prompts in order: {texts:?}"
            );
        });
    }

    #[test]
    fn an_interrupt_replaces_the_running_turn_and_keeps_the_queue() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            let admission = queue_request(&handle, |reply| QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(Box::new(prompt(RETRIED_PROMPT))),
                admission: PromptAdmission::Interrupt,
                controller: None,
                plan_choice: None,
                reply,
            })
            .unwrap();
            assert!(matches!(admission.outcome, QueueOutcome::Replaced { .. }));
            wait_for_turn(&handle.event_rx).await;
            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, RETRIED_PROMPT, SECOND_PROMPT]
            );
        });
    }

    const INTERRUPT_STOPS_LESS: &str =
        "a controller's interrupt must stop the session work a person's interrupt stops";

    const SECOND_INTERRUPT_STOPS_AGAIN: &str =
        "an interrupt that replaces one still waiting must leave the session work alone";

    /// Session work a person's interrupt stops besides the run.
    #[derive(Clone, Copy, Debug)]
    enum InterruptStops {
        Subagent,
        Question,
    }

    #[test_case(InterruptStops::Subagent ; "a_live_subagent")]
    #[test_case(InterruptStops::Question ; "a_pending_question")]
    fn a_controller_interrupt_stops_the_session_work_the_tui_stops(stops: InterruptStops) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let (trigger, subagent) = CancelToken::new();
            handle
                .subagent_cancels
                .insert(CHILD_TASK.to_owned(), trigger);
            let (events, _questions) = flume::unbounded();
            let question = handle
                .answers
                .ask(&EventSender::new(events, 0), QuestionEvent::default())
                .await;

            submit_interrupt(&handle, RETRIED_PROMPT);
            let stopped = match stops {
                InterruptStops::Subagent => subagent.is_cancelled(),
                InterruptStops::Question => !handle.answers.is_pending(question.request_id()),
            };
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(stopped, "{INTERRUPT_STOPS_LESS}");
        });
    }

    #[test]
    fn a_second_interrupt_replaces_the_first_before_it_runs() {
        const FIRST_INTERRUPT: &str = "the interrupt a second one replaces";
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            submit_interrupt(&handle, FIRST_INTERRUPT);
            let (trigger, subagent) = CancelToken::new();
            handle
                .subagent_cancels
                .insert(CHILD_TASK.to_owned(), trigger);
            submit_interrupt(&handle, RETRIED_PROMPT);
            let second_cancelled = subagent.is_cancelled();
            handle.subagent_cancels.cancel_all();
            wait_for_turn(&handle.event_rx).await;
            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
                within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            }
            shutdown_interactive(handle).await;

            assert!(!second_cancelled, "{SECOND_INTERRUPT_STOPS_AGAIN}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, RETRIED_PROMPT, SECOND_PROMPT]
            );
        });
    }

    /// A controller's takeover of the waiting prompt `id`.
    fn take_over_with(handle: &InteractiveHandle, id: QueueItemId) -> Result<bool, ControlError> {
        queue_request(handle, |reply| QueueRequest::SetAdmission {
            id,
            expected_revision: None,
            admission: PromptAdmission::Interrupt,
            reply,
        })
    }

    fn set_paused(handle: &InteractiveHandle, paused: bool) {
        queue_request(handle, |reply| QueueRequest::Pause { paused, reply }).unwrap();
    }

    #[derive(Clone, Copy, Debug)]
    enum TakeoverRefusal {
        Stopping,
        BeingRemoved,
        PlanChoice,
    }

    #[test_case(TakeoverRefusal::Stopping, QueueChangeRefusal::Closed ; "a_stopping_session")]
    #[test_case(TakeoverRefusal::BeingRemoved, QueueChangeRefusal::Closed ; "a_session_being_removed")]
    #[test_case(TakeoverRefusal::PlanChoice, QueueChangeRefusal::PlanChoice ; "a_plan_choice")]
    fn a_refused_takeover_leaves_the_prompt_waiting_and_the_run_going(
        refusal: TakeoverRefusal,
        expected: QueueChangeRefusal,
    ) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let _responses = hold_requests(&session);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let route = |mode: AgentMode| handle.mode_route.mode.store(Some(Arc::new(mode)));
            if matches!(refusal, TakeoverRefusal::PlanChoice) {
                route(AgentMode::Plan(PLAN_FILE_NAME.into()));
            }
            let id = handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            match refusal {
                TakeoverRefusal::Stopping => handle.queue.fence_for_stop(),
                TakeoverRefusal::BeingRemoved => assert!(handle.queue.fence()),
                TakeoverRefusal::PlanChoice => route(AgentMode::Build),
            }

            let refused = take_over_with(&handle, id);

            let waiting: Vec<_> = handle
                .queue
                .listing()
                .entries
                .into_iter()
                .map(|entry| (entry.id, entry.lane))
                .collect();
            assert!(
                matches!(refused, Err(ControlError::QueueRefused(reason)) if reason == expected)
            );
            assert_eq!(waiting, [(id, QueueLane::Queue)]);
            assert!(!handle.cancels.draining());
            handle.queue.lift_fence();
            within(TURN_NEVER_ENDED, handle.interrupt()).await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    #[derive(Clone, Copy, Debug)]
    enum Run {
        Idle,
        Ended,
        Going,
    }

    #[test_case(Run::Idle, &[SECOND_PROMPT] ; "with_no_run_going")]
    #[test_case(Run::Ended, &[PROMPT, SECOND_PROMPT] ; "after_the_run_ended_first")]
    #[test_case(Run::Going, &[PROMPT, SECOND_PROMPT] ; "of_the_running_run")]
    fn a_taken_over_prompt_runs_exactly_once(taken_over: Run, expected: &[&str]) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            if !matches!(taken_over, Run::Idle) {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                session.started.recv_async().await.unwrap();
            }
            let paused = !matches!(taken_over, Run::Going);
            if paused {
                set_paused(&handle, true);
            }
            let id = handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            if matches!(taken_over, Run::Ended) {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }

            assert!(take_over_with(&handle, id).unwrap());
            let lanes: Vec<_> = handle
                .queue
                .listing()
                .entries
                .into_iter()
                .map(|entry| entry.lane)
                .collect();
            if paused {
                set_paused(&handle, false);
            }
            if matches!(taken_over, Run::Going) {
                within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            }
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let left = handle.queue.listing().entries.len();
            shutdown_interactive(handle).await;

            assert!(lanes.iter().all(|lane| *lane == QueueLane::Interrupt));
            assert_eq!(left, 0);
            assert_eq!(session.provider.user_prompts(), expected);
        });
    }

    #[test]
    fn an_interrupt_while_idle_stops_background_work() {
        const CHILD: &str = "idle-interrupt-child";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            let _child = background_child(tasks, CHILD).await;

            submit_interrupt(&handle, PROMPT);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let active = tasks.active_count();
            shutdown_interactive(handle).await;

            assert_eq!(active, 0, "{INTERRUPT_STOPS_LESS}");
            assert_eq!(session.provider.user_prompts(), [PROMPT]);
        });
    }

    #[test]
    fn a_steer_reaches_the_running_turn_only_in_its_mode() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.steer(prompt(SECOND_PROMPT)).unwrap();
            handle
                .queue
                .steer(AgentInput {
                    mode: AgentMode::ReadOnly,
                    ..prompt(RETRIED_PROMPT)
                })
                .unwrap();

            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
            }
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let prompts = session.provider.user_prompts();
            let [first, steered, own_run] = prompts.as_slice() else {
                panic!("expected three requests, got {prompts:?}");
            };
            assert_eq!(first, PROMPT);
            assert!(steered.contains(SECOND_PROMPT), "{steered}");
            assert_eq!(
                own_run, RETRIED_PROMPT,
                "a steer in another mode opens its own run"
            );
        });
    }

    #[test]
    fn a_compaction_queued_between_two_prompts_runs_between_them() {
        const COMPACTED: &str = "/compact";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let compaction = MessageId::generate();
            handle.queue.compact(Some(compaction), None).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.sender().set_paused(false);

            let mut order = Vec::new();
            while order.last() != Some(&SECOND_PROMPT.to_owned()) {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                match envelope.event {
                    AgentEvent::QueueItemConsumed { text, .. } => order.push(text),
                    AgentEvent::QueueCompactStarted { message_id, .. } => {
                        assert_eq!(message_id, compaction);
                        order.push(COMPACTED.to_owned());
                    }
                    _ => {}
                }
            }
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert_eq!(order, [PROMPT, COMPACTED, SECOND_PROMPT]);
        });
    }

    /// A tab numbers the runs it shows, so its runtime refuses a cancel naming the run after
    /// the last one it started, running or ended, and the run that takes that id goes
    /// uncancelled.
    #[test_case(true ; "while_it_runs")]
    #[test_case(false ; "after_it_ended")]
    fn a_tab_refuses_a_cancel_naming_a_run_it_has_not_shown(running: bool) {
        smol::block_on(async {
            let session = TestSession {
                handed: true,
                ..TestSession::new(false)
            };
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let first = handle.cancels.current().unwrap();
            let cancel_next = || {
                command(&handle, |reply| SessionCommand::CancelRun {
                    target: CancelTarget::Run(first + 1),
                    reply,
                })
            };

            let mut refused = None;
            if running {
                refused = Some(cancel_next().await.unwrap());
            }
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            if !running {
                refused = Some(cancel_next().await.unwrap());
            }
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(refused, Some(CancelOutcome::NotIssued));
            assert_eq!(session.provider.user_prompts(), [PROMPT, SECOND_PROMPT]);
        });
    }

    /// A prompt another controller queues tells the tab, which lifts the hold a cancel left
    /// on its next turn; a refused one tells it nothing, so a failed stop is never rearmed past.
    #[test_case(PROMPT, false => true ; "a_queued_prompt")]
    #[test_case(BLANK_PROMPT, false => false ; "a_refused_prompt")]
    #[test_case(PROMPT, true => false ; "a_prompt_while_its_stop_failed")]
    fn a_controller_prompt_tells_the_tab(text: &str, stop_failed: bool) -> bool {
        let (_temp, mut handle, _cancel) = control_handle();
        let _queue = handle.take_queue();
        let person_prompts = handle.tab_reports.person_prompts.subscribe();
        if stop_failed {
            let latch = StopLatch::default();
            latch.settle_for_test(false);
            handle.submission_refusal = Some(Arc::new(move |_| latch.refusal()));
        }

        queue_request(&handle, |reply| QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(prompt(text))),
            admission: PromptAdmission::Queue,
            controller: None,
            plan_choice: None,
            reply,
        })
        .unwrap();

        person_prompts.try_recv().is_ok()
    }

    fn profile_switch() -> Transition {
        Transition::Profile {
            name: BUILTIN_PROFILE_NAME.into(),
            profile: None,
        }
    }

    fn local_rebind() -> Transition {
        Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
            cwd: PathBuf::new(),
            permissions: PermissionsConfig::default(),
        }))
    }

    /// A tab refuses to switch its system prompt or directory while a question waits, so the
    /// question stays answerable once. A session no tab drives does not refuse, nor does a tab
    /// no question holds.
    #[test_case(true, true, profile_switch => true ; "a_tab_switching_profile")]
    #[test_case(true, true, local_rebind => true ; "a_tab_switching_directory")]
    #[test_case(true, false, profile_switch => false ; "a_tab_asking_nothing")]
    #[test_case(false, true, profile_switch => false ; "a_session_without_a_tab")]
    fn a_tab_refuses_to_switch_while_a_question_waits(
        handed: bool,
        asking: bool,
        switch: fn() -> Transition,
    ) -> bool {
        smol::block_on(async {
            let session = TestSession {
                handed,
                ..TestSession::new(false)
            };
            let handle = session.spawn().await;
            let (sender, _events) = flume::unbounded();
            let question = if asking {
                let events = EventSender::new(sender, CONTROL_RUN_ID);
                Some(handle.answers.ask(&events, QuestionEvent::default()).await)
            } else {
                None
            };

            let switched = transition(&handle, switch()).await;
            let waiting = question
                .as_ref()
                .is_none_or(|question| handle.answers.is_pending(question.request_id()));
            drop(question);
            shutdown_interactive(handle).await;

            assert!(waiting);
            matches!(switched, Err(ControlError::Failed(message)) if message == QUESTION_WAITING)
        })
    }

    #[test]
    fn queued_prompts_survive_a_save_and_come_back_held() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle
                .queue
                .sender()
                .set_delivery(QueueDelivery::TogetherNextTurn);
            shutdown_interactive(handle).await;
            let saved = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(
                saved
                    .queued_messages
                    .iter()
                    .map(|prompt| prompt.text.as_str())
                    .collect::<Vec<_>>(),
                [PROMPT, SECOND_PROMPT]
            );
            assert!(saved.queued_messages_together);

            let handle = session.spawn().await;
            let listing = handle.queue.listing();
            shutdown_interactive(handle).await;

            assert_eq!(listing.delivery, QueueDelivery::TogetherNextTurn);
            assert_eq!(
                listing
                    .entries
                    .iter()
                    .map(|entry| (
                        matches!(entry.lane, QueueLane::Held),
                        entry.summary.as_str()
                    ))
                    .collect::<Vec<_>>(),
                [(true, PROMPT), (true, SECOND_PROMPT)]
            );
            let resaved = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(resaved.queued_messages.is_empty());
            assert_eq!(
                resaved
                    .held_queued_messages
                    .iter()
                    .map(|prompt| prompt.text.as_str())
                    .collect::<Vec<_>>(),
                [PROMPT, SECOND_PROMPT]
            );
        });
    }

    #[test]
    fn a_saved_queue_comes_back_while_the_runtime_writes_the_record() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            shutdown_interactive(handle).await;

            let handle = session.spawn().await;
            let listing = handle.queue.listing();
            shutdown_interactive(handle).await;

            assert_eq!(
                listing
                    .entries
                    .iter()
                    .map(|entry| entry.summary.as_str())
                    .collect::<Vec<_>>(),
                [PROMPT]
            );
        });
    }

    #[cfg(unix)]
    #[test_case(true; "its_own_registry_runs_the_tool")]
    #[test_case(false; "another_registry_is_never_consulted")]
    fn a_session_dispatches_only_to_its_own_registry(own: bool) {
        const SESSION_TOOL: &str = "session_scoped";
        const SESSION_CALL: &str = "session-call";
        smol::block_on(async {
            let session = TestSession::new(false);
            let other = Arc::new(ToolRegistry::default());
            let holder = if own { &session.registry } else { &other };
            holder
                .register(
                    Arc::new(NamedMock::new(SESSION_TOOL, ToolAudience::MAIN)),
                    NamedMock::source(),
                )
                .unwrap();
            let handle = session.spawn().await;
            assert_eq!(
                handle.tool_names.iter().any(|name| name == SESSION_TOOL),
                own
            );
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            for (content, stop_reason) in [
                (
                    ContentBlock::tool_use(SESSION_CALL, SESSION_TOOL, serde_json::json!({})),
                    StopReason::ToolUse,
                ),
                (
                    ContentBlock::Text {
                        text: ANSWER.into(),
                    },
                    StopReason::EndTurn,
                ),
            ] {
                responses
                    .send(StreamResponse {
                        message: Message {
                            role: Role::Assistant,
                            content: vec![content],
                            ..Default::default()
                        },
                        stop_reason: Some(stop_reason),
                        ..Default::default()
                    })
                    .unwrap();
            }
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let done = tool_done(&handle.event_rx, SESSION_CALL).await;
            assert_eq!(done.is_error, !own, "{:?}", done.output);
            assert_eq!(
                done.output.as_text().contains(MOCK_TOOL_OUTPUT),
                own,
                "{:?}",
                done.output
            );
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            assert!(!ToolRegistry::global().has(SESSION_TOOL));
        });
    }

    /// Prompt slots whose conventions name how many times they were collected,
    /// keeping the context of every collection.
    #[derive(Default)]
    struct CountingSlots {
        collected: AtomicUsize,
        contexts: StdMutex<Vec<SlotContext>>,
    }

    impl CountingSlots {
        const PLUGIN: &str = "counting";

        fn text(collected: usize) -> String {
            format!("slot collection #{collected}.")
        }

        fn latest(&self) -> String {
            Self::text(self.collected.load(Ordering::SeqCst))
        }
    }

    impl PromptSlotSource for CountingSlots {
        fn collect<'a>(
            &'a self,
            _: &'a AgentConfig,
            context: &'a SlotContext,
        ) -> Pin<Box<dyn Future<Output = ResolvedSlots> + Send + 'a>> {
            self.contexts.lock().unwrap().push(context.clone());
            let collected = self.collected.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                let mut slots = ResolvedSlots::default();
                slots.insert(
                    PromptId::System,
                    Slot::Conventions,
                    SlotEntry {
                        plugin: Arc::from(Self::PLUGIN),
                        content: Self::text(collected),
                    },
                );
                slots
            })
        }
    }

    #[test]
    fn collected_slots_reach_the_system_prompt_only_on_a_rebuild() {
        const RECOLLECTED: &str = "every turn collects the slots again";
        const PREFIX_KEPT: &str = "a turn that keeps the prefix keeps its system prompt";
        const REBUILT: &str = "a rebuild takes the slots collected for it";
        smol::block_on(async {
            let mut session = TestSession::new(false);
            let slots = Arc::new(CountingSlots::default());
            session.slots = Arc::clone(&slots) as Arc<dyn PromptSlotSource>;
            let handle = session.spawn().await;
            let mut turns = Vec::new();
            for mode in [AgentMode::Build, AgentMode::Build, AgentMode::ReadOnly] {
                let mut input = prompt(PROMPT);
                input.mode = mode;
                handle.queue.prompt(input).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let system = session.provider.systems.lock().unwrap().last().cloned();
                turns.push((system.unwrap(), slots.latest()));
            }
            shutdown_interactive(handle).await;

            let [
                (first, first_slots),
                (kept, kept_slots),
                (rebuilt, rebuilt_slots),
            ] = &turns[..]
            else {
                panic!("{RECOLLECTED}: {turns:?}");
            };
            assert!(first.contains(first_slots.as_str()), "{REBUILT}");
            assert_ne!(kept_slots, first_slots, "{RECOLLECTED}");
            assert_eq!(kept, first, "{PREFIX_KEPT}");
            assert!(rebuilt.contains(rebuilt_slots.as_str()), "{REBUILT}");
        });
    }

    #[test]
    fn slot_collection_sees_the_selected_model_and_mode() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            let slots = Arc::new(CountingSlots::default());
            session.slots = Arc::clone(&slots) as Arc<dyn PromptSlotSource>;
            let handle = session.spawn().await;
            let mut input = prompt(PROMPT);
            input.mode = AgentMode::ReadOnly;
            handle.queue.prompt(input).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let contexts = slots.contexts.lock().unwrap();
            let at_startup = SlotContext::new(&session.model, &AgentMode::Build);
            let in_turn = SlotContext::new(&session.model, &AgentMode::ReadOnly);
            assert_eq!(contexts.first(), Some(&at_startup));
            assert_eq!(contexts.last(), Some(&in_turn));
        });
    }

    /// The session itself fires its hooks, so every front end hears a turn the same way.
    #[test_case(false ; "answered")]
    #[test_case(true ; "failed")]
    fn session_hooks_hear_each_turn_and_tool_once_in_order(fails: bool) {
        const REFUSED: &str = "the model is unavailable";
        const HOOKED_TOOL: &str = "hooked";
        const HOOKED_CALL: &str = "hooked-call";
        smol::block_on(async {
            let hooks = Arc::new(RecordingHooks::default());
            let mut session = TestSession::new(false);
            session.hooks = Some(Arc::clone(&hooks) as Arc<dyn SessionHooks>);
            session
                .registry
                .register(
                    Arc::new(NamedMock::new(HOOKED_TOOL, ToolAudience::MAIN)),
                    NamedMock::source(),
                )
                .unwrap();
            let responses = hold_requests(&session);
            if fails {
                session
                    .provider
                    .errors
                    .lock()
                    .unwrap()
                    .push(AgentError::Config {
                        message: REFUSED.into(),
                    });
            } else {
                responses
                    .send(StreamResponse {
                        message: Message {
                            role: Role::Assistant,
                            content: vec![ContentBlock::tool_use(
                                HOOKED_CALL,
                                HOOKED_TOOL,
                                serde_json::json!({}),
                            )],
                            ..Default::default()
                        },
                        stop_reason: Some(StopReason::ToolUse),
                        ..Default::default()
                    })
                    .unwrap();
                responses.send(text_answer()).unwrap();
            }
            let handle = session.spawn().await;

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                if envelope.subagent.is_none()
                    && matches!(
                        envelope.event,
                        AgentEvent::Done { .. } | AgentEvent::Error { .. }
                    )
                {
                    break;
                }
            }
            shutdown_interactive(handle).await;

            let heard: &[&str] = if fails {
                &[TURN_START, TURN_ERROR]
            } else {
                &[TURN_START, TOOL_START, TOOL_DONE, TURN_END]
            };
            assert_eq!(hooks.events(), heard);
        });
    }

    /// Runs every snippet as one `hooks.list()`, asking again when the first call raises
    /// with the module's reference, and hands the test what the call answered.
    #[cfg(unix)]
    struct HookListRunner(flume::Sender<Result<Value, String>>);

    #[cfg(unix)]
    impl HookListRunner {
        const ACTION: &str = "list";

        async fn list(run: &ScriptRun) -> ScriptReply {
            let call = run.host.call(ScriptCall {
                namespace: Some(HOOK_MODULE.to_owned()),
                name: Self::ACTION.to_owned(),
                args: Vec::new(),
                kwargs: Map::new(),
                timeout: None,
                key: None,
            });
            call.reply().await
        }
    }

    #[cfg(unix)]
    impl ScriptRunner for HookListRunner {
        fn run(&self, run: ScriptRun) -> RunFuture {
            let replies = self.0.clone();
            Box::pin(async move {
                let reply = match Self::list(&run).await {
                    Ok(listed) => Ok(listed),
                    Err(_) => Self::list(&run).await,
                };
                let _ = replies.send(reply.map_err(|error| error.message));
                ScriptOutcome::default()
            })
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_hooks_module_lists_the_session_s_hooks_through_code() {
        const CODE_CALL: &str = "code-call";
        const SNIPPET: &str = "await hooks.list()";
        const LIST_FAILED: &str = "hooks.list() failed in a session with a hook runtime";
        smol::block_on(async {
            let (replies, listed) = flume::unbounded();
            install(Arc::new(HookListRunner(replies)));
            let automated = AutomatedSession::new();
            let session = &automated.session;
            crate::tools::native::register(&session.registry).unwrap();
            let handle = automated.spawn(HooksConfig::default()).await;
            assert!(handle.tool_names.iter().any(|name| name == CODE_TOOL_NAME));
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            CODE_CALL,
                            CODE_TOOL_NAME,
                            serde_json::json!({ "code": SNIPPET }),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            responses.send(text_answer()).unwrap();

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            tool_done(&handle.event_rx, CODE_CALL).await;
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let reply = listed.recv_async().await.unwrap();
            assert!(reply.is_ok(), "{LIST_FAILED}: {reply:?}");
        });
    }

    const BOOK: &str = "budget.xlsx";

    const SHEET: &str = "Q1";

    const BUDGET: &str = "Item,Cost\nRent,1200\nFood,300\nTotal,=SUM(B2:B3)";

    const WRITE_CALL: &str = "sheet-write";

    const EDIT_CALL: &str = "sheet-edit";

    /// The cell the user's save fills, which no formula reads.
    const SAVED_CELL: &str = "Q1!A5";

    const EDITED_COST: &str = "Q1!B3";

    const EDITED_TOTAL: &str = "Q1!B4";

    const SHEET_CALL_RAISED: &str = "a sheet call raised";

    /// Runs each snippet as the calls into `module` it lists, a JSON array of
    /// `[member, options]`, and hands the test what any of them raised.
    struct ModuleRunner {
        module: &'static str,
        raised: flume::Sender<String>,
    }

    impl ScriptRunner for ModuleRunner {
        fn run(&self, run: ScriptRun) -> RunFuture {
            let (module, raised) = (self.module, self.raised.clone());
            Box::pin(async move {
                let calls: Vec<(String, Map<String, Value>)> =
                    serde_json::from_str(&run.code).unwrap_or_default();
                for (name, kwargs) in calls {
                    let call = run.host.call(ScriptCall {
                        namespace: Some(module.to_owned()),
                        name,
                        args: Vec::new(),
                        kwargs,
                        timeout: None,
                        key: None,
                    });
                    let reply = call.reply().await;
                    if let Err(error) = reply {
                        let _ = raised.send(error.message);
                    }
                }
                ScriptOutcome::default()
            })
        }
    }

    /// A session under the configured `rules` whose `code` calls run through a [`ModuleRunner`]
    /// for `module`, resumed from its record at each start, with the receiver of what its calls
    /// raised.
    fn module_session(
        module: &'static str,
        rules: Vec<PermissionRule>,
    ) -> (TestSession, Receiver<String>) {
        let (raised, raises) = flume::unbounded();
        install(Arc::new(ModuleRunner { module, raised }));
        let session = TestSession {
            resume_stored: true,
            permission_rules: rules,
            ..TestSession::new(false)
        };
        crate::tools::native::register(&session.registry).unwrap();
        (session, raises)
    }

    /// A `code` call whose snippet runs `calls` through the module its runner calls.
    fn module_calls(id: &str, calls: Value) -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    id,
                    CODE_TOOL_NAME,
                    serde_json::json!({ CODE_FIELD: calls.to_string() }),
                )],
                ..Default::default()
            },
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        }
    }

    fn budget_written() -> StreamResponse {
        module_calls(
            WRITE_CALL,
            serde_json::json!([
                ["create", {"path": BOOK, "sheets": [SHEET]}],
                ["write", {"book": BOOK, "at": format!("{SHEET}!A1"), "grid": BUDGET}],
            ]),
        )
    }

    /// Saves `path` with `cells` set, as the web viewer does: its engine's bytes, made into the
    /// `.xlsx` the save route writes.
    fn save_from_viewer(path: &Path, cells: Value) {
        let mut book = Book::load(&fs::read(path).unwrap()).unwrap();
        let edits = edit::set(cells.as_object().unwrap()).unwrap();
        edit::apply(&mut book, &edits, None).unwrap();
        let saved = Book::from_bytes(&book.to_bytes()).unwrap().save().unwrap();
        fs::write(path, saved).unwrap();
    }

    /// Drops the workbook and drawing versions from the session's record, which an older build's
    /// record or a fork's never kept.
    fn forget_seen_versions(state_dir: &StateDir) {
        let mut stored = StoredSession::load(session_id(), state_dir).unwrap();
        stored.meta.sheet_seen = StoredSeenVersions::default();
        stored.meta.drawing_seen = StoredSeenVersions::default();
        stored.save(state_dir).unwrap();
    }

    /// For each request, the cells each `sheet` reminder in it names.
    fn sheet_reminders(session: &TestSession) -> Vec<Vec<Vec<String>>> {
        let cell = format!("{SHEET}!");
        let requests = session.provider.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| {
                request
                    .iter()
                    .flat_map(|message| &message.content)
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } if text.contains(CHANGED_HEADING) => Some(
                            text.split_whitespace()
                                .filter(|word| word.starts_with(&cell))
                                .map(str::to_owned)
                                .collect(),
                        ),
                        _ => None,
                    })
                    .collect()
            })
            .collect()
    }

    /// The agent writes the budget and the user saves one cell of it in the viewer. The next
    /// turn starts with that cell alone, and the one after with nothing new, whether the
    /// session restarts between turns or its record kept no versions.
    #[test_case(false, false ; "in_one_process")]
    #[test_case(true, false ; "across_restarts")]
    #[test_case(true, true ; "from_a_record_that_kept_no_versions")]
    fn a_turn_starts_with_the_cells_the_user_saved_since_the_agent_wrote(
        restart: bool,
        forget: bool,
    ) {
        smol::block_on(async {
            let (session, raises) = module_session(SHEET_MODULE, Vec::new());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses.send(budget_written()).unwrap();
            let mut handle = session.spawn().await;
            for (turn, text) in [PROMPT, SECOND_PROMPT, RETRIED_PROMPT]
                .into_iter()
                .enumerate()
            {
                responses.send(text_answer()).unwrap();
                handle.queue.prompt(prompt(text)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let first = turn == 0;
                if first {
                    save_from_viewer(
                        &session.project.join(BOOK),
                        serde_json::json!({ SAVED_CELL: "Insurance" }),
                    );
                }
                if restart {
                    shutdown_interactive(handle).await;
                    if forget && first {
                        forget_seen_versions(&session.state_dir);
                    }
                    handle = session.spawn().await;
                }
            }
            shutdown_interactive(handle).await;

            assert_eq!(raises.try_recv().ok(), None, "{SHEET_CALL_RAISED}");
            let saved = vec![vec![SAVED_CELL]];
            assert_eq!(
                sheet_reminders(&session),
                [vec![], vec![], saved.clone(), saved]
            );
        });
    }

    /// The agent writes the budget, then edits a cost. Taken back to before the edit, the
    /// conversation hears of the cells it changed at the next turn's start, and a restart keeps
    /// that it did.
    #[test]
    fn a_rewound_conversation_hears_of_the_edit_it_no_longer_holds() {
        smol::block_on(async {
            let (session, raises) = module_session(SHEET_MODULE, Vec::new());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let edited = module_calls(
                EDIT_CALL,
                serde_json::json!([["set", {"book": BOOK, "cells": { EDITED_COST: 310 }}]]),
            );
            for response in [
                budget_written(),
                text_answer(),
                edited,
                text_answer(),
                text_answer(),
                text_answer(),
            ] {
                responses.send(response).unwrap();
            }
            let handle = session.spawn().await;
            for text in [PROMPT, SECOND_PROMPT] {
                handle.queue.prompt(prompt(text)).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            handle.rewind(None).await.unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert_eq!(raises.try_recv().ok(), None, "{SHEET_CALL_RAISED}");
            let edited = vec![vec![EDITED_COST, EDITED_TOTAL]];
            assert_eq!(
                sheet_reminders(&session),
                [vec![], vec![], vec![], vec![], edited.clone(), edited]
            );
        });
    }

    const FLOW: &str = "flow.excalidraw";

    const DRAW_CALL: &str = "drawing-create";

    const DRAWN_BOX: &str = "a";

    const DRAWN_LABEL: &str = "Start";

    const SAVED_LABEL: &str = "Begin";

    const DRAWING_CALL_RAISED: &str = "a drawing call raised";

    fn flow_drawn() -> StreamResponse {
        let labeled = serde_json::json!({ "type": "rectangle", "id": DRAWN_BOX, "label": { "text": DRAWN_LABEL } });
        module_calls(
            DRAW_CALL,
            serde_json::json!([["create", { "path": FLOW, "elements": [labeled] }]]),
        )
    }

    /// Saves the drawing at `path` with its box labeled anew, as the user's editor does.
    fn relabel_in_editor(path: &Path) {
        let mut scene = Scene::load(&fs::read(path).unwrap()).unwrap();
        let label = serde_json::json!({ "label": SAVED_LABEL });
        scene.update(DRAWN_BOX, label.as_object().unwrap()).unwrap();
        fs::write(path, scene.to_json()).unwrap();
    }

    /// For each request, how many `drawing` reminders in it name the label the user saved.
    fn drawing_reminders(session: &TestSession) -> Vec<usize> {
        let saved = Value::from(SAVED_LABEL).to_string();
        let requests = session.provider.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| {
                request
                    .iter()
                    .flat_map(|message| &message.content)
                    .filter(|block| {
                        matches!(block, ContentBlock::Text { text }
                            if text.contains(DRAWING_CHANGED) && text.contains(&saved))
                    })
                    .count()
            })
            .collect()
    }

    /// What a provider that numbers each conversation's calls alone, as some local
    /// OpenAI-compatible servers do, names every conversation's first call.
    const FIRST_CALL: &str = "call_0";

    const SECOND_CALL: &str = "call_1";

    const TASK_DESCRIPTION: &str = "budget task";

    /// What each task is asked, which routes its requests.
    const TASK_PROMPTS: [&str; 2] = ["Make the rent workbook.", "Make the food workbook."];

    /// The workbook the task asked the matching prompt makes.
    const TASK_BOOKS: [&str; 2] = ["rent.xlsx", "food.xlsx"];

    /// A task of an earlier run whose call never settled its outcome, as one left running in
    /// the background does.
    const OPEN_TASK: &str = "tsk_left_open";

    const SHARED_ID: &str = "two calls of the session tree went by one id";

    const OUTPUT_OF_ANOTHER_CALL: &str = "a conversation's stored outputs are another's";

    fn task_call(id: &str, prompt: &str) -> ContentBlock {
        ContentBlock::tool_use(
            id,
            TASK_TOOL_NAME,
            serde_json::json!({ "description": TASK_DESCRIPTION, "prompt": prompt }),
        )
    }

    fn calling(content: Vec<ContentBlock>) -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content,
                ..Default::default()
            },
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        }
    }

    /// Answers the task asked `prompt` with `responses`, in order.
    fn route(session: &TestSession, prompt: &str, responses: Vec<StreamResponse>) {
        let (sender, receiver) = flume::unbounded();
        for response in responses {
            sender.send(response).unwrap();
        }
        session
            .provider
            .routes
            .lock()
            .unwrap()
            .push((prompt.to_owned(), receiver));
    }

    /// The main conversation and each task's, as the session's record keeps them.
    fn stored_conversations(stored: &StoredSession) -> Vec<Vec<HistoryItem>> {
        let head = resolve_history_head(
            stored.messages(),
            stored.meta.history_head,
            stored.meta.pending_revert.is_some(),
        );
        let main = active_history_items(stored.messages(), head).unwrap();
        let tasks = stored
            .subagents()
            .iter()
            .map(|task| stored.subagent_messages()[&task.tool_use_id].to_vec());
        iter::once(main).chain(tasks).collect()
    }

    /// The workbooks the `sheet` calls of `conversation` saw, as its record keeps their outputs.
    fn books_seen(stored: &StoredSession, conversation: &[HistoryItem]) -> Vec<String> {
        retraced(conversation, |call_id| {
            stored.tool_outputs().get(call_id).map(Arc::as_ref)
        })
        .sheets
        .into_keys()
        .filter_map(|path| {
            Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect()
    }

    /// The main conversation starts one task, or two at once, and every conversation's first
    /// call goes by `call_0` as its provider names it. Each call keeps its own output, so each
    /// conversation's record holds the workbook its own call made.
    #[test_case(1 ; "a_task")]
    #[test_case(2 ; "sibling_tasks")]
    fn every_call_of_the_session_tree_keeps_its_own_output(tasks: usize) {
        smol::block_on(async {
            let (session, _raises) = module_session(SHEET_MODULE, Vec::new());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let calls = [FIRST_CALL, SECOND_CALL]
                .into_iter()
                .zip(TASK_PROMPTS)
                .take(tasks)
                .map(|(id, prompt)| task_call(id, prompt))
                .collect();
            responses.send(calling(calls)).unwrap();
            responses.send(text_answer()).unwrap();
            for (prompt, book) in TASK_PROMPTS.into_iter().zip(TASK_BOOKS).take(tasks) {
                let made = serde_json::json!([["create", {"path": book, "sheets": [SHEET]}]]);
                route(
                    &session,
                    prompt,
                    vec![module_calls(FIRST_CALL, made), text_answer()],
                );
            }
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            let conversations = stored_conversations(&stored);
            let calls: Vec<_> = conversations
                .iter()
                .flatten()
                .filter_map(|item| match &item.kind {
                    HistoryItemKind::ToolCall { call_id, .. } => Some(call_id),
                    _ => None,
                })
                .collect();
            let distinct: HashSet<_> = calls.iter().collect();
            assert_eq!(distinct.len(), calls.len(), "{SHARED_ID}: {calls:?}");
            let made: HashMap<_, _> = conversations[0]
                .iter()
                .filter_map(|item| match &item.kind {
                    HistoryItemKind::ToolCall { call_id, input, .. } => {
                        let prompt = input["prompt"].as_str()?;
                        let book = TASK_PROMPTS.iter().position(|asked| *asked == prompt)?;
                        Some((call_id.as_str(), vec![TASK_BOOKS[book].to_owned()]))
                    }
                    _ => None,
                })
                .collect();
            let seen: HashMap<_, _> = stored
                .subagents()
                .iter()
                .map(|task| {
                    let conversation = &stored.subagent_messages()[&task.tool_use_id];
                    (
                        task.parent_tool_use_id.as_deref().unwrap(),
                        books_seen(&stored, conversation),
                    )
                })
                .collect();
            assert_eq!(made.len(), tasks);
            assert_eq!(seen, made, "{OUTPUT_OF_ANOTHER_CALL}");
            assert_eq!(books_seen(&stored, &conversations[0]), Vec::<String>::new());
        });
    }

    fn task_left_open_with_its_output(store: &mut SessionStore) {
        task_left_open(store);
        store
            .session
            .insert_tool_output(FIRST_CALL.into(), ToolOutput::Plain(ANSWER.into()));
    }

    fn task_left_open(store: &mut SessionStore) {
        store.session.set_subagents(vec![StoredSubagent {
            tool_use_id: OPEN_TASK.into(),
            parent_tool_use_id: Some(FIRST_CALL.into()),
            root_tool_use_id: Some(FIRST_CALL.into()),
            name: TASK_DESCRIPTION.into(),
            model: Some(MODEL_SPEC.into()),
            thinking: None,
            fast: false,
            outcome: StoredSubagentOutcome::Unknown,
        }]);
    }

    /// The record holds a task whose outcome its call never settled, and the provider names a
    /// new task call as that call went by. The new call settles its own task's outcome alone.
    #[test_case(task_left_open ; "its_call_stored_no_output")]
    #[test_case(task_left_open_with_its_output ; "its_call_stored_an_output")]
    fn a_task_calls_end_settles_its_own_task_alone(seed: fn(&mut SessionStore)) {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(seed),
                ..TestSession::new(false)
            };
            crate::tools::native::register(&session.registry).unwrap();
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses
                .send(calling(vec![task_call(FIRST_CALL, TASK_PROMPTS[0])]))
                .unwrap();
            responses.send(text_answer()).unwrap();
            route(&session, TASK_PROMPTS[0], vec![text_answer()]);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            let outcomes: HashMap<_, _> = stored
                .subagents()
                .iter()
                .map(|task| (task.tool_use_id == OPEN_TASK, task.outcome))
                .collect();
            assert_eq!(
                outcomes,
                HashMap::from([
                    (true, StoredSubagentOutcome::Unknown),
                    (false, StoredSubagentOutcome::Done),
                ])
            );
        });
    }

    /// The agent writes the budget, then starts a task that edits it, whose provider names its
    /// call as the agent's own went by. Retraced from a record that kept no versions, the agent
    /// counts its own calls alone, so its next turn hears of the task's edit.
    #[test]
    fn a_retraced_conversation_counts_only_its_own_sheet_calls() {
        smol::block_on(async {
            let (session, raises) = module_session(SHEET_MODULE, Vec::new());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let written = serde_json::json!([
                ["create", {"path": BOOK, "sheets": [SHEET]}],
                ["write", {"book": BOOK, "at": format!("{SHEET}!A1"), "grid": BUDGET}],
            ]);
            for response in [
                module_calls(FIRST_CALL, written),
                calling(vec![task_call(SECOND_CALL, TASK_PROMPTS[0])]),
                text_answer(),
                text_answer(),
            ] {
                responses.send(response).unwrap();
            }
            let edited =
                serde_json::json!([["set", {"book": BOOK, "cells": { EDITED_COST: 310 }}]]);
            route(
                &session,
                TASK_PROMPTS[0],
                vec![module_calls(FIRST_CALL, edited), text_answer()],
            );
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            forget_seen_versions(&session.state_dir);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert_eq!(raises.try_recv().ok(), None, "{SHEET_CALL_RAISED}");
            assert_eq!(
                sheet_reminders(&session).last(),
                Some(&vec![vec![EDITED_COST.to_owned(), EDITED_TOTAL.to_owned()]])
            );
        });
    }

    const ECHO_PROMPT: &str = "Call the tool by the id the task went by.";

    const ECHO_TOOL: &str = "echo";

    const NO_RESTART_ADMITTED: &str = "the cut-off task's restart was never admitted";

    const RESTART_UNFINISHED: &str = "the cut-off task's restart never finished";

    const MINTED_ID_KEPT: &str = "a call named as an id the session minted kept that id";

    /// Has the main conversation's provider name a call `id`.
    async fn echo(session: &TestSession, handle: &InteractiveHandle, id: &str) {
        let call = ContentBlock::tool_use(id, ECHO_TOOL, serde_json::json!({}));
        route(
            session,
            ECHO_PROMPT,
            vec![calling(vec![call]), text_answer()],
        );
        handle.queue.prompt(prompt(ECHO_PROMPT)).unwrap();
        wait_for_turn(&handle.event_rx).await;
    }

    /// The ids the main conversation's record keeps for its calls of [`ECHO_TOOL`].
    fn echoed(session: &TestSession) -> Vec<String> {
        let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
        stored
            .messages()
            .iter()
            .filter_map(|item| match &item.kind {
                HistoryItemKind::ToolCall { call_id, name, .. } if name == ECHO_TOOL => {
                    Some(call_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// The agent draws a box and the user relabels it in the editor. The next turn starts with
    /// that change, and the one after with nothing new, whether the session restarts between
    /// turns or its record kept no versions.
    #[test_case(false, false ; "in_one_process")]
    #[test_case(true, false ; "across_restarts")]
    #[test_case(true, true ; "from_a_record_that_kept_no_versions")]
    fn a_turn_starts_with_what_the_user_drew_since_the_agent_did(restart: bool, forget: bool) {
        smol::block_on(async {
            let (session, raises) = module_session(DRAWING_MODULE, Vec::new());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses.send(flow_drawn()).unwrap();
            let mut handle = session.spawn().await;
            for (turn, text) in [PROMPT, SECOND_PROMPT, RETRIED_PROMPT]
                .into_iter()
                .enumerate()
            {
                responses.send(text_answer()).unwrap();
                handle.queue.prompt(prompt(text)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let first = turn == 0;
                if first {
                    relabel_in_editor(&session.project.join(FLOW));
                }
                if restart {
                    shutdown_interactive(handle).await;
                    if forget && first {
                        forget_seen_versions(&session.state_dir);
                    }
                    handle = session.spawn().await;
                }
            }
            shutdown_interactive(handle).await;

            assert_eq!(raises.try_recv().ok(), None, "{DRAWING_CALL_RAISED}");
            assert_eq!(drawing_reminders(&session), [0, 0, 1, 1]);
        });
    }

    /// The agent draws a box, and the user relabels it while the rules ask before the agent reads
    /// the drawing and the session asks as they say: that turn starts with nothing about it.
    /// Once the rules no longer ask, the next turn does.
    #[test]
    fn a_turn_start_skips_a_drawing_the_rules_ask_about() {
        smol::block_on(async {
            let (mut session, raises) = module_session(DRAWING_MODULE, Vec::new());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            for response in [flow_drawn(), text_answer(), text_answer(), text_answer()] {
                responses.send(response).unwrap();
            }
            let ask = PermissionRule {
                tool: ToolKey::native(drawing::NAME),
                scope: Some(FLOW.to_owned()),
                effect: Effect::Ask,
            };
            for (text, rules, mode) in [
                (PROMPT, Vec::new(), PermissionMode::Yolo),
                (SECOND_PROMPT, vec![ask], PermissionMode::Ask),
                (RETRIED_PROMPT, Vec::new(), PermissionMode::Ask),
            ] {
                session.permission_rules = rules;
                let handle = session.spawn().await;
                handle.set_mode(AgentMode::Build, mode).await.unwrap();
                handle.queue.prompt(prompt(text)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                shutdown_interactive(handle).await;
                if text == PROMPT {
                    relabel_in_editor(&session.project.join(FLOW));
                }
            }

            assert_eq!(raises.try_recv().ok(), None, "{DRAWING_CALL_RAISED}");
            assert_eq!(drawing_reminders(&session), [0, 0, 0, 1]);
        });
    }

    /// A user's message continues a failed task under an id the session mints, which the main
    /// conversation's provider then names a call. The call goes by another id.
    #[test]
    fn a_call_named_as_a_continuation_went_by_gets_a_fresh_id() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.tab.task_host = true;
            let handle = session.spawn_session(true).await;
            let tasks = handle.background.as_ref().unwrap();
            let failed = failed_background_child(tasks, FAILED_TASK_ID).await;
            let receipt = request_guide(&handle, &failed.task_id, false)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();
            let TaskGuideState::Continuing { call_id, outcome } = receipt.state else {
                panic!("expected a continuation, got {:?}", receipt.state);
            };
            outcome.recv().await.unwrap().unwrap();
            within(MINTED_ID_KEPT, echo(&session, &handle, &call_id)).await;
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;

            let echoed = echoed(&session);
            assert_eq!(echoed.len(), 1);
            assert_ne!(echoed[0], call_id, "{MINTED_ID_KEPT}");
        });
    }

    /// A reopened session restarts a cut-off task under an id it mints, which the main
    /// conversation's provider then names a call. The call goes by another id.
    #[test]
    fn a_call_named_as_a_restart_went_by_gets_a_fresh_id() {
        smol::block_on(async {
            let session = resumable_cut_off_task();
            let handle = session.spawn_session(true).await;
            within(NO_RESTART_ADMITTED, loop_rested(&handle)).await;
            handle.restored.resume().unwrap();
            let restart = within(NO_RESTART_ADMITTED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::TaskAdmitted(card) = envelope.event
                        && card.task_id == CUT_OFF_TASK
                    {
                        return card.call_id;
                    }
                }
            })
            .await;
            let background = handle.background.as_ref().unwrap();
            within(RESTART_UNFINISHED, async {
                while background.work().active {
                    smol::future::yield_now().await;
                }
            })
            .await;
            within(RESTART_UNFINISHED, loop_rested(&handle)).await;
            while handle.event_rx.try_recv().is_ok() {}
            within(MINTED_ID_KEPT, echo(&session, &handle, &restart)).await;
            background.stop().await.unwrap();
            shutdown_interactive(handle).await;

            let echoed = echoed(&session);
            assert_eq!(echoed.len(), 1);
            assert_ne!(echoed[0], restart, "{MINTED_ID_KEPT}");
        });
    }

    #[cfg(unix)]
    #[test_case(None; "the_tool_runs_without_a_reload")]
    #[test_case(Some(SettingsPath::Request); "a_reloaded_setting_applies_at_the_next_turn")]
    #[test_case(Some(SettingsPath::Shares); "a_setting_published_through_the_shares_applies_at_the_next_turn")]
    fn reloaded_settings_apply_from_the_next_turn(reload: Option<SettingsPath>) {
        const SESSION_TOOL: &str = "session_scoped";
        const SESSION_CALL: &str = "session-call";
        smol::block_on(async {
            let session = TestSession::new(false);
            session
                .registry
                .register(
                    Arc::new(NamedMock::new(SESSION_TOOL, ToolAudience::MAIN)),
                    NamedMock::source(),
                )
                .unwrap();
            let handle = session.spawn().await;
            if let Some(path) = reload {
                let settings = SessionSettings {
                    config: AgentConfig {
                        disabled_tools: vec![SESSION_TOOL.into()],
                        ..session.config()
                    },
                    prompt_profiles: Arc::new(PromptProfileCatalog::default()),
                    mcp: None,
                };
                hand_settings(&handle, path, settings);
            }
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            SESSION_CALL,
                            SESSION_TOOL,
                            serde_json::json!({}),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            responses.send(text_answer()).unwrap();

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let done = tool_done(&handle.event_rx, SESSION_CALL).await;
            assert_eq!(done.is_error, reload.is_some(), "{:?}", done.output);
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
        });
    }

    /// A hub copy written while the session runs reaches it once the library
    /// says it changed: the skill lists, and the next turn builds from the
    /// profile as edited.
    #[test]
    fn a_library_change_reaches_a_running_session() {
        const PROFILE: &str = "review";
        const HUB_PROFILE: &str = "hub:review";
        const LOADED_BODY: &str = "Review as first loaded.";
        const EDITED_BODY: &str = "Review as the hub edited it.";
        const SKILL: &str = "triage";
        const HUB_SKILL: &str = "hub:triage";
        const SKILL_TEXT: &str = "---\ndescription: triage\n---\nTriage it.\n";
        const NOT_LISTED: &str = "the skill written since never listed";
        const STALE_PROFILE: &str = "the next turn built from the profile as first loaded";
        smol::block_on(async {
            let library_dir = TempDir::new().unwrap();
            let hub = library_dir.path().join(HUB_MANAGED_DIR);
            let library = Library {
                roots: LibraryRoots {
                    config: Some(library_dir.path().to_path_buf()),
                    home: None,
                    hub: Some(hub.clone()),
                },
                commands: false,
            };
            let profiles = hub.join(SYSTEM_PROMPTS_DIR);
            fs::create_dir_all(&profiles).unwrap();
            let profile_file = profiles.join(format!("{PROFILE}.{PROFILE_EXTENSION}"));
            fs::write(&profile_file, LOADED_BODY).unwrap();
            let mut session = TestSession::new(false);
            session.profile = library.prompt_profiles(false).get(HUB_PROFILE);
            session
                .registry
                .register(
                    Arc::new(SkillTool::in_project_within(
                        &session.project,
                        library.roots.clone(),
                    )),
                    NamedMock::source(),
                )
                .unwrap();
            let handle = session.spawn().await;
            let listed = |registry: &ToolRegistry| {
                skill::inventory(registry)
                    .iter()
                    .any(|entry| entry.name == HUB_SKILL)
            };
            assert!(!listed(&session.registry));

            let skill_dir = hub.join(HUB_SKILLS_DIR).join(SKILL);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(skill_dir.join(SKILL_FILE), SKILL_TEXT).unwrap();
            fs::write(&profile_file, EDITED_BODY).unwrap();
            let (registry, config) = (Arc::clone(&session.registry), session.config());
            let (shares, mcp) = (handle.shares(), handle.mcp.clone());
            let _listener = library::listen(move |changed| {
                library.reload(
                    changed,
                    LiveSession {
                        registry: &registry,
                        config: &config,
                        shares: &shares,
                        mcp: &mcp,
                    },
                );
            });
            library::notify_library_changed();

            assert!(listed(&session.registry), "{NOT_LISTED}");
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let systems = session.provider.systems.lock().unwrap();
            let system = systems.last().unwrap();
            assert!(
                system.contains(EDITED_BODY) && !system.contains(LOADED_BODY),
                "{STALE_PROFILE}"
            );
        });
    }

    /// A shared collection this machine stops using leaves the very next
    /// request of a session already open, with no compaction between.
    #[test]
    fn a_collection_no_longer_used_here_leaves_the_next_request() {
        const TEAM: &str = "team";
        const TEAM_DESCRIPTION: &str = "Release rules the whole team agreed on";
        const NOT_IN_VIEW: &str = "the first request must carry the collection in its view";
        const STILL_SENT: &str = "the next request still carries the hidden collection";
        smol::block_on(async {
            let session = TestSession::new(false);
            session
                .registry
                .register(Arc::new(MemoryTool), NamedMock::source())
                .unwrap();
            let journal = MemoryJournal::open(&session.state_dir).unwrap();
            let team = Collection::new(TEAM).unwrap();
            let draft = CollectionDraft {
                description: TEAM_DESCRIPTION.to_owned(),
                everywhere: true,
                ..CollectionDraft::default()
            };
            journal
                .collections()
                .create(&team, &draft, CreatedBy::Operator, GENERAL)
                .unwrap();
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;

            journal
                .collections()
                .set_used_here(&team.scope(), false)
                .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let systems = session.provider.systems.lock().unwrap().clone();
            assert!(systems[0].contains(TEAM_DESCRIPTION), "{NOT_IN_VIEW}");
            let tools = session.provider.tools.lock().unwrap().clone();
            let sent = [
                systems.last().unwrap().clone(),
                tools.last().unwrap().to_string(),
            ]
            .into_iter()
            .chain(last_request_texts(&session));
            for text in sent {
                assert!(!text.contains(TEAM_DESCRIPTION), "{STILL_SENT}");
            }
        });
    }

    #[test]
    fn a_compaction_keeps_the_system_override_and_its_notices() {
        const SYSTEM_OVERRIDE: &str = "You answer in haiku.";
        const SYSTEM_APPEND: &str = "Sign every answer.";
        const STALE_NOTICE: &str = "announced before the session took a custom prompt";
        const FRAMING_KEPT: &str = "the refreshed prefix must keep the session's own system prompt";
        const NOTICE_MISSING: &str = "the refresh must withdraw notices the custom prompt replaced";
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.system_override = Some(SYSTEM_OVERRIDE.into());
            session.append_system = Some(SYSTEM_APPEND.into());
            session.history = vec![
                Message::user(PROMPT.into()),
                Message::observation(format!(
                    "{}\n{STALE_NOTICE}",
                    crate::prompt::INSTRUCTIONS_CHANGED_MARKER
                )),
                Message::observation(format!(
                    "{}\n{STALE_NOTICE}",
                    crate::prompt::MEMORY_UPDATED_MARKER
                )),
            ];
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let framed = format!("{SYSTEM_OVERRIDE}\n{SYSTEM_APPEND}");
            let systems = session.provider.systems.lock().unwrap().clone();
            assert_eq!(systems.first(), Some(&framed));
            assert_eq!(systems.last(), Some(&framed), "{FRAMING_KEPT}");
            let last = session.provider.requests.lock().unwrap().last().cloned();
            let texts: Vec<String> = last
                .unwrap()
                .iter()
                .filter_map(Message::first_text_content)
                .map(str::to_owned)
                .collect();
            for notice in [
                crate::prompt::INSTRUCTIONS_CUSTOM_PROMPT,
                crate::prompt::MEMORY_UNAVAILABLE_PROMPT,
            ] {
                assert!(texts.iter().any(|text| text == notice), "{NOTICE_MISSING}");
            }
        });
    }

    #[test]
    fn every_answer_of_the_session_is_held_to_its_output_controls() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            let output = Some(Arc::new(OutputControls {
                schema: Some(json!({"type": "object"})),
                ..OutputControls::default()
            }));
            session.output = output.clone();
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let sent = session.provider.outputs.lock().unwrap().clone();
            assert_eq!(sent, [output.clone(), None, output]);
        });
    }

    #[test]
    fn a_compaction_between_runs_repeats_the_last_request() {
        const CACHE_READ_RATE: f64 = 0.1;
        const NO_CACHED_COMPACTION: &str =
            "the compaction must append its instruction to the last request";
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.pricing = ModelPricing {
                cache_read: CACHE_READ_RATE,
                ..ModelPricing::default()
            };
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let requests = session.provider.requests.lock().unwrap().clone();
            let systems = session.provider.systems.lock().unwrap().clone();
            let tools = session.provider.tools.lock().unwrap().clone();
            let compaction = requests
                .iter()
                .position(|messages| {
                    messages
                        .last()
                        .and_then(Message::first_text_content)
                        .is_some_and(|text| text.contains(crate::agent::CACHED_SUMMARY_TEXT_ONLY))
                })
                .expect(NO_CACHED_COMPACTION);
            let chat = systems[..compaction]
                .iter()
                .rposition(|system| system != crate::prompt::TITLE_SYSTEM)
                .unwrap();
            assert_eq!(systems[compaction], systems[chat]);
            assert_eq!(tools[compaction], tools[chat]);
            let sent = &requests[chat];
            assert_eq!(
                serde_json::to_value(&requests[compaction][..sent.len()]).unwrap(),
                serde_json::to_value(sent).unwrap()
            );
        });
    }

    #[test]
    fn a_compaction_republishes_the_aside_prefix_and_the_context_snapshot() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let aside = handle.aside.as_ref().unwrap().source();
            let context = || {
                handle
                    .context_store()
                    .latest(&ContextKey::Main)
                    .expect(CONTEXT_UNPUBLISHED)
            };
            let (prefix_before, context_before) = (aside.prefix().unwrap(), context());

            handle.queue.compact(None, None).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (prefix_after, context_after) = (aside.prefix().unwrap(), context());
            shutdown_interactive(handle).await;

            assert!(!Arc::ptr_eq(&prefix_before, &prefix_after));
            assert!(!Arc::ptr_eq(&context_before, &context_after));
            assert_eq!(
                context_after.readiness,
                ContextReadiness::PreparedNextRequest
            );
        });
    }

    const ASIDE_FOLLOW_UP: &str = "and where are its tests?";

    const ASIDE_EVENT_MISSING: &str = "the side question's event never arrived";

    const ASIDE_NOT_STARTED: &str = "the side question did not start";

    const ASIDE_UNANSWERED: &str = "the side question was not answered";

    const ASIDE_NEVER_ASKED: &str = "the side question never reached the provider";

    const ASIDE_NEVER_ENDED: &str = "the side question never ended";

    fn ask_aside(
        handle: &InteractiveHandle,
        task_id: Option<&str>,
        prompt: AsidePrompt,
        controller: Option<&Controller>,
    ) -> AsideAdmission {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Aside(AsideRequest::Start {
                    task_id: task_id.map(str::to_owned),
                    prompt,
                    controller: controller.cloned(),
                    reply,
                })
                .into(),
            )
            .unwrap();
        response.try_recv().expect(NO_CONTROL_REPLY).unwrap()
    }

    fn stop_aside(handle: &InteractiveHandle, run_id: u64) -> bool {
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Aside(AsideRequest::Stop { run_id, reply }).into())
            .unwrap();
        response.try_recv().expect(NO_CONTROL_REPLY).unwrap()
    }

    fn aside_started(admission: AsideAdmission) -> (u64, Receiver<AsideReply>) {
        let AsideAdmission::Started { run_id, completion } = admission else {
            panic!("{ASIDE_NOT_STARTED}");
        };
        (run_id, completion)
    }

    /// The next event of run `aside_id` that `wanted` picks, past the session's others.
    async fn aside_event(
        events: &NativeSubscription,
        aside_id: u64,
        wanted: fn(&AsideChange) -> bool,
    ) -> Box<AsideEvent> {
        within(ASIDE_EVENT_MISSING, async {
            loop {
                if let AgentEvent::Aside(event) =
                    events.recv_async().await.expect(EVENTS_CLOSED).event
                    && event.aside_id == aside_id
                    && wanted(&event.change)
                {
                    return event;
                }
            }
        })
        .await
    }

    fn aside_ended(change: &AsideChange) -> bool {
        matches!(change, AsideChange::Ended { .. })
    }

    /// Asks as the session's own front end and waits for the answer.
    async fn answered_aside(
        handle: &InteractiveHandle,
        task_id: Option<&str>,
        prompt: AsidePrompt,
    ) -> Box<AsideEvent> {
        let (run_id, _completion) = aside_started(ask_aside(handle, task_id, prompt, None));
        let ended = aside_event(&handle.event_rx, run_id, aside_ended).await;
        assert!(
            matches!(&ended.change, AsideChange::Ended { end } if end.outcome == AsideOutcome::Answered),
            "{ASIDE_UNANSWERED}"
        );
        ended
    }

    fn last_request(session: &TestSession) -> Vec<Message> {
        session
            .provider
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    }

    /// D7 flipped the runtime's refusal: a spawned session answers side
    /// questions itself, keeping one thread for follow-ups until asked for a
    /// new one.
    #[test]
    fn the_runtime_answers_side_questions_in_retained_threads() {
        const FRESH: &str = "start over: what is the entry point?";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            assert!(
                handle
                    .capabilities()
                    .supports(&UnsupportedControl::AsideThreads)
            );
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;

            let first =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let follow_up =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            let followed_up = last_request(&session);
            let fresh = answered_aside(&handle, None, AsidePrompt::NewThread(FRESH.into())).await;
            let started_fresh = last_request(&session);
            let caught_up =
                answered_aside(&handle, None, AsidePrompt::CatchUp(AsideAsk::catch_up(""))).await;
            let stale_stop = stop_aside(&handle, first.aside_id);
            shutdown_interactive(handle).await;

            assert_eq!(follow_up.thread_id, first.thread_id);
            assert!(mentions(&followed_up, ASIDE_QUESTION) > 0);
            assert!(mentions(&followed_up, PROMPT) > 0);
            assert_ne!(fresh.thread_id, first.thread_id);
            assert_eq!(mentions(&started_fresh, ASIDE_QUESTION), 0);
            assert_eq!(caught_up.thread_id, fresh.thread_id);
            assert!(!stale_stop);
        });
    }

    /// Two controllers share the one side question a session answers at a
    /// time: the second is told the session is busy, may stop the first's
    /// run, and then asks in the same thread. The answer goes out while the
    /// stopped run's request may still be waiting, on a channel it never held.
    #[test]
    fn controllers_racing_for_a_side_question_take_turns() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (_unanswered, stopped_responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(stopped_responses);
            session.started.drain();
            let [first, second] = [CONTROLLER_LABEL, CONTROL_LABEL].map(|label| Controller {
                id: ControllerId::generate(),
                label: label.into(),
            });

            let (stopped_run, stopped) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&first),
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let busy = ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                Some(&second),
            );
            let stopped_by_second = stop_aside(&handle, stopped_run);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            respond.send(text_answer()).unwrap();
            let stopped_reply = within(ASIDE_NEVER_ENDED, stopped.recv_async())
                .await
                .unwrap();
            let (answered_run, answering) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                Some(&second),
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let answer = within(ASIDE_NEVER_ENDED, answering.recv_async())
                .await
                .unwrap();
            let asked_again = last_request(&session);
            let stopped_started = aside_event(&handle.event_rx, stopped_run, |_| true).await;
            let stopped_ended = aside_event(&handle.event_rx, stopped_run, aside_ended).await;
            let answered_ended = aside_event(&handle.event_rx, answered_run, aside_ended).await;
            shutdown_interactive(handle).await;

            assert!(matches!(busy, AsideAdmission::Busy));
            assert!(stopped_by_second);
            assert_eq!(
                AsideEnd::of(&stopped_reply).outcome,
                AsideOutcome::Cancelled
            );
            assert!(matches!(
                &stopped_ended.change,
                AsideChange::Ended { end } if end.outcome == AsideOutcome::Cancelled
            ));
            assert_eq!(
                stopped_started.controller.map(|controller| controller.id),
                Some(first.id)
            );
            assert_eq!(AsideEnd::of(&answer).outcome, AsideOutcome::Answered);
            assert_eq!(
                answered_ended.controller.map(|controller| controller.id),
                Some(second.id)
            );
            assert_eq!(answered_ended.thread_id, stopped_ended.thread_id);
            assert!(mentions(&asked_again, ASIDE_FOLLOW_UP) > 0);
        });
    }

    /// The session's own front end asking while a controller's side question
    /// runs stops that run, and the controller's completion says so.
    #[test_case(false; "question")]
    #[test_case(true; "catch_up")]
    fn the_front_end_asking_stops_a_controllers_side_question(catch_up: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let _unanswered = hold_requests(&session);
            let controller = Controller {
                id: ControllerId::generate(),
                label: CONTROLLER_LABEL.into(),
            };
            let prompt = match catch_up {
                true => AsidePrompt::CatchUp(AsideAsk::catch_up("")),
                false => AsidePrompt::Question(ASIDE_QUESTION.into()),
            };

            let (controlled_run, controlled) =
                aside_started(ask_aside(&handle, None, prompt, Some(&controller)));
            let unanswered_before = controlled.is_empty();
            let (own_run, _own) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                None,
            ));
            let controlled_reply = within(ASIDE_NEVER_ENDED, controlled.recv_async())
                .await
                .unwrap();
            let stale_stop = stop_aside(&handle, controlled_run);
            let own_stop = stop_aside(&handle, own_run);
            shutdown_interactive(handle).await;

            assert!(unanswered_before);
            assert_eq!(
                AsideEnd::of(&controlled_reply).outcome,
                AsideOutcome::Cancelled
            );
            assert!(!stale_stop);
            assert!(own_stop);
        });
    }

    /// A controller's completion carries the run's answer, or how it failed,
    /// and the thread goes on from the exchange only once it was answered.
    #[test_case(true; "answered")]
    #[test_case(false; "failed")]
    fn a_controllers_completion_carries_its_answer_and_the_thread_keeps_it(answers: bool) {
        const ASIDE_FAILURE: &str = "the side question's provider failed";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            if !answers {
                session
                    .provider
                    .errors
                    .lock()
                    .unwrap()
                    .push(AgentError::Config {
                        message: ASIDE_FAILURE.into(),
                    });
            }
            let controller = Controller {
                id: ControllerId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let (_, completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&controller),
            ));
            let (messages, done) = within(ASIDE_NEVER_ENDED, completion.recv_async())
                .await
                .unwrap();
            answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            let followed_up = last_request(&session);
            shutdown_interactive(handle).await;

            match answers {
                true => {
                    assert_eq!(done, Ok(DoneReason::EndTurn));
                    assert_eq!(
                        messages.last().and_then(Message::first_text_content),
                        Some(ANSWER)
                    );
                }
                false => assert!(done.is_err_and(|error| error.contains(ASIDE_FAILURE))),
            }
            assert_eq!(mentions(&followed_up, ASIDE_QUESTION) > 0, answers);
        });
    }

    /// The history it leaves still ends on an answer, the main conversation's.
    #[test]
    fn a_refused_side_question_fails_with_the_reason() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses.send(refused_answer()).unwrap();

            let question = AsidePrompt::Question(ASIDE_QUESTION.into());
            let (_, completion) = aside_started(ask_aside(&handle, None, question, None));
            let (_, done) = within(ASIDE_NEVER_ENDED, completion.recv_async())
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            assert!(done.is_err_and(|error| error.ends_with(REFUSAL_REASON)));
        });
    }

    /// A run with an approval outstanding stops only by its own id, and only
    /// once, and the controller's completion then says it was cancelled.
    #[test]
    fn a_side_run_stops_once_and_only_by_its_own_id() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let asides = handle.aside.clone().unwrap();
            let _held = hold_requests(&session);
            let controller = Controller {
                id: ControllerId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let (run_id, completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&controller),
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            asides.relay().unwrap()(AgentEvent::PermissionRequest(Box::new(
                PermissionRequest::from_legacy(
                    ASIDE_APPROVAL.into(),
                    ToolKey::native(PERMISSION_TOOL),
                    vec![PERMISSION_COMMAND.into()],
                    serde_json::json!({"command": PERMISSION_COMMAND}),
                    Path::new(CWD),
                    false,
                ),
            )));
            let unanswered = completion.is_empty();
            let other_stop = stop_aside(&handle, run_id + 1);
            let own_stop = stop_aside(&handle, run_id);
            let stopped = within(ASIDE_NEVER_ENDED, completion.recv_async())
                .await
                .unwrap();
            let stopped_again = stop_aside(&handle, run_id);
            shutdown_interactive(handle).await;

            assert!(unanswered);
            assert!(!other_stop);
            assert!(own_stop);
            assert_eq!(AsideEnd::of(&stopped).outcome, AsideOutcome::Cancelled);
            assert!(!stopped_again);
        });
    }

    /// What a controller's side question spends counts toward the session's goal and its
    /// engaged autopilot, as spend outside the agent's turns does.
    #[test]
    fn a_controllers_side_question_spends_toward_the_goal_and_autopilot() {
        const COUNTED: &str = "a side question's spend must count toward the goal and autopilot";
        /// USD per million tokens.
        const PRICE: f64 = 3.0;
        const ASIDE_TOKENS: u64 = 2_000;
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.pricing = ModelPricing {
                input: PRICE,
                output: PRICE,
                ..ModelPricing::default()
            };
            let handle = session
                .spawn_with(false, None, Some(autopilot_params()))
                .await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (goal, autopilot) = (handle.goal.clone(), handle.autopilot.clone().unwrap());
            goal.set(GOAL).unwrap();
            autopilot.engage(false, None);
            let (responses, answers) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answers);
            let mut answer = text_answer();
            answer.usage = TokenUsage {
                input: ASIDE_TOKENS,
                output: ASIDE_TOKENS,
                ..TokenUsage::default()
            };
            let (usage, billed) = (
                answer.usage,
                session.model.billed_cost(&answer.usage, false),
            );
            responses.send(answer).unwrap();
            let controller = Controller {
                id: ControllerId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let (run_id, _completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&controller),
            ));
            aside_event(&handle.event_rx, run_id, aside_ended).await;
            shutdown_interactive(handle).await;

            let counted = goal.snapshot().unwrap();
            assert!(billed.is_some_and(|cost| cost > 0.0));
            assert_eq!(
                (
                    counted.usage,
                    counted.cost,
                    autopilot.stored().map(|stored| stored.cost_usd)
                ),
                (usage, billed, billed),
                "{COUNTED}"
            );
        });
    }

    /// A side question on a task reads the task's conversation, in a thread
    /// of its own, as the TUI's does.
    #[test]
    fn a_side_question_on_a_task_reads_its_conversation() {
        const TASK: &str = "survey-task";
        const TASK_PROMPT: &str = "survey the parser";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            {
                let store = handle.store.upgrade().unwrap();
                let store = store.lock().await;
                store
                    .as_ref()
                    .unwrap()
                    .subagent_history
                    .reserve(TASK)
                    .unwrap()
                    .complete(vec![Message::user(TASK_PROMPT.into())]);
            }

            let main =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let task = answered_aside(
                &handle,
                Some(TASK),
                AsidePrompt::Question(ASIDE_QUESTION.into()),
            )
            .await;
            let asked = last_request(&session);
            let unknown = ask_aside(
                &handle,
                Some(OTHER_CONTROL_TASK_ID),
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            );
            shutdown_interactive(handle).await;

            assert_eq!(task.task_id.as_deref(), Some(TASK));
            assert_ne!(task.thread_id, main.thread_id);
            assert!(mentions(&asked, TASK_PROMPT) > 0);
            assert_eq!(mentions(&asked, PROMPT), 0);
            assert!(matches!(
                unknown,
                AsideAdmission::Refused(AsideRefusal::NoConversation)
            ));
        });
    }

    const ONE_TASK_READ: &str = "a side question must read in its own task's conversation alone";
    const UNREAD_TASK: &str = "survey-task";
    const OTHER_UNREAD_TASK: &str = "other-task";
    const UNREAD_TASK_PROMPT: &str = "survey the parser";
    const UNREAD_TASK_DONE: &str = "surveyed";
    const CALLED_OFF_STARTED: &str =
        "a side question called off while it read its conversation must not start";
    const LATER_RUN_STOPPED: &str =
        "a side question called off while it read its conversation must leave the later run";

    /// Stores a session whose conversation launched `UNREAD_TASK` and `OTHER_UNREAD_TASK`,
    /// which it opens without their conversations.
    fn store_unread_tasks(session: &TestSession) {
        let mut stored = StoredSession::new(MODEL_SPEC, &session.project.to_string_lossy());
        stored.id = session_id();
        let mut messages = vec![Message::user(PROMPT.into())];
        for task_id in [UNREAD_TASK, OTHER_UNREAD_TASK] {
            messages.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    task_id,
                    TASK_TOOL_NAME,
                    serde_json::json!({}),
                )],
                ..Default::default()
            });
            messages.push(Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: task_id.into(),
                    content: UNREAD_TASK_DONE.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            });
            stored.set_subagent_history(
                task_id.into(),
                History::new(vec![Message::user(UNREAD_TASK_PROMPT.into())]).into_items(),
                Some(crate::SubagentTaskSpec::default()),
            );
        }
        for item in History::new(messages).into_items() {
            stored.push_message(item);
        }
        stored.save(&session.state_dir).unwrap();
    }

    /// Asks a side question on `task_id` whose admission arrives on the receiver returned.
    fn ask_aside_later(
        handle: &InteractiveHandle,
        task_id: &str,
    ) -> flume::Receiver<Result<AsideAdmission, ControlError>> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Aside(AsideRequest::Start {
                    task_id: Some(task_id.into()),
                    prompt: AsidePrompt::Question(ASIDE_QUESTION.into()),
                    controller: None,
                    reply,
                })
                .into(),
            )
            .unwrap();
        response
    }

    /// A side question on a task the session opened without its conversation reads that
    /// conversation in, and no other task's.
    #[test]
    fn a_side_question_on_an_unread_task_reads_in_its_conversation_alone() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.resume_stored = true;
            store_unread_tasks(&session);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;

            let response = ask_aside_later(&handle, UNREAD_TASK);
            let admission = within(NO_CONTROL_REPLY, response.recv_async()).await;
            let (run_id, _completion) = aside_started(admission.unwrap().unwrap());
            let task = aside_event(&handle.event_rx, run_id, aside_ended).await;
            let asked = last_request(&session);
            let unread = {
                let store = handle.store.upgrade().unwrap();
                let store = store.lock().await;
                let session = &store.as_ref().unwrap().session;
                [UNREAD_TASK, OTHER_UNREAD_TASK].map(|task_id| session.is_deferred_stream(task_id))
            };
            shutdown_interactive(handle).await;

            assert_eq!(task.task_id.as_deref(), Some(UNREAD_TASK));
            assert!(mentions(&asked, UNREAD_TASK_PROMPT) > 0);
            assert_eq!(unread, [false, true], "{ONE_TASK_READ}");
        });
    }

    /// A side question still reading in its task's conversation when another question starts,
    /// or its thread is forgotten, never starts: it would stop what came after it.
    #[test_case(true ; "a_later_question_started")]
    #[test_case(false ; "its_thread_forgotten")]
    fn a_side_question_called_off_while_it_reads_its_conversation_starts_nothing(
        later_question: bool,
    ) {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.resume_stored = true;
            store_unread_tasks(&session);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (_unanswered, held_responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(held_responses);
            let store = handle.store.upgrade().unwrap();

            let reading = store.lock().await;
            let response = ask_aside_later(&handle, UNREAD_TASK);
            let later = if later_question {
                let admission = ask_aside(
                    &handle,
                    None,
                    AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                    None,
                );
                Some(aside_started(admission))
            } else {
                forget_aside(&handle, Some(UNREAD_TASK), false);
                None
            };
            drop(reading);
            let admission = within(NO_CONTROL_REPLY, response.recv_async()).await;
            let later_live = later.map(|(run_id, _completion)| stop_aside(&handle, run_id));
            drop(store);
            shutdown_interactive(handle).await;

            assert!(
                matches!(admission.unwrap().unwrap(), AsideAdmission::Busy),
                "{CALLED_OFF_STARTED}"
            );
            assert_eq!(
                later_live,
                later_question.then_some(true),
                "{LATER_RUN_STOPPED}"
            );
        });
    }

    const ASIDE_HEADER: &str = "/explain the parser";

    const ASIDE_IMAGE: &str = "aW1hZ2U=";

    const ASIDE_FORM: &str = "Which parser should the rewrite keep?";

    const ASIDE_LATE: &str = "a stopped run's late text";

    const ASIDE_LIVE: &str = "the live run's text";

    const ASIDE_APPROVAL: &str = "aside-approval";

    fn forget_aside(handle: &InteractiveHandle, task_id: Option<&str>, clarifying: bool) -> bool {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Aside(AsideRequest::Forget {
                    task_id: task_id.map(str::to_owned),
                    clarifying,
                    reply,
                })
                .into(),
            )
            .unwrap();
        response.try_recv().expect(NO_CONTROL_REPLY).unwrap()
    }

    /// Every side question event of both kinds, and the session's spend and
    /// approvals beside them, through the end of run `aside_id`.
    async fn aside_events_through(events: &NativeSubscription, aside_id: u64) -> Vec<AgentEvent> {
        within(ASIDE_EVENT_MISSING, async {
            let mut seen = Vec::new();
            loop {
                let event = events.recv_async().await.expect(EVENTS_CLOSED).event;
                let ended = matches!(
                    &event,
                    AgentEvent::Aside(aside) if aside.aside_id == aside_id && aside_ended(&aside.change)
                );
                if matches!(
                    event,
                    AgentEvent::Aside(_)
                        | AgentEvent::AsideStep(_)
                        | AgentEvent::ModelUsage { .. }
                        | AgentEvent::PermissionRequest(_)
                        | AgentEvent::PermissionRequestResolved { .. }
                ) {
                    seen.push(event);
                }
                if ended {
                    return seen;
                }
            }
        })
        .await
    }

    fn steps_of(events: &[AgentEvent], aside_id: u64) -> Vec<&AsideStep> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::AsideStep(step) if step.aside_id == aside_id => Some(step),
                _ => None,
            })
            .collect()
    }

    fn started_of(events: &[AgentEvent], aside_id: u64) -> &AsideEvent {
        events
            .iter()
            .find_map(|event| match event {
                AgentEvent::Aside(aside)
                    if aside.aside_id == aside_id
                        && matches!(aside.change, AsideChange::Started { .. }) =>
                {
                    Some(&**aside)
                }
                _ => None,
            })
            .expect(ASIDE_EVENT_MISSING)
    }

    fn opened_of(events: &[AgentEvent], aside_id: u64) -> (ConversationMark, String, bool) {
        steps_of(events, aside_id)
            .into_iter()
            .find_map(|step| match &step.step {
                AsideStepKind::Opened {
                    mark,
                    model,
                    rebased,
                } => Some((*mark, model.clone(), *rebased)),
                _ => None,
            })
            .expect(ASIDE_EVENT_MISSING)
    }

    async fn spawn_after_a_turn(session: &TestSession) -> InteractiveHandle {
        let handle = session.spawn().await;
        handle.queue.prompt(prompt(PROMPT)).unwrap();
        within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
        handle
    }

    /// The window's header and what goes to the model differ once a custom
    /// command expands, and what the composer attached goes out with it.
    #[test]
    fn a_side_question_asks_apart_from_its_header_with_its_attachments() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let ask = AsideAsk {
                header: ASIDE_HEADER.into(),
                question: AsideQuestion {
                    images: vec![ImageSource::new(
                        ImageMediaType::Png,
                        Arc::from(ASIDE_IMAGE),
                    )],
                    ..AsideQuestion::text(ASIDE_QUESTION)
                },
            };
            let (run_id, _completion) =
                aside_started(ask_aside(&handle, None, AsidePrompt::Question(ask), None));
            let events = aside_events_through(&handle.event_rx, run_id).await;
            let asked = last_request(&session);
            shutdown_interactive(handle).await;

            assert!(matches!(
                &started_of(&events, run_id).change,
                AsideChange::Started { question } if question == ASIDE_HEADER
            ));
            assert!(mentions(&asked, ASIDE_QUESTION) > 0);
            assert_eq!(mentions(&asked, ASIDE_HEADER), 0);
            assert!(
                asked
                    .iter()
                    .flat_map(|message| &message.content)
                    .any(|block| matches!(block, ContentBlock::Image { .. }))
            );
        });
    }

    /// A question about the waiting form asks in a thread of its own, with
    /// the form, from the session's own front end or from a native client
    /// that mirrors the form across a link (R-V1AMEND: a controller's was
    /// refused before).
    #[test_case(false ; "from_the_front_end")]
    #[test_case(true ; "from_a_native_client")]
    fn a_clarification_asks_in_a_thread_of_its_own(remote: bool) {
        const CLARIFY: &str = "what does the second option change?";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let controller = remote.then(|| Controller {
                id: ControllerId::generate(),
                label: CONTROLLER_LABEL.into(),
            });

            let main =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let clarify = AsidePrompt::Clarify {
                ask: CLARIFY.into(),
                context: ASIDE_FORM.into(),
            };
            let (run_id, _completion) =
                aside_started(ask_aside(&handle, None, clarify, controller.as_ref()));
            let events = aside_events_through(&handle.event_rx, run_id).await;
            let clarified = last_request(&session);
            let back =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            shutdown_interactive(handle).await;

            let started = started_of(&events, run_id);
            assert_eq!(started.controller, controller);
            assert!(started.clarifying);
            assert_ne!(started.thread_id, main.thread_id);
            assert!(steps_of(&events, run_id).iter().all(|step| step.clarifying));
            assert!(mentions(&clarified, ASIDE_FORM) > 0);
            assert!(mentions(&clarified, CLARIFY) > 0);
            assert!(!back.clarifying);
            assert_eq!(back.thread_id, main.thread_id);
        });
    }

    const SUGGEST_KEEP: &str = "Keep";

    const SUGGEST_DROP: &str = "Drop";

    const SUGGESTED: &str =
        "```json\n{\"answers\": [{\"question\": 1, \"pick\": [\"Keep\"]}]}\n```";

    /// A suggestion's reply that misses the form's schema is asked for once
    /// more in the same thread, and a second miss ends answered without one.
    #[test_case(&[SUGGESTED] => (1, true) ; "a_reply_that_matches")]
    #[test_case(&[ANSWER, SUGGESTED] => (2, true) ; "a_repaired_reply")]
    #[test_case(&[ANSWER, ANSWER] => (2, false) ; "two_replies_that_miss")]
    fn a_suggestion_is_repaired_once(replies: &[&str]) -> (usize, bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let (responses, rx) = flume::unbounded();
            for reply in replies {
                let mut response = text_answer();
                response.message.content = vec![ContentBlock::Text {
                    text: (*reply).into(),
                }];
                responses.send(response).unwrap();
            }
            *session.provider.responses.lock().unwrap() = Some(rx);
            let asked_before = session.provider.requests.lock().unwrap().len();
            let suggest = AsidePrompt::Suggest {
                context: ASIDE_FORM.into(),
                form: SuggestForm {
                    questions: vec![SuggestQuestion {
                        labels: vec![SUGGEST_KEEP.into(), SUGGEST_DROP.into()],
                        ..SuggestQuestion::default()
                    }],
                },
            };
            let ended = answered_aside(&handle, None, suggest).await;
            let asked = session.provider.requests.lock().unwrap().len() - asked_before;
            shutdown_interactive(handle).await;

            let AsideChange::Ended { end } = &ended.change else {
                panic!("{ASIDE_UNANSWERED}");
            };
            assert!(ended.clarifying);
            (asked, end.suggestion.is_some())
        })
    }

    #[test]
    fn a_refused_side_question_says_why() {
        const UNREADABLE_TASK: &str = "unreadable-task";
        const SILENT_TASK: &str = "silent-task";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let mut duplicated = expand_message(&Message::user(PROMPT.into()), None);
            duplicated.extend(duplicated.first().cloned());
            let silent = expand_message(
                &Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: ANSWER.into(),
                    }],
                    ..Default::default()
                },
                None,
            );
            let _mirrors =
                [(UNREADABLE_TASK, duplicated), (SILENT_TASK, silent)].map(|(task_id, items)| {
                    handle
                        .context_store()
                        .publisher(ContextKey::task(task_id))
                        .track_history(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(items))))
                });

            let unreadable = ask_aside(
                &handle,
                Some(UNREADABLE_TASK),
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            );
            let silent = ask_aside(
                &handle,
                Some(SILENT_TASK),
                AsidePrompt::CatchUp(AsideAsk::catch_up("")),
                None,
            );
            shutdown_interactive(handle).await;

            assert!(matches!(
                unreadable,
                AsideAdmission::Refused(AsideRefusal::Unreadable(_))
            ));
            assert!(matches!(
                silent,
                AsideAdmission::Refused(AsideRefusal::NothingToCatchUp)
            ));
        });
    }

    /// The front end draws a thread's fork from where it opened, and redraws
    /// it once the conversation moved on and the thread caught up.
    #[test]
    fn a_side_run_says_where_its_thread_forks() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let ask = |question: &str| {
                ask_aside(&handle, None, AsidePrompt::Question(question.into()), None)
            };

            let (first, _first) = aside_started(ask(ASIDE_QUESTION));
            let first_events = aside_events_through(&handle.event_rx, first).await;
            let (kept, _kept) = aside_started(ask(ASIDE_FOLLOW_UP));
            let kept_events = aside_events_through(&handle.event_rx, kept).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (moved, _moved) = aside_started(ask(ASIDE_FOLLOW_UP));
            let moved_events = aside_events_through(&handle.event_rx, moved).await;
            let model = session.provider.models().pop().unwrap();
            shutdown_interactive(handle).await;

            let (first_mark, first_model, first_rebased) = opened_of(&first_events, first);
            let (kept_mark, _, kept_rebased) = opened_of(&kept_events, kept);
            let (moved_mark, _, moved_rebased) = opened_of(&moved_events, moved);
            assert_eq!(first_model, model);
            assert!(!first_rebased);
            assert!(!kept_rebased);
            assert_eq!(kept_mark, first_mark);
            assert!(moved_rebased);
            assert_ne!(moved_mark, first_mark);
            assert_eq!(
                started_of(&moved_events, moved).thread_id,
                started_of(&first_events, first).thread_id
            );
        });
    }

    /// Only the run answering draws its steps, and what it spends is shown
    /// beside the answer but billed once, by the session's spend event.
    #[test]
    fn only_the_live_side_run_draws_its_steps_and_its_spend_is_billed_once() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let asides = handle.aside.clone().unwrap();
            let _held = hold_requests(&session);

            let (stopped, _stopped) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let late = asides.relay().unwrap();
            late(AgentEvent::TextDelta {
                text: ASIDE_LIVE.into(),
            });
            assert!(stop_aside(&handle, stopped));
            late(AgentEvent::TextDelta {
                text: ASIDE_LATE.into(),
            });
            *session.provider.responses.lock().unwrap() = None;
            let (answered, _answered) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                None,
            ));
            let events = aside_events_through(&handle.event_rx, answered).await;
            shutdown_interactive(handle).await;

            let drawn = |aside_id| -> Vec<String> {
                steps_of(&events, aside_id)
                    .into_iter()
                    .filter_map(|step| match &step.step {
                        AsideStepKind::Event(event) => match &**event {
                            AgentEvent::TextDelta { text } => Some(text.clone()),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect()
            };
            let updates: Vec<&AsideChange> = events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Aside(aside) if aside.aside_id == stopped => Some(&aside.change),
                    _ => None,
                })
                .filter(|change| matches!(change, AsideChange::Update { .. }))
                .collect();
            assert_eq!(drawn(stopped), [ASIDE_LIVE]);
            assert_eq!(updates.len(), 1);
            let spent = steps_of(&events, answered)
                .into_iter()
                .filter(|step| matches!(step.step, AsideStepKind::Spent { .. }))
                .count();
            let billed = events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        AgentEvent::ModelUsage {
                            purpose: LedgerPurpose::Btw,
                            ..
                        }
                    )
                })
                .count();
            assert_eq!(spent, 1);
            assert_eq!(billed, 1);
            for event in events
                .iter()
                .filter(|event| matches!(event, AgentEvent::AsideStep(_)))
            {
                assert!(turn_usage(event, CWD).is_none());
                assert!(serde_json::to_value(event).is_err());
            }
        });
    }

    /// Stopping a run takes the approvals it asked for off every client at
    /// once, before its end goes out, and once.
    #[test]
    fn stopping_a_side_run_withdraws_its_approvals_at_once() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let asides = handle.aside.clone().unwrap();
            let _held = hold_requests(&session);

            let (stopped, _completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            asides.relay().unwrap()(AgentEvent::PermissionRequest(Box::new(
                PermissionRequest::from_legacy(
                    ASIDE_APPROVAL.into(),
                    ToolKey::native(PERMISSION_TOOL),
                    vec![PERMISSION_COMMAND.into()],
                    serde_json::json!({"command": PERMISSION_COMMAND}),
                    Path::new(CWD),
                    false,
                ),
            )));
            assert!(stop_aside(&handle, stopped));
            let events = aside_events_through(&handle.event_rx, stopped).await;
            shutdown_interactive(handle).await;

            let resolved = |event: &AgentEvent| {
                matches!(
                    event,
                    AgentEvent::PermissionRequestResolved { request_id, by: None, .. }
                        if request_id == ASIDE_APPROVAL
                )
            };
            let bare = events.iter().filter(|event| resolved(event)).count();
            let native: Vec<&AsideStep> = steps_of(&events, stopped)
                .into_iter()
                .filter(|step| matches!(&step.step, AsideStepKind::Event(event) if resolved(event)))
                .collect();
            assert_eq!(bare, 1);
            assert_eq!(native.len(), 1);
            let withdrawn = events.iter().position(resolved);
            let ended = events.iter().position(|event| {
                matches!(event, AgentEvent::Aside(aside) if aside.aside_id == stopped && aside_ended(&aside.change))
            });
            assert!(withdrawn < ended);
            assert!(steps_of(&events, stopped).iter().any(|step| matches!(
                &step.step,
                AsideStepKind::Event(event) if matches!(
                    &**event,
                    AgentEvent::PermissionRequest(request) if request.id == ASIDE_APPROVAL
                )
            )));
        });
    }

    /// Forgetting a thread stops its run, and the next question starts a
    /// thread that never saw the earlier exchanges.
    #[test]
    fn forgetting_a_side_thread_stops_it_and_starts_afresh() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = spawn_after_a_turn(&session).await;

            let first =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let no_clarification = forget_aside(&handle, None, true);
            let forgot = forget_aside(&handle, None, false);
            let again =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            let asked_again = last_request(&session);
            let _held = hold_requests(&session);
            let (_, live) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let forgot_live = forget_aside(&handle, None, false);
            let stopped = within(ASIDE_NEVER_ENDED, live.recv_async()).await.unwrap();
            let forgot_twice = forget_aside(&handle, None, false);
            shutdown_interactive(handle).await;

            assert!(!no_clarification);
            assert!(forgot);
            assert_ne!(again.thread_id, first.thread_id);
            assert_eq!(mentions(&asked_again, ASIDE_QUESTION), 0);
            assert!(forgot_live);
            assert_eq!(AsideEnd::of(&stopped).outcome, AsideOutcome::Cancelled);
            assert!(!forgot_twice);
        });
    }

    #[cfg(unix)]
    const FORK_PLAN: &str = "1. Rename foo to bar";

    const FORK_LIKE_THE_TUI: &str = "a runtime fork starts as a TUI fork does";

    const RESTORE_BUSY: &str =
        "a revert, unrevert or rewind sent during a run is refused at once, never applied after it";

    /// A tab's fork keeps its history's item ids, as the tab's own fork did. Any other
    /// session's fork takes fresh ones.
    #[test_case(true => true ; "a_tab")]
    #[test_case(false => false ; "a_session_without_a_tab")]
    fn a_tab_fork_keeps_its_item_ids(handed: bool) -> bool {
        smol::block_on(async {
            let session = TestSession {
                handed,
                ..TestSession::new(false)
            };
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;

            let forked = fork_now(&handle, None).await.unwrap();
            let source = handle.shares.history.load().messages.clone();
            shutdown_interactive(handle).await;

            let ids = |items: &[HistoryItem]| items.iter().map(|item| item.id).collect::<Vec<_>>();
            assert!(!source.is_empty());
            ids(forked.session.messages()) == ids(&source)
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_runtime_fork_keeps_the_mode_and_profile_and_copies_the_plan() {
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let session = TestSession::new(false);
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            let handle = session.spawn().await;
            let ModeSelected { mode: planned, .. } =
                command(&handle, |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                })
                .await
                .unwrap();
            let AgentMode::Plan(plan) = planned else {
                panic!("{FORK_LIKE_THE_TUI}");
            };
            PlanFile::new(plan.clone())
                .unwrap()
                .write(FORK_PLAN)
                .unwrap();

            let forked = fork_now(&handle, None).await.unwrap();
            shutdown_interactive(handle).await;

            let meta = &forked.session.meta;
            assert_eq!(meta.mode, Some(StoredMode::Plan), "{FORK_LIKE_THE_TUI}");
            assert_eq!(
                meta.system_prompt_profile.as_deref(),
                Some(BUILTIN_PROFILE_NAME),
                "{FORK_LIKE_THE_TUI}"
            );
            let copy = PathBuf::from(meta.plan_path.as_deref().unwrap());
            assert_ne!(copy, plan, "{FORK_LIKE_THE_TUI}");
            assert_eq!(
                PlanFile::new(copy).unwrap().read().unwrap(),
                FORK_PLAN,
                "{FORK_LIKE_THE_TUI}"
            );
            assert!(forked.warning.is_none(), "{:?}", forked.warning);
        });
    }

    #[test]
    fn a_fork_during_a_run_leaves_it_behind_and_drafts_its_prompt() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            let forked = fork_now(&handle, None).await.unwrap();
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let draft = forked.draft.as_ref().map(|draft| draft.text.as_str());
            assert_eq!(draft, Some(SECOND_PROMPT), "{FORK_LIKE_THE_TUI}");
            assert_eq!(
                forked.session.meta.input_draft.as_deref(),
                Some(SECOND_PROMPT),
                "{FORK_LIKE_THE_TUI}"
            );
            let prompts: Vec<_> = forked
                .session
                .messages()
                .iter()
                .filter_map(|item| match &item.kind {
                    HistoryItemKind::User { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .filter(|text| [PROMPT, SECOND_PROMPT].contains(text))
                .collect();
            assert_eq!(prompts, [PROMPT], "{FORK_LIKE_THE_TUI}");
        });
    }

    #[test]
    fn a_fork_while_a_cancel_drains_is_refused() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let run = handle.cancels.arm(handle.cancels.min_run_id());
            handle.cancels.cancel(CancelTarget::Current);

            let refused = fork_now(&handle, None).await;
            drop(run);
            let forked = fork_now(&handle, None).await;
            shutdown_interactive(handle).await;

            assert!(
                matches!(&refused, Err(ControlError::Failed(error)) if error == FORK_WHILE_CANCELLING),
                "{FORK_LIKE_THE_TUI}: {:?}",
                refused.map(|forked| forked.session.title)
            );
            assert!(forked.is_ok(), "{FORK_LIKE_THE_TUI}");
        });
    }

    /// A fork stores what the session queued first, so a save that fails fails the fork.
    #[test]
    fn a_fork_over_a_failed_save_of_its_session_fails() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            handle
                .writer
                .upgrade()
                .unwrap()
                .fail_next_save_sync(StorageError::Io(io::Error::other(EVENT_WRITE_FAILED)).into());

            let forked = fork_now(&handle, None).await;
            shutdown_interactive(handle).await;

            assert!(
                matches!(&forked, Err(ControlError::Failed(error)) if error.contains(EVENT_WRITE_FAILED)),
                "{:?}",
                forked.map(|fork| fork.session.id)
            );
        });
    }

    #[test]
    fn a_restore_during_a_run_is_refused_as_busy() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            let message = MessageId::generate();
            handle
                .queue
                .prompt(AgentInput {
                    message_id: Some(message),
                    ..prompt(PROMPT)
                })
                .unwrap();
            session.started.recv_async().await.unwrap();

            let rewound = within(
                RESTORE_BUSY,
                command(&handle, |reply| SessionCommand::Rewind {
                    message: None,
                    reply,
                }),
            )
            .await;
            let reverted = within(
                RESTORE_BUSY,
                command(&handle, |reply| SessionCommand::Revert {
                    at: ItemId::generate().into(),
                    mode: RestoreMode::Conversation,
                    reply,
                }),
            )
            .await;
            let unreverted = within(
                RESTORE_BUSY,
                command(&handle, |reply| SessionCommand::Unrevert { reply }),
            )
            .await;
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            for outcome in [rewound, reverted, unreverted]
                .map(|restored| restored.map(|restored| restored.outcome))
            {
                assert!(
                    matches!(outcome, Ok(RestoreOutcome::Refused(RestoreRefusal::Busy))),
                    "{RESTORE_BUSY}: {outcome:?}"
                );
            }
            let saved = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                last_prompt(saved.messages()),
                Some(message),
                "{RESTORE_BUSY}"
            );
        });
    }

    const RESTORE_BESIDE_WORK: &str =
        "a restore while a session sharing the workspace works is refused as busy, never applied";

    const SIBLINGS_LET_GO_EARLY: &str =
        "a restore holds its workspace siblings still until its conversation is stored";

    #[derive(Clone, Copy)]
    enum RestoreKind {
        Rewind,
        Revert,
        Unrevert,
    }

    async fn restore_now(
        handle: &InteractiveHandle,
        kind: RestoreKind,
        item_id: ItemId,
    ) -> Result<RestoreOutcome, ControlError> {
        within(
            NO_CONTROL_REPLY,
            command(handle, |reply| match kind {
                RestoreKind::Rewind => SessionCommand::Rewind {
                    message: None,
                    reply,
                },
                RestoreKind::Revert => SessionCommand::Revert {
                    at: item_id.into(),
                    mode: RestoreMode::Conversation,
                    reply,
                },
                RestoreKind::Unrevert => SessionCommand::Unrevert { reply },
            }),
        )
        .await
        .map(|restored| restored.outcome)
    }

    /// The host of a session whose workspace sibling works.
    struct SiblingWorks;

    impl RestoreGuard for SiblingWorks {
        fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>> {
            Box::pin(async { None })
        }
    }

    /// The host of a session whose workspace siblings are quiet. Each hold notes, as it lets
    /// go, the last prompt of the conversation stored then.
    struct SiblingsQuiet {
        state_dir: StateDir,
        stored_at_release: Arc<StdMutex<Vec<Option<MessageId>>>>,
    }

    struct NotesStoredAtRelease {
        state_dir: StateDir,
        stored_at_release: Arc<StdMutex<Vec<Option<MessageId>>>>,
    }

    impl Drop for NotesStoredAtRelease {
        fn drop(&mut self) {
            self.stored_at_release
                .lock()
                .unwrap()
                .push(stored_last_prompt(&self.state_dir));
        }
    }

    /// The item that holds the stored prompt `message`.
    fn stored_prompt_item(state_dir: &StateDir, message: MessageId) -> ItemId {
        let saved = crate::load_stored_session(session_id(), state_dir).unwrap();
        saved
            .messages()
            .iter()
            .find(|item| {
                item.group_id == message && matches!(item.kind, HistoryItemKind::User { .. })
            })
            .unwrap()
            .id
    }

    /// The last prompt of the conversation stored as a resume would restore it.
    fn stored_last_prompt(state_dir: &StateDir) -> Option<MessageId> {
        let saved = crate::load_stored_session(session_id(), state_dir).unwrap();
        let head = resolve_history_head(
            saved.messages(),
            saved.meta.history_head,
            saved.meta.pending_revert.is_some(),
        );
        last_prompt(&active_history_items(saved.messages(), head).unwrap())
    }

    impl RestoreGuard for SiblingsQuiet {
        fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>> {
            Box::pin(async {
                Some(Box::new(NotesStoredAtRelease {
                    state_dir: self.state_dir.clone(),
                    stored_at_release: Arc::clone(&self.stored_at_release),
                }) as SiblingHold)
            })
        }
    }

    /// A session after a turn on the prompt it hands back the ID of.
    async fn spawn_after_a_prompt(session: &TestSession) -> (InteractiveHandle, MessageId) {
        let handle = session.spawn().await;
        let message = MessageId::generate();
        handle
            .queue
            .prompt(AgentInput {
                message_id: Some(message),
                ..prompt(PROMPT)
            })
            .unwrap();
        within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
        (handle, message)
    }

    #[test_case(RestoreKind::Rewind; "rewind")]
    #[test_case(RestoreKind::Revert; "revert")]
    #[test_case(RestoreKind::Unrevert; "unrevert")]
    fn a_restore_while_a_workspace_sibling_works_is_refused_as_busy(kind: RestoreKind) {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.tab.restore_guard = Some(Arc::new(SiblingWorks));
            let (handle, message) = spawn_after_a_prompt(&session).await;
            let item = stored_prompt_item(&session.state_dir, message);

            let outcome = restore_now(&handle, kind, item).await;
            shutdown_interactive(handle).await;

            assert!(
                matches!(outcome, Ok(RestoreOutcome::Refused(RestoreRefusal::Busy))),
                "{RESTORE_BESIDE_WORK}: {outcome:?}"
            );
            assert_eq!(
                stored_last_prompt(&session.state_dir),
                Some(message),
                "{RESTORE_BESIDE_WORK}"
            );
        });
    }

    /// A revert or unrevert whose save fails leaves its readers where the record still stands.
    #[test_case(RestoreKind::Revert, false ; "a_failed_revert_leaves_none_pending")]
    #[test_case(RestoreKind::Unrevert, true ; "a_failed_unrevert_keeps_the_revert_pending")]
    fn a_restore_whose_save_fails_leaves_the_pending_revert_as_stored(
        kind: RestoreKind,
        pending_before: bool,
    ) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (handle, message) = spawn_after_a_prompt(&session).await;
            let item = stored_prompt_item(&session.state_dir, message);
            if pending_before {
                restore_now(&handle, RestoreKind::Revert, item)
                    .await
                    .unwrap();
            }
            handle
                .writer
                .upgrade()
                .unwrap()
                .fail_next_save_sync(StorageError::Io(io::Error::other(EVENT_WRITE_FAILED)).into());

            let outcome = restore_now(&handle, kind, item).await;
            let pending = handle.revert_pending().get();
            shutdown_interactive(handle).await;

            assert!(
                matches!(&outcome, Err(ControlError::Rewind(RewindError::Save(_)))),
                "{outcome:?}"
            );
            assert_eq!(pending, pending_before);
        });
    }

    #[test_case(RestoreKind::Rewind; "rewind")]
    #[test_case(RestoreKind::Revert; "revert")]
    fn a_restore_holds_its_workspace_siblings_until_it_is_stored(kind: RestoreKind) {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            let stored_at_release = Arc::default();
            session.tab.restore_guard = Some(Arc::new(SiblingsQuiet {
                state_dir: session.state_dir.clone(),
                stored_at_release: Arc::clone(&stored_at_release),
            }));
            let (handle, message) = spawn_after_a_prompt(&session).await;
            let item = stored_prompt_item(&session.state_dir, message);

            let outcome = restore_now(&handle, kind, item).await;
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    outcome,
                    Ok(RestoreOutcome::Rewound(_) | RestoreOutcome::Applied)
                ),
                "{SIBLINGS_LET_GO_EARLY}: {outcome:?}"
            );
            assert_eq!(
                *stored_at_release.lock().unwrap(),
                [None],
                "{SIBLINGS_LET_GO_EARLY}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_selected_mode_keeps_one_plan_across_switches() {
        const LOCAL_PLAN: &str = "a local session plans in a file";
        const PLAN_KEPT: &str = "a return to plan mode revises the same plan";
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let session = TestSession::new(false);
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            let handle = session.spawn().await;
            let select = |mode| {
                let selecting = command(&handle, move |reply| SessionCommand::SetMode {
                    mode,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                });
                async move { selecting.await.map(|selected| selected.mode) }
            };

            let planned = select(StoredMode::Plan).await.unwrap();
            let AgentMode::Plan(plan) = &planned else {
                panic!("{LOCAL_PLAN}");
            };
            assert!(plan.starts_with(handle.state_dir.persistent_path()));
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            assert_eq!(select(StoredMode::Build).await.unwrap(), AgentMode::Build);

            assert_eq!(
                select(StoredMode::Plan).await.unwrap(),
                planned,
                "{PLAN_KEPT}"
            );
            assert!(
                session.provider.requests.lock().unwrap()[0]
                    .iter()
                    .filter_map(Message::first_text_content)
                    .any(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
            );
            shutdown_interactive(handle).await;
        });
    }

    /// A tab opens on no plan when the local file its record names is gone, so a run nobody
    /// prompted before the tab names one plans in none.
    #[test_case(true, true; "bound_and_kept")]
    #[test_case(true, false; "bound_and_gone")]
    #[test_case(false, true; "by_path_and_kept")]
    #[test_case(false, false; "by_path_and_gone")]
    fn a_run_nobody_prompted_plans_in_the_plan_the_tab_opened_on(bound: bool, kept: bool) {
        const OPENED_ON: &str = "a run nobody prompted must plan in the plan the tab opened on";
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join(PLAN_FILE_NAME);
        if kept {
            std::fs::write(&path, PROMPT).unwrap();
        }
        let mut store = store_in(&tmp);
        let named = path.to_string_lossy().into_owned();
        let meta = &mut store.session.meta;
        if bound {
            meta.plan_target = Some(StoredPlanTarget::LocalPath { path: named });
        } else {
            meta.plan_path = Some(named);
        }
        let route = InteractiveModeRoute {
            policy: AdoptionPolicy::Deferred,
            ..InteractiveModeRoute::default()
        };

        let plan = smol::block_on(unprompted_plan(&route, &Mutex::new(Some(store))));

        assert_eq!(plan, kept.then_some(PlanTarget::Local(path)), "{OPENED_ON}");
    }

    /// The record carries the plan a selection picked before any run takes it, so a return to
    /// plan mode before the first run revises that plan.
    #[cfg(unix)]
    #[test]
    fn a_plan_picked_before_any_run_is_the_sessions_plan() {
        const PLAN_KEPT: &str = "a return to plan mode before any run revises the same plan";
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let session = TestSession::new(false);
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            let handle = session.spawn().await;
            let select = |mode| {
                let selecting = command(&handle, move |reply| SessionCommand::SetMode {
                    mode,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                });
                async move { selecting.await.map(|selected| selected.mode) }
            };

            let planned = select(StoredMode::Plan).await.unwrap();
            assert_eq!(select(StoredMode::Build).await.unwrap(), AgentMode::Build);

            assert_eq!(
                select(StoredMode::Plan).await.unwrap(),
                planned,
                "{PLAN_KEPT}"
            );
            shutdown_interactive(handle).await;
        });
    }

    /// A mode selection calls off the runs owed since, a goal's check-in or wait and a plan's
    /// implement run, which each hold only while the epoch they were owed under stands, unless
    /// the session defers selections as a tab does. The selection leaves the plan in force, so
    /// it changes the mode either way.
    #[test_case(AdoptionPolicy::Immediate, true; "immediate_calls_them_off")]
    #[test_case(AdoptionPolicy::Deferred, false; "deferred_keeps_them")]
    fn a_mode_selection_calls_off_owed_runs_as_the_session_adopts(
        policy: AdoptionPolicy,
        calls_off: bool,
    ) {
        const OWED_RUNS: &str = "a mode selection calls off the owed runs as its policy says";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                mode_adoption: policy,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            handle
                .shares()
                .execution_mode
                .store(Arc::new(AgentMode::Plan(
                    Path::new(PLAN_FILE).to_path_buf(),
                )));
            let owed_under = handle.cancels.epoch();

            command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Build,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .unwrap();
            let called_off = handle.cancels.epoch() != owed_under;
            shutdown_interactive(handle).await;

            assert_eq!(called_off, calls_off, "{OWED_RUNS}");
        });
    }

    /// A tab keeps the check-in its goal owes through a mode selection, and checks in on the
    /// mode in force rather than the one selected.
    #[cfg(unix)]
    #[test]
    fn a_selection_on_a_tab_keeps_the_owed_checkin_in_the_mode_in_force() {
        const CHECKIN_KEPT: &str = "a selection on a tab must keep the check-in its goal owes";
        const IN_FORCE: &str = "a tab checks in on the mode in force, not the one selected";
        const CHILD: &str = "deferring-child";
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            session.session.tab.mode_adoption = AdoptionPolicy::Deferred;
            std::fs::set_permissions(
                session.session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(HooksConfig::default()).await;
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            let _child =
                defer_goal_check_past_an_empty_pick(&session, &handle, &responses, CHILD).await;

            command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Plan,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .unwrap();
            tasks.stop().await.unwrap();
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            within(CHECKIN_KEPT, wait_for_turn(&handle.event_rx)).await;
            let started: Vec<_> = handle.run_rx.drain().collect();
            let checkin = last_request_texts(&session.session);
            eof(handle).await;

            assert!(
                matches!(&started[..], [run] if run.started_by == Some(StartedBy::Goal)),
                "{CHECKIN_KEPT}"
            );
            assert!(
                !checkin
                    .iter()
                    .any(|text| text.contains(crate::prompt::PLAN_MODE_MARKER)),
                "{IN_FORCE}"
            );
        });
    }

    #[cfg(unix)]
    async fn stop_tasks(handle: &InteractiveHandle) {
        let tasks = handle.background.as_ref().expect(NO_RUNTIME);
        tasks.stop().await.unwrap();
    }

    /// When a tab's selection reaches its session against the goal's runs.
    #[cfg(unix)]
    #[derive(Clone, Copy, Debug)]
    enum GoalRunOwed {
        /// A check-in owed by a run that ended after the selection.
        CheckinAfterTheSelection,
        /// A check-in owed by a run that ended before the selection.
        CheckinBeforeTheSelection,
        /// The kickoff of a goal set after the selection.
        Kickoff,
    }

    /// A tab's session drafts a goal's runs in the mode they stand for: a check-in in the mode
    /// in force, and a kickoff in the one selected, as the prompt it stands for is.
    #[cfg(unix)]
    #[test_case(StoredMode::Build, GoalRunOwed::CheckinAfterTheSelection; "checkin_applied_build")]
    #[test_case(StoredMode::Plan, GoalRunOwed::CheckinAfterTheSelection; "checkin_applied_plan")]
    #[test_case(StoredMode::Build, GoalRunOwed::CheckinBeforeTheSelection; "checkin_actual_build")]
    #[test_case(StoredMode::Plan, GoalRunOwed::CheckinBeforeTheSelection; "checkin_actual_plan")]
    #[test_case(StoredMode::Build, GoalRunOwed::Kickoff; "kickoff_from_build")]
    #[test_case(StoredMode::Plan, GoalRunOwed::Kickoff; "kickoff_from_plan")]
    fn a_tabs_goal_run_drafts_in_the_mode_it_stands_for(in_force: StoredMode, owed: GoalRunOwed) {
        const GOAL_RUN_MODE: &str = "a goal's run must draft in the mode it stands for";
        const CHILD: &str = "goal-mode-child";
        let selected = match in_force {
            StoredMode::Build => StoredMode::Plan,
            StoredMode::Plan => StoredMode::Build,
        };
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            session.session.tab.mode_adoption = AdoptionPolicy::Deferred;
            session.session.tab.plan_entry = PlanEntry::Keep;
            std::fs::set_permissions(
                session.session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(HooksConfig::default()).await;
            let select = |mode| {
                let selecting = command(&handle, move |reply| SessionCommand::SetMode {
                    mode,
                    plan: None,
                    model: ModeModel::Kept,
                    reply,
                });
                async move { selecting.await.unwrap().mode }
            };
            let in_force = select(in_force).await;

            let selected = match owed {
                GoalRunOwed::CheckinAfterTheSelection => {
                    let (mode, picked) = flume::bounded(1);
                    let _child = defer_goal_check_past_an_empty_pick_after(
                        &session,
                        &handle,
                        &responses,
                        CHILD,
                        async { mode.send(select(selected).await).unwrap() },
                    )
                    .await;
                    stop_tasks(&handle).await;
                    picked.recv().unwrap()
                }
                GoalRunOwed::CheckinBeforeTheSelection => {
                    let _child =
                        defer_goal_check_past_an_empty_pick(&session, &handle, &responses, CHILD)
                            .await;
                    let selected = select(selected).await;
                    stop_tasks(&handle).await;
                    selected
                }
                GoalRunOwed::Kickoff => {
                    handle.queue.prompt(prompt(PROMPT)).unwrap();
                    session.session.started.recv_async().await.unwrap();
                    let selected = select(selected).await;
                    goal_admission::admit(&handle.goal, None, GOAL, true).unwrap();
                    responses.send(text_answer()).unwrap();
                    wait_for_turn(&handle.event_rx).await;
                    selected
                }
            };
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            within(GOAL_RUN_MODE, wait_for_turn(&handle.event_rx)).await;
            let drafted = AgentMode::clone(&handle.shares().execution_mode.load());
            eof(handle).await;

            let expected = match owed {
                GoalRunOwed::Kickoff => selected,
                _ => in_force,
            };
            assert_eq!(drafted, expected, "{GOAL_RUN_MODE}");
        });
    }

    /// Before any pick, a tab's kickoff drafts in the mode in force: the one the tab opened in.
    #[test]
    fn a_tabs_kickoff_before_any_pick_drafts_in_the_mode_in_force() {
        const KICKOFF_MODE: &str =
            "a tab's kickoff before any pick must draft in the mode in force";
        const LOOP_IDLE: &str = "a spawned session's loop must wait for input";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                mode_adoption: AdoptionPolicy::Deferred,
                plan_entry: PlanEntry::Keep,
                ..TabRuntime::default()
            });
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle
                .shares()
                .execution_mode
                .store(Arc::new(AgentMode::ReadOnly));
            // A loop spawned moments ago may already wait with nothing due, so the goal is
            // admitted once it does, and owes its kickoff on the wake a front end sends with it.
            let idle = handle.idle_watch.arm();
            handle.goal_deferral.wake();
            within(LOOP_IDLE, idle.recv_async()).await.unwrap();

            goal_admission::admit(&handle.goal, None, GOAL, true).unwrap();
            handle.goal_deferral.wake();
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            within(KICKOFF_MODE, wait_for_turn(&handle.event_rx)).await;
            let drafted = AgentMode::clone(&handle.shares().execution_mode.load());
            shutdown_interactive(handle).await;

            assert_eq!(drafted, AgentMode::ReadOnly, "{KICKOFF_MODE}");
        });
    }

    #[test]
    fn selected_thinking_reaches_the_next_prompt() {
        const SELECTED: &str = "high";
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn().await;

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: SELECTED.into(),
                reply,
            })
            .await
            .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);

            assert_eq!(thinking.to_string(), SELECTED);
            let systems = session.provider.systems.lock().unwrap().clone();
            let asked: Vec<ThinkingConfig> = systems
                .iter()
                .zip(session.provider.thinking.lock().unwrap().iter())
                .filter(|(system, _)| *system != crate::prompt::TITLE_SYSTEM)
                .map(|(_, thinking)| thinking.clone())
                .collect();
            assert_eq!(asked, [thinking]);
            shutdown_interactive(handle).await;
        });
    }

    /// The thinking a client such as ACP selects after its last prompt reaches the run a wake
    /// starts, as it reaches the client's next prompt.
    #[test]
    fn selected_thinking_reaches_the_next_run_nobody_prompted() {
        const SELECTED: &str = "high";
        const SELECTION_UNAPPLIED: &str = "a woken run thinks as the session last selected";
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn_session(true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: SELECTED.into(),
                reply,
            })
            .await
            .unwrap();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, true], "{SELECTION_UNAPPLIED}");
            let systems = session.provider.systems.lock().unwrap().clone();
            let asked: Vec<ThinkingConfig> = systems
                .iter()
                .zip(session.provider.thinking.lock().unwrap().iter())
                .filter(|(system, _)| *system != crate::prompt::TITLE_SYSTEM)
                .map(|(_, thinking)| thinking.clone())
                .collect();
            assert_eq!(
                asked,
                [ThinkingConfig::Off, thinking],
                "{SELECTION_UNAPPLIED}"
            );
        });
    }

    const RECENT_NEVER_KEPT: &str =
        "a model picked through the session must join the recent models";

    const RECENT_POLL: Duration = Duration::from_millis(10);

    #[test]
    fn a_picked_model_joins_the_recent_models() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;

            command(&handle, |reply| SessionCommand::SetModel {
                spec: PICKED_SPEC.into(),
                reply,
            })
            .await
            .unwrap();

            within(RECENT_NEVER_KEPT, async {
                while !caudra_storage::model::read_recents(&session.state_dir)
                    .iter()
                    .any(|spec| spec == PICKED_SPEC)
                {
                    Timer::after(RECENT_POLL).await;
                }
            })
            .await;
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    const MODEL_NOT_REMEMBERED: &str =
        "a picked model must be remembered for the mode selected for the next run alone";

    #[cfg(unix)]
    const MODE_MODEL_ASKED: &str =
        "a mode switch must leave the model alone when the plan job or the policy decides it";

    #[cfg(unix)]
    #[test]
    fn a_picked_model_is_remembered_against_the_selected_mode() {
        smol::block_on(async {
            let session = TestSession::new(false);
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            caudra_storage::model::persist_model(&session.state_dir, StoredMode::Build, MODEL_SPEC);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Plan,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .unwrap();

            command(&handle, |reply| SessionCommand::SetModel {
                spec: PICKED_SPEC.into(),
                reply,
            })
            .await
            .unwrap();

            caudra_storage::prefs::flushed().recv_async().await.unwrap();
            assert_eq!(
                [StoredMode::Plan, StoredMode::Build]
                    .map(|mode| caudra_storage::model::read_model(&session.state_dir, mode)),
                [PICKED_SPEC, MODEL_SPEC].map(|spec| Some(spec.to_owned())),
                "{MODEL_NOT_REMEMBERED}"
            );
            respond.send(text_answer()).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_mode_switch_moves_to_the_model_that_mode_remembers() {
        smol::block_on(async {
            let session = TestSession::new(false);
            plan_ready(&session);
            caudra_storage::model::persist_model(&session.state_dir, StoredMode::Plan, PICKED_SPEC);
            let handle = session.spawn().await;
            let events = handle.events.subscribe();

            let selected = select_plan(&handle).await;

            assert_eq!(selected.model.spec(), PICKED_SPEC, "{MODE_MODEL_NOT_TAKEN}");
            within(MODE_MODEL_NOT_TAKEN, async {
                while next_selection(&events).await.model != PICKED_SPEC {}
            })
            .await;
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_bound_plan_job_leaves_the_mode_switch_model_alone() {
        smol::block_on(async {
            let session = TestSession::new(false);
            plan_ready(&session);
            caudra_storage::model::persist_model(&session.state_dir, StoredMode::Plan, PICKED_SPEC);
            let handle = session.spawn().await;
            let previous = model_registry::binding(ModelPurpose::Plan);
            model_registry::set_binding_and_persist(
                ModelPurpose::Plan,
                Binding::Exact(PICKED_SPEC.into()),
                &session.state_dir,
            )
            .unwrap();

            let selected = select_plan(&handle).await;

            match previous {
                Some(binding) => model_registry::set_binding_and_persist(
                    ModelPurpose::Plan,
                    binding,
                    &session.state_dir,
                ),
                None => model_registry::clear_binding_and_persist(
                    ModelPurpose::Plan,
                    &session.state_dir,
                ),
            }
            .unwrap();
            assert_eq!(selected.model.spec(), MODEL_SPEC, "{MODE_MODEL_ASKED}");
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_disallowed_remembered_model_is_not_asked_for() {
        smol::block_on(async {
            let session = TestSession::new(false);
            plan_ready(&session);
            caudra_storage::model::persist_model(&session.state_dir, StoredMode::Plan, PICKED_SPEC);
            let mut handle = session.spawn().await;
            handle.choices.models = ModelChoice::new(
                Arc::new(ModelPolicy::new(&[MODEL_SPEC.into()], &[]).unwrap()),
                Timeouts::default(),
            );

            let selected = select_plan(&handle).await;

            assert_eq!(selected.model.spec(), MODEL_SPEC, "{MODE_MODEL_ASKED}");
            shutdown_interactive(handle).await;
        });
    }

    const ANTHROPIC_KEY_ENV: &str = "ANTHROPIC_API_KEY";
    const MADE_UP_KEY: &str = "made-up-key";
    const ONE_PASSED: &str = "test result: ok. 1 passed";
    const PICKED_MID_RUN_TEST: &str =
        "headless::run_loop::tests::a_prompted_run_takes_a_picked_model_at_its_next_request";

    /// A pick during a run builds its provider, which needs a key, and a test never reads the
    /// developer's own login, so the test runs again in a child holding a made-up one.
    #[test]
    fn a_prompted_run_takes_a_picked_model_at_its_next_request() {
        if env::var_os(ANTHROPIC_KEY_ENV).is_none() {
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", PICKED_MID_RUN_TEST, "--nocapture"])
                .env(ANTHROPIC_KEY_ENV, MADE_UP_KEY)
                .output()
                .unwrap();
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(ONE_PASSED),
                "{output:?}"
            );
            return;
        }
        smol::block_on(async {
            let session = TestSession::new(false);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            session.provider.opens.store(true, Ordering::Release);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            // A pick before any output would take the request over at once.
            within(TURN_NEVER_ENDED, async {
                while !matches!(
                    handle
                        .event_rx
                        .recv_async()
                        .await
                        .expect(EVENTS_CLOSED)
                        .event,
                    AgentEvent::RequestWait { wait: None }
                ) {}
            })
            .await;

            command(&handle, |reply| SessionCommand::SetModel {
                spec: PICKED_SPEC.into(),
                reply,
            })
            .await
            .unwrap();

            assert!(handle.cancels.control().live.is_pending());
            respond.send(text_answer()).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            shutdown_interactive(handle).await;
        });
    }

    const LIVE_LEVEL: &str = "high";

    const LEVEL_REACHED_RUN: &str =
        "a level picked while a prompted run streams must reach that run's next request";

    const IDLE_LEVEL_WAITED: &str = "a level picked while idle must wait for the next run";

    #[test]
    fn a_level_picked_during_a_prompted_run_reaches_its_next_request() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: LIVE_LEVEL.into(),
                reply,
            })
            .await
            .unwrap();
            respond.send(unoffered_call()).unwrap();
            respond.send(text_answer()).unwrap();
            let label = thinking.label_for(&session.model);
            within(LEVEL_REACHED_RUN, async {
                while !matches!(
                    handle.event_rx.recv_async().await.expect(EVENTS_CLOSED).event,
                    AgentEvent::SettingsChanged { ref thinking, .. } if label.is_some() && *thinking == label
                ) {}
            })
            .await;
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            shutdown_interactive(handle).await;

            let asked = session.provider.thinking.lock().unwrap().clone();
            assert_eq!(asked.len(), 2, "{LEVEL_REACHED_RUN}");
            assert_ne!(asked[0], thinking, "{LEVEL_REACHED_RUN}");
            assert_eq!(asked[1], thinking, "{LEVEL_REACHED_RUN}");
        });
    }

    #[test]
    fn a_level_picked_while_idle_waits_for_the_next_run() {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn().await;

            command(&handle, |reply| SessionCommand::SetThinking {
                thinking: LIVE_LEVEL.into(),
                reply,
            })
            .await
            .unwrap();

            assert!(
                !handle.cancels.control().live.is_pending(),
                "{IDLE_LEVEL_WAITED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_compaction_before_any_prompt_leaves_the_selected_reasoning_in_force() {
        const SELECTED: &str = "high";
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            session.history = vec![Message::user(PROMPT.into())];
            let handle = session.spawn().await;

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: SELECTED.into(),
                reply,
            })
            .await
            .unwrap();
            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;

            assert_eq!(handle.btw_prompt.load().opts.thinking, thinking);
            shutdown_interactive(handle).await;
        });
    }

    const CLIENT_STATE_KEPT: &str =
        "a controller's saved draft and unsent work must survive later saves and a reload";

    #[test]
    fn a_title_is_named_and_stored_with_its_whitespace_collapsed() {
        const TITLE: &str = "named by a controller";
        const TITLE_COLLAPSED: &str =
            "a title must be named and stored with its whitespace collapsed, as the TUI names it";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let controller = handle.events.subscribe();
            let padded = format!(
                "{}{}",
                TITLE.replace(' ', "\n\t "),
                " ".repeat(MAX_TITLE_BYTES)
            );

            command(&handle, |reply| SessionCommand::SetTitle {
                title: padded,
                reply,
            })
            .await
            .unwrap();
            state_changes(&controller, TITLE).await;
            shutdown_interactive(handle).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.title, TITLE, "{TITLE_COLLAPSED}");
        });
    }

    #[test]
    fn a_saved_client_state_survives_later_saves_and_a_reload() {
        const DRAFT: &str = "half a thought";
        const TASK: &str = "task-1";
        const STEER: &str = "look at the tests first";
        const RECOVERED: &str = "a prompt the runtime let go of";
        const TITLE: &str = "saved again after the client state";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let state = ClientState {
                draft: Some(DRAFT.into()),
                draft_images: Vec::new(),
                draft_pastes: vec![StoredPasteRange {
                    start: 0,
                    end: DRAFT.len(),
                }],
                unsent_steers: HashMap::from([(
                    TASK.to_owned(),
                    vec![StoredQueuedDraft {
                        text: STEER.into(),
                        paste_ranges: Vec::new(),
                    }],
                )]),
                recovered_queue: Some(RecoveredQueue {
                    prompts: vec![StoredQueuedPrompt {
                        text: RECOVERED.into(),
                        mode: None,
                        images: Vec::new(),
                        paste_ranges: Vec::new(),
                    }],
                    admissions: vec![StoredPromptAdmission::Steer],
                    together: true,
                }),
                mode: Some(StoredMode::Plan),
                keeps_record: false,
            };

            command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Build,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .unwrap();
            command(&handle, |reply| SessionCommand::SaveClientState {
                state: Box::new(state.clone()),
                reply,
            })
            .await
            .unwrap();
            command(&handle, |reply| SessionCommand::SetTitle {
                title: TITLE.into(),
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            let mut expected = meta.clone();
            state.apply(&mut expected);
            assert_eq!(meta, expected, "{CLIENT_STATE_KEPT}");
            assert_eq!(
                meta.input_draft.as_deref(),
                Some(DRAFT),
                "{CLIENT_STATE_KEPT}"
            );
            assert_eq!(
                meta.queued_messages[0].text, RECOVERED,
                "{CLIENT_STATE_KEPT}"
            );
            assert_eq!(meta.mode, Some(StoredMode::Plan), "{CLIENT_STATE_KEPT}");
        });
    }

    #[test]
    fn a_selection_the_session_cannot_run_is_refused() {
        const UNKNOWN_SPEC: &str = "nowhere/no-such-model";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;

            let model = command(&handle, |reply| SessionCommand::SetModel {
                spec: UNKNOWN_SPEC.into(),
                reply,
            })
            .await;
            let fast = command(&handle, |reply| SessionCommand::SetFast {
                fast: true,
                reply,
            })
            .await;

            assert!(
                matches!(&model, Err(ControlError::Failed(error)) if error.starts_with(INVALID_MODEL)),
                "{:?}",
                model.map(|selected| selected.model.spec())
            );
            assert!(matches!(fast, Err(ControlError::Failed(error)) if error == FAST_UNSUPPORTED));
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn an_engaged_autopilot_pays_for_a_compaction() {
        const PAID: &str = "a compaction while autopilot is engaged must count toward its cost";
        /// USD per million tokens.
        const PRICE: f64 = 3.0;
        const SUMMARY_TOKENS: u64 = 1_000;
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.pricing = ModelPricing {
                input: PRICE,
                output: PRICE,
                ..ModelPricing::default()
            };
            session.history = vec![Message::user(PROMPT.into())];
            let handle = session
                .spawn_with(false, None, Some(autopilot_params()))
                .await;
            let autopilot = handle.autopilot.clone().unwrap();
            autopilot.engage(false, None);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let mut summary = text_answer();
            summary.usage = TokenUsage {
                input: SUMMARY_TOKENS,
                output: SUMMARY_TOKENS,
                ..TokenUsage::default()
            };
            let billed = session.model.billed_cost(&summary.usage, false);
            responses.send(summary).unwrap();

            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert!(billed.is_some_and(|cost| cost > 0.0));
            assert_eq!(
                autopilot.stored().map(|stored| stored.cost_usd),
                billed,
                "{PAID}"
            );
        });
    }

    #[test_case(PermissionLifetime::Once; "once")]
    #[test_case(PermissionLifetime::Conversation; "conversation")]
    fn interactive_permission_approval_and_revocation_survive_restart(
        lifetime: PermissionLifetime,
    ) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle
                .permissions
                .set_session_mode(Some(PermissionMode::Ask));
            let initial = handle
                .permissions
                .conversation_permission_snapshot()
                .unwrap();
            assert!(initial.revision.row_present);
            let database = SessionDatabase::open_read_only(&session.state_dir).unwrap();
            let version = database.write_version(session_id()).unwrap();
            let pending = pending_permission(&handle.permissions).await;
            let reusable = lifetime == PermissionLifetime::Conversation;
            assert!(handle.permissions.answer(
                PERMISSION_REQUEST_ID,
                if reusable {
                    PermissionAnswer::AllowSession
                } else {
                    PermissionAnswer::AllowOnce
                },
            ));
            pending.await.unwrap();
            let approved = handle
                .permissions
                .conversation_permission_snapshot()
                .unwrap();
            assert_eq!(approved.records.len(), usize::from(reusable));
            assert_eq!(database.write_version(session_id()).unwrap(), version);
            assert_eq!(
                database
                    .permission_snapshot(initial.revision.owner)
                    .unwrap(),
                approved,
            );
            let (events, _rx) = flume::unbounded();
            let events = EventSender::new(events, 0);
            assert_eq!(
                enforce_test_permission(&handle.permissions, None, &events)
                    .await
                    .is_ok(),
                reusable,
            );
            shutdown_interactive(handle).await;
            let stored: StoredSession = database.load(session_id()).unwrap();
            assert_eq!(stored.meta.structured_permission_rules, approved.records);
            assert_eq!(
                stored.meta.permission_generation,
                approved.revision.generation
            );

            let handle = session.spawn().await;
            assert!(!handle.permissions.is_yolo());
            assert_eq!(
                handle.permissions.conversation_permission_snapshot(),
                Some(approved.clone())
            );
            assert_eq!(
                enforce_test_permission(&handle.permissions, None, &events)
                    .await
                    .is_ok(),
                reusable,
            );
            if let Some(record) = approved.records.first() {
                assert_eq!(
                    handle
                        .permissions
                        .revoke_structured_rule(&record.id)
                        .unwrap(),
                    Some(RevokedRuleScope::Conversation),
                );
            }
            let revoked = handle
                .permissions
                .conversation_permission_snapshot()
                .unwrap();
            assert!(!revoked.records.iter().any(PermissionRuleRecord::is_active));
            let stored: StoredSession = database.load(session_id()).unwrap();
            assert_eq!(stored.meta.structured_permission_rules, revoked.records);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let stored: StoredSession = database.load(session_id()).unwrap();
            assert_eq!(stored.meta.structured_permission_rules, revoked.records);
            assert_eq!(
                stored.meta.permission_generation,
                revoked.revision.generation
            );

            let handle = session.spawn().await;
            assert_eq!(
                handle.permissions.conversation_permission_snapshot(),
                Some(revoked)
            );
            assert!(
                enforce_test_permission(&handle.permissions, None, &events)
                    .await
                    .is_err()
            );
            shutdown_interactive(handle).await;
        });
    }

    async fn wait_for_task_injection(events: &NativeSubscription) -> (String, TaskEventOrigin) {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match envelope.event {
                AgentEvent::Injected {
                    text,
                    task_event: Some(origin),
                    ..
                } => return (text, origin),
                AgentEvent::Done { .. } if envelope.subagent.is_none() => {
                    panic!("{TASK_INJECTION_MISSING}")
                }
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                _ => {}
            }
        }
    }

    /// A rewind the loop answers once no run is going and nothing it may claim waits: one
    /// refused as busy waits out the run and asks again.
    async fn rewind_when_settled(handle: &InteractiveHandle) -> Result<BeforePrompt, RewindError> {
        loop {
            match handle.rewind(None).await {
                Err(RewindError::Busy) => wait_for_turn(&handle.event_rx).await,
                answered => return answered,
            }
        }
    }

    #[test]
    fn a_restore_takes_up_its_history_in_place_and_saves_it() {
        const RESTORED_GENERATION: u64 = 7;
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let first_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            let receipt = transition(
                &handle,
                Transition::Restore {
                    history: Vec::new(),
                    rewrite_generation: RESTORED_GENERATION,
                    model: None,
                },
            )
            .await
            .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            let next_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            assert!(receipt.boundary_run_id > first_run);
            assert_eq!(next_run, receipt.boundary_run_id);
            assert_eq!(receipt.rewrite_generation, RESTORED_GENERATION);
            let said = last_request_texts(&session);
            assert!(!said.iter().any(|text| text == PROMPT), "{said:?}");
            assert!(said.iter().any(|text| text == SECOND_PROMPT), "{said:?}");
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.meta.rewrite_generation, RESTORED_GENERATION);
        });
    }

    #[test]
    fn a_profile_switch_saves_the_profile_and_builds_the_next_turn_from_it() {
        const PROFILE: &str = "review";
        const PROFILE_BODY: &str = "Review every change twice.";
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let profile =
                SystemPromptProfile::builtin(PROFILE, CONTROL_LABEL, PROFILE_BODY.into(), PROFILE);

            let receipt = transition(
                &handle,
                Transition::Profile {
                    name: PROFILE.into(),
                    profile: Some(Arc::new(profile)),
                },
            )
            .await
            .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            let next_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            assert_eq!(next_run, receipt.boundary_run_id);
            let system = session.provider.systems.lock().unwrap().last().cloned();
            assert!(system.is_some_and(|system| system.contains(PROFILE_BODY)));
            let said = last_request_texts(&session);
            assert!(said.iter().any(|text| text == PROMPT), "{said:?}");
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.meta.system_prompt_profile.as_deref(), Some(PROFILE));
        });
    }

    const TURN_WINDOW: Duration = Duration::from_millis(ROLLING_WINDOW_MS.unsigned_abs());

    const FALLBACK_RUN: &str = "a run no prompt came before must run under the fallback mode";

    const CLAIM_CARRIED: &str = "the run must carry the message it claimed";

    const REGISTERED: &str = "the runtime must be registered exactly while it serves the session";

    const STOP_NEVER_PAUSES: &str = "neither a stop nor EOF may pause the session's hooks";

    const IDLE_ONCE: &str = "idle must fire once per busy period";

    const CLAIMED_GOAL_SET: &str = "a claimed goal must be set before its turn";

    const HELD_UNTIL_CLOCK: &str = "a delivery the turn rate holds must wait for its time";

    fn goal_body() -> String {
        format!(r#"await set_goal("{GOAL}", {{ replace: false }});"#)
    }

    #[test]
    fn an_armed_message_starts_the_first_run_under_the_fallback_mode() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], &message_body());
            let handle = session.spawn(HooksConfig::default()).await;
            assert!(HookHandle::lookup(session_id()).is_some(), "{REGISTERED}");

            let run = handle.run_rx.recv_async().await.unwrap();
            wait_for_turn(&handle.event_rx).await;
            eof(handle).await;

            assert!(run.automatic);
            let claimed: Vec<_> = run
                .hook_events
                .iter()
                .map(|origin| origin.hook.as_str())
                .collect();
            assert_eq!(claimed, [COURIER], "{CLAIM_CARRIED}");
            let request = session.session.provider.requests.lock().unwrap()[0].clone();
            assert!(
                request.iter().any(|message| message.hook_event.is_some()
                    && message
                        .first_text_content()
                        .is_some_and(|text| text.contains(HOOK_MESSAGE))),
                "{CLAIM_CARRIED}"
            );
            let meta = StoredSession::load(session_id(), &session.session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(meta.mode, Some(StoredMode::Build), "{FALLBACK_RUN}");
            assert!(HookHandle::lookup(session_id()).is_none(), "{REGISTERED}");
        });
    }

    #[test]
    fn every_subscriber_gets_each_hook_firing() {
        const FANNED_OUT: &str = "every subscriber must get the firing, not one of them";
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], LOG_BODY);
            let handle = session.spawn(HooksConfig::default()).await;

            let first = firing(&handle.event_rx, GREETER, FiringStatus::Completed).await;
            let second = firing(&handle.hook_events, GREETER, FiringStatus::Completed).await;
            eof(handle).await;

            assert_eq!(first.fire_id, second.fire_id, "{FANNED_OUT}");
        });
    }

    /// A client that observes the hooks reads the ones the session started itself, and
    /// takes once every event they announced since, also one announced before it looked.
    /// Nothing is held for any other client.
    #[test_case(true; "a_client_that_observes_them")]
    #[test_case(false; "no_client_observes_them")]
    fn an_observing_client_reads_the_hooks_the_session_started(observing: bool) {
        const FED_SINCE_START: &str =
            "an observing client must take every hook event since the start, once";
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            session.session.tab.client_hooks = observing.then(|| Arc::new(ClientHooks::default()));
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], LOG_BODY);
            let handle = session.spawn(HooksConfig::default()).await;

            let fired = firing(&handle.hook_events, GREETER, FiringStatus::Completed).await;
            let heard = match handle.hook_feed.take() {
                Some(feed) => Some(
                    firing(&feed, GREETER, FiringStatus::Completed)
                        .await
                        .fire_id,
                ),
                None => None,
            };
            let taken_again = handle.hook_feed.take().is_some();
            let served = handle.runtimes().hooks().is_some();
            eof(handle).await;

            let fed = observing.then_some(fired.fire_id);
            assert_eq!(heard, fed, "{FED_SINCE_START}");
            assert!(!taken_again, "{FED_SINCE_START}");
            assert!(served, "{NO_HOOKS}");
        });
    }

    #[test]
    fn neither_a_stop_nor_eof_pauses_hooks() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], LOG_BODY);
            let handle = session.spawn(HooksConfig::default()).await;
            firing(&handle.hook_events, GREETER, FiringStatus::Completed).await;

            handle.stop_work().unwrap();
            loop_rested(&handle).await;
            eof(handle).await;

            let controls = StoredSession::load(session_id(), &session.session.state_dir)
                .unwrap()
                .meta
                .hooks
                .expect(NO_CONTROLS);
            assert_eq!(controls.pause, None, "{STOP_NEVER_PAUSES}");
            assert_eq!(controls.armed, [GREETER], "{NO_CONTROLS}");
        });
    }

    /// A goal check deferred behind background work stays owed across a boundary that opens
    /// after a pick that ran nothing, and the check-in runs once the work settles.
    #[test]
    fn a_deferred_goal_checkin_survives_a_boundary_after_a_pick_that_ran_nothing() {
        const CHECKIN_LOST: &str =
            "a goal check deferred behind background work must run once the work settles";
        const CHILD: &str = "deferring-child";
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(HooksConfig::default()).await;
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            let _child =
                defer_goal_check_past_an_empty_pick(&session, &handle, &responses, CHILD).await;

            transition(
                &handle,
                Transition::Profile {
                    name: BUILTIN_PROFILE_NAME.into(),
                    profile: None,
                },
            )
            .await
            .unwrap();
            tasks.stop().await.unwrap();
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            within(CHECKIN_LOST, wait_for_turn(&handle.event_rx)).await;
            let started: Vec<_> = handle.run_rx.drain().collect();
            eof(handle).await;

            assert!(
                matches!(&started[..], [run] if run.started_by == Some(StartedBy::Goal)),
                "{CHECKIN_LOST}: {:?}",
                started
                    .iter()
                    .map(|run| run.started_by.clone())
                    .collect::<Vec<_>>()
            );
        });
    }

    #[test_case(false; "a_prompt")]
    #[test_case(true; "a_hook")]
    fn idle_names_who_started_the_busy_period(automated: bool) {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(WATCHER, &[IDLE_TRIGGER], &[ARM_AT_SPAWN], LOG_BODY);
            if automated {
                session.script(COURIER, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], &message_body());
            }
            let handle = session.spawn(HooksConfig::default()).await;
            let hooks = handle.hooks.current().expect(NO_HOOKS);
            let started_by = if automated {
                let courier = firing(&handle.hook_events, COURIER, FiringStatus::Completed).await;
                StartedBy::Hook {
                    hook: COURIER.into(),
                    fire_id: courier.fire_id,
                }
            } else {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                StartedBy::User
            };

            let idle = firing(&handle.hook_events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::Idle(detail) = fired_on(&hooks, &idle.fire_id).await else {
                panic!("{IDLE_CARRIES_RUN}");
            };
            eof(handle).await;

            assert_eq!(
                (detail.started_by, detail.runs, detail.last_response),
                (started_by, 1, Untrusted::text(ANSWER)),
                "{IDLE_CARRIES_RUN}"
            );
            let idles = hooks
                .state()
                .recent
                .iter()
                .filter(|firing| firing.hook == WATCHER)
                .count();
            assert_eq!(idles, 1, "{IDLE_ONCE}");
        });
    }

    #[cfg(unix)]
    const WORK_GROUP: &str = "ci-triage";

    #[cfg(unix)]
    const WORK_PATTERN: &str = "ci.*";

    #[cfg(unix)]
    const WORK_TOPIC: &str = "ci.failures";

    #[cfg(unix)]
    const WORK_REQUEST: &str = "nightly-failure";

    /// Where [`PeerHost::start_in`] keeps the history its sessions share.
    #[cfg(unix)]
    const PEER_HISTORY: &str = "history";

    #[cfg(unix)]
    const IDLE_CARRIES_WORK: &str = "a session no client observes must take its group work reports into the idle that ends the busy period";

    /// Group work the session paused reaches the idle that ends its busy period, the runtime
    /// taking the session's work reports since no client observes its hooks.
    #[cfg(unix)]
    #[test]
    fn idle_carries_the_work_reported_in_its_busy_period() {
        smol::block_on(async {
            let (_directory, host, cwd) = messaging_host();
            let messaging = MessagingConfig::default();
            let now = Timestamp::now().as_millisecond().unsigned_abs();
            MessageLog::open(
                &StateDir::from_path(cwd.join(PEER_HISTORY)),
                &history_retention(&messaging),
                now,
            )
            .unwrap()
            .create_group(
                WORK_GROUP,
                &[WORK_PATTERN.to_owned()],
                &GroupPolicy::default(),
                now,
            )
            .unwrap();
            let topic = PeerAudience::Topic {
                topic: WORK_TOPIC.into(),
            };
            let receipt = sender(&host, cwd)
                .publish(topic, PEERED, RequestIdentity::call(WORK_REQUEST))
                .await
                .unwrap();
            let work = receipt.queued[0].work.clone();
            let session = AutomatedSession::serving(TestSession {
                peer_host: Some(Arc::clone(&host)),
                ..TestSession::new(false)
            });
            session.script(WATCHER, &[IDLE_TRIGGER], &[ARM_AT_SPAWN], LOG_BODY);
            let handle = session.spawn(HooksConfig::default()).await;
            let hooks = handle.hooks.current().expect(NO_HOOKS);
            handle
                .peer()
                .current()
                .expect(IDLE_CARRIES_WORK)
                .manage_work(&work, WorkAction::Pause)
                .await
                .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();

            let idle = firing(&handle.hook_events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::Idle(detail) = fired_on(&hooks, &idle.fire_id).await else {
                panic!("{IDLE_CARRIES_WORK}");
            };
            eof(handle).await;

            let reported: Vec<_> = detail
                .work
                .iter()
                .map(|report| report.work.as_str())
                .collect();
            assert_eq!(reported, [work.as_str()], "{IDLE_CARRIES_WORK}");
        });
    }

    #[test]
    fn a_claimed_goal_is_set_before_its_turn() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GOALS, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], &goal_body());
            let (_responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(HooksConfig::default()).await;

            session.session.started.recv_async().await.unwrap();
            let active = handle.goal.active_condition();
            eof(handle).await;

            assert_eq!(active.as_deref(), Some(GOAL), "{CLAIMED_GOAL_SET}");
        });
    }

    #[test]
    fn a_goal_the_turn_rate_holds_waits_for_the_clock_and_a_refusal_reaches_the_host() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[ARM_AT_SPAWN], &message_body());
            session.script(GOALS, &[IDLE_TRIGGER], &[ARM_AT_SPAWN], &goal_body());
            let handle = session
                .spawn(HooksConfig {
                    turns_per_hour: 1,
                    ..HooksConfig::default()
                })
                .await;
            let hooks = handle.hooks.current().expect(NO_HOOKS);
            let claimed = firing(&handle.hook_events, GOALS, FiringStatus::Completed).await;
            barrier(&hooks).await;
            let waits: Vec<_> = hooks.state().outbox.iter().map(|item| item.wait).collect();
            assert!(
                matches!(waits[..], [Some(WaitReason::TurnRateFull { .. })]),
                "{HELD_UNTIL_CLOCK}"
            );

            handle.goal.set(OTHER_GOAL).unwrap();
            session.clock.advance(TURN_WINDOW);
            let refused = notice(&handle.hook_events).await;
            eof(handle).await;

            assert_eq!(
                refused,
                (
                    GOALS.to_owned(),
                    Some(claimed.fire_id),
                    GOAL_ACTIVE.to_owned()
                ),
                "{REFUSAL_NOTICED}"
            );
        });
    }

    const RESUMED_CONTINUATIONS: u32 = 2;

    const RESUMED_ENGAGED: &str = "a resumed engagement must stay engaged with the budget it used";

    const RESUMED_CHECKIN: &str = "a resumed engagement must owe its goal one check-in";

    /// A tab leaves a fresh session's permissions pending, and the runtime writing the session
    /// publishes them on its row as the first run opens.
    #[test]
    fn a_tab_sessions_first_run_publishes_its_permissions() {
        const PUBLISHED_AT_FIRST_RUN: &str =
            "the runtime writing a tab's session publishes its permissions at its first run";
        smol::block_on(async {
            let permissions = Arc::new(permission_manager());
            let session = tab_session(TabRuntime {
                permissions: Some(Arc::clone(&permissions)),
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            let before_run = permissions.is_published();

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let published = permissions.is_published();
            shutdown_interactive(handle).await;

            assert!(!before_run, "{PUBLISHED_AT_FIRST_RUN}");
            assert!(published, "{PUBLISHED_AT_FIRST_RUN}");
        });
    }

    #[test]
    fn a_resumed_engagement_keeps_its_budget_and_owes_its_goal_one_checkin() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let mut stored = SessionStore::open_in(
                session.state_dir.clone(),
                session_id(),
                &session.project.to_string_lossy(),
                MODEL_SPEC,
            )
            .unwrap();
            stored.goal.set(GOAL).unwrap();
            stored.session.meta.autopilot = Some(Box::new(StoredAutopilot {
                engaged: true,
                engagement: 1,
                owns_goal: true,
                engaged_at_ms: None,
                continuations: RESUMED_CONTINUATIONS,
                cost_usd: 0.0,
                subscription_cost_usd: 0.0,
                elapsed_ms: 0,
                retries: 0,
                last_end: None,
            }));
            stored.save().unwrap();
            drop(stored);

            let handle = session
                .spawn_with(false, None, Some(autopilot_params()))
                .await;
            let autopilot = handle.autopilot.clone().expect(NO_AUTOPILOT);
            session.started.recv_async().await.unwrap();

            let resumed = autopilot.stored().expect(RESUMED_ENGAGED);
            assert_eq!(
                (resumed.engaged, resumed.owns_goal, resumed.continuations),
                (true, true, RESUMED_CONTINUATIONS + 1),
                "{RESUMED_ENGAGED}"
            );
            let checkin = agent::goal_checkin_message(GOAL);
            assert!(
                session
                    .provider
                    .requests
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .iter()
                    .any(|message| message.first_text_content() == Some(checkin.as_str())),
                "{RESUMED_CHECKIN}"
            );
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let checked = turn_events(&handle.event_rx).await;
            assert!(
                checked
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. })),
                "{RESUMED_CHECKIN}"
            );
            shutdown_interactive(handle).await;
        });
    }

    const GATE_HOLDS: &str = "a gating controller must hold each next turn until it lets it go";

    const GATE_LIFTED: &str = "withdrawing the gating controller must let its held turn go";

    const THIRD_PROMPT: &str = "one more";

    const DRAINED: &str = "a tab hears the drain of the run that emptied the queue, headless never";

    const RENDERS: &str = "only a tab's session offers HTML rendering, for as long as it lives";

    const RESTORE_REPORTED: &str = "a tab opens on a broken history, reports it and runs nothing";

    const TASK_HOST: &str = "only a tab's session builds a task continuation host";

    const PUBLISHED: &str = "the handle reads the prefix the session's sidecars publish";

    #[test_case(true ; "a_gate_holds_the_next_turn_until_its_controller_lets_it_go")]
    #[test_case(false ; "without_a_gate_the_next_turn_goes_at_once")]
    fn a_gating_controller_holds_each_next_turn(gated: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let controller = ControllerId::generate();
            if gated {
                handle.queue.allow_next_turn(controller, true);
            }
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let rewound = rewind_when_settled(&handle).await;

            if !gated {
                assert_eq!(
                    session.provider.user_prompts(),
                    [PROMPT, SECOND_PROMPT],
                    "{GATE_HOLDS}"
                );
                shutdown_interactive(handle).await;
                return;
            }
            assert_eq!(session.provider.user_prompts(), [PROMPT], "{GATE_HOLDS}");
            assert!(
                matches!(rewound, Err(RewindError::PromptsWaiting)),
                "{GATE_HOLDS}"
            );
            handle.queue.allow_next_turn(controller, true);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            handle.queue.prompt(prompt(THIRD_PROMPT)).unwrap();
            queue_request(&handle, |reply| QueueRequest::WithdrawController {
                controller,
                reply,
            })
            .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, THIRD_PROMPT],
                "{GATE_LIFTED}"
            );
        });
    }

    const PICKED_THINKING: &str = "high";

    const STALE_PICK: &str = "a tab holding the model slot drops a pick still pending as a run starts, and any other session applies it";

    #[test_case(true ; "while_a_person_chooses")]
    #[test_case(false ; "while_its_stop_failed")]
    fn a_tab_refuses_a_goal_as_its_client_does(choosing: bool) {
        smol::block_on(async {
            let (refusal, choice): (_, SubmissionRefusal) = if choosing {
                (
                    CHOICE_PENDING,
                    Arc::new(|submitting| {
                        (submitting == Submitting::Goal).then_some(CHOICE_PENDING)
                    }),
                )
            } else {
                let latch = StopLatch::default();
                latch.settle_for_test(false);
                (STOP_FAILED_REFUSAL, Arc::new(move |_| latch.refusal()))
            };
            let session = tab_session(TabRuntime {
                submission_refusal: Some(choice),
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            handle.goal.set(GOAL).unwrap();

            let admitted = command(&handle, |reply| {
                SessionCommand::Goal(GoalRequest::Set {
                    condition: OTHER_GOAL.into(),
                    reply,
                })
            })
            .await;
            let active = handle.goal.active_condition();
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    admitted,
                    Ok(GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(ref message)))
                        if message == refusal
                ),
                "{REFUSED_AS_THE_TUI_DOES}: {admitted:?}"
            );
            assert_eq!(active.as_deref(), Some(GOAL), "{REFUSED_AS_THE_TUI_DOES}");
        });
    }

    #[test_case(Submitting::Prompt => true ; "refusing_prompts_refuses_one")]
    #[test_case(Submitting::Goal => false ; "refusing_only_goals_queues_one")]
    fn a_tab_refuses_a_prompt_as_its_client_does(refused: Submitting) -> bool {
        smol::block_on(async {
            let refusal: SubmissionRefusal = Arc::new(move |submitting| {
                (refused == Submitting::Prompt || submitting == Submitting::Goal)
                    .then_some(CHOICE_PENDING)
            });
            let session = tab_session(TabRuntime {
                submission_refusal: Some(refusal),
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;

            let admitted = queue_request(&handle, |reply| QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(Box::new(prompt(PROMPT))),
                admission: PromptAdmission::Queue,
                controller: None,
                plan_choice: None,
                reply,
            })
            .unwrap()
            .outcome;
            shutdown_interactive(handle).await;

            matches!(
                admitted,
                QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(ref message))
                    if message == CHOICE_PENDING
            )
        })
    }

    /// The TUI saves a continuation limit as it is set, so the session is saved before the
    /// change is answered.
    #[test]
    fn a_continuation_limit_is_saved_as_it_is_set() {
        const SAVED_AS_SET: &str =
            "a continuation limit is stored by whoever writes the session, as it is set";
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;

            let answered = command(&handle, |reply| {
                SessionCommand::Goal(GoalRequest::SetContinuationLimit {
                    limit: GOAL_LIMIT,
                    reply,
                })
            })
            .await;
            let stored = StoredSession::load(session_id(), &session.state_dir)
                .ok()
                .and_then(|stored| stored.meta.goal_continuation_limit);
            shutdown_interactive(handle).await;

            assert!(answered.is_ok(), "{SAVED_AS_SET}: {answered:?}");
            assert_eq!(stored, Some(GOAL_LIMIT), "{SAVED_AS_SET}");
        });
    }

    const PICK_ORDER_LOST: &str =
        "a save after two picks are committed keeps the later one, whatever saves first";

    /// Commits the pick of `spec` without waiting for its answer.
    fn send_pick(
        handle: &InteractiveHandle,
        spec: &str,
    ) -> flume::Receiver<Result<(), ControlError>> {
        let (reply, answer) = ControlReply::channel();
        let control: &dyn SessionControl = handle;
        control
            .request(
                SessionCommand::CommitSelection {
                    selection: Box::new(picked_selection(spec)),
                    reply,
                }
                .into(),
            )
            .unwrap();
        answer
    }

    /// A tab commits its pick as it lands, so its session reopens on a pick no run took.
    #[test]
    fn a_pick_no_run_took_is_stored_as_it_is_committed() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;

            let answered = commit_pick(&handle).await;
            let after = stored_selection(&session);
            shutdown_interactive(handle).await;

            assert!(answered.is_ok(), "{PICK_NOT_STORED}: {answered:?}");
            let picked = Some((
                PICKED_MODEL_SPEC.to_owned(),
                Some(ThinkingConfig::Adaptive.into()),
                true,
            ));
            assert_eq!(after, picked, "{PICK_NOT_STORED}");
        });
    }

    /// Each pick saves on its own, so two quick picks may save in either order. A save that
    /// takes the record after both are committed, before either saved, keeps the later pick,
    /// and so does the record once both are answered.
    #[test]
    fn picks_reach_the_record_in_the_order_they_are_committed() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            let store = handle.store.upgrade().unwrap();
            let mut held = store.lock().await;

            let first = send_pick(&handle, PICKED_MODEL_SPEC);
            let last = send_pick(&handle, LATER_PICKED_MODEL_SPEC);
            let saved_between = held.as_mut().unwrap().barrier().acked().await;
            let between = stored_selection(&session).map(|(model, ..)| model);
            drop(held);
            drop(store);
            let answers = (
                first.recv_async().await.unwrap(),
                last.recv_async().await.unwrap(),
            );
            let after = stored_selection(&session).map(|(model, ..)| model);
            shutdown_interactive(handle).await;

            assert!(saved_between.is_ok(), "{saved_between:?}");
            assert!(answers.0.is_ok() && answers.1.is_ok(), "{answers:?}");
            assert_eq!(
                between.as_deref(),
                Some(LATER_PICKED_MODEL_SPEC),
                "{PICK_ORDER_LOST}"
            );
            assert_eq!(
                after.as_deref(),
                Some(LATER_PICKED_MODEL_SPEC),
                "{PICK_ORDER_LOST}"
            );
        });
    }

    const PICK_STORED_WITHOUT_A_RUN: &str =
        "a session no client commits picks for stores a controller's pick as it is made";

    /// A native session's client commits no picks, so the session stores each pick as it is
    /// made and reopens on it with no run in between.
    #[test_case(ControllerPick::Model ; "model")]
    #[test_case(ControllerPick::Thinking ; "thinking")]
    #[test_case(ControllerPick::Fast ; "fast")]
    #[cfg_attr(unix, test_case(ControllerPick::Mode ; "mode"))]
    fn a_controller_pick_on_a_session_no_client_commits_picks_for_is_stored_as_it_is_made(
        pick: ControllerPick,
    ) {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            #[cfg(unix)]
            if matches!(pick, ControllerPick::Mode) {
                plan_ready(&session);
            }
            let handle = session.spawn().await;
            let before = stored_reopening(&session);

            let answered = controller_pick(&handle, &pick).await;
            let in_force = (
                stored_as(handle.session_model()),
                handle
                    .mode_route
                    .mode
                    .load()
                    .as_deref()
                    .and_then(stored_mode),
            );
            let after = stored_reopening(&session);
            shutdown_interactive(handle).await;

            assert!(answered.is_ok(), "{answered:?}");
            assert_ne!(before, in_force);
            assert_eq!(after, in_force, "{PICK_STORED_WITHOUT_A_RUN}");
        });
    }

    #[test_case(true ; "a_tab_holding_the_model_slot_drops_it")]
    #[test_case(false ; "an_idle_live_switch_applies_to_the_next_run")]
    fn a_pick_pending_as_a_run_starts(tab_holds_the_slot: bool) {
        smol::block_on(async {
            let mut session = TestSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let provider: Arc<dyn Provider> = session.provider.clone();
            let slot = ModelSlot {
                model: session.model.clone(),
                provider,
                home: None,
            };
            let session = TestSession {
                tab: TabRuntime {
                    model: tab_holds_the_slot.then(|| Arc::new(ArcSwap::from_pointee(slot))),
                    ..TabRuntime::default()
                },
                ..session
            };
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            command(&handle, |reply| SessionCommand::SwitchConversation {
                task_id: None,
                model: None,
                thinking: Some(PICKED_THINKING.into()),
                reply,
            })
            .await
            .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            shutdown_interactive(handle).await;

            let asked: Vec<String> = session
                .provider
                .thinking
                .lock()
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(asked.len(), 2, "{STALE_PICK}");
            assert_ne!(asked[0], PICKED_THINKING, "{STALE_PICK}");
            assert_eq!(
                asked[1] == PICKED_THINKING,
                !tab_holds_the_slot,
                "{STALE_PICK}"
            );
        });
    }

    #[test_case(true ; "a_tab_hears_the_drain")]
    #[test_case(false ; "headless_never_hears_it")]
    fn the_queue_drain_follows_the_run_that_emptied_it(announce_drain: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                announce_drain,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            let drained: Vec<u64> = ended_events(handle)
                .await
                .into_iter()
                .filter(|envelope| matches!(envelope.event, AgentEvent::QueueDrained))
                .map(|envelope| envelope.run_id)
                .collect();

            let expected: &[u64] = if announce_drain { &[run] } else { &[] };
            assert_eq!(drained, expected, "{DRAINED}");
        });
    }

    #[test_case(true ; "a_tab_renders_html")]
    #[test_case(false ; "headless_does_not")]
    fn a_tab_session_hosts_html_rendering_while_it_lives(render_html: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                render_html,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            let while_open = crate::code::render::available(session_id());
            shutdown_interactive(handle).await;

            assert_eq!(while_open, render_html, "{RENDERS}");
            assert!(!crate::code::render::available(session_id()), "{RENDERS}");
        });
    }

    #[test_case(true ; "a_tab_opens_and_reports_it")]
    #[test_case(false ; "headless_fails_to_start")]
    fn a_history_that_fails_to_restore(open_on_restore_error: bool) {
        smol::block_on(async {
            let session = TestSession {
                history: vec![Message::user(PROMPT.into()), assistant(ANSWER)],
                duplicated_history: true,
                ..tab_session(TabRuntime {
                    open_on_restore_error,
                    ..TabRuntime::default()
                })
            };
            let spawned = session.try_spawn_with(false, None, None).await;
            if !open_on_restore_error {
                assert!(
                    spawned.is_err_and(|error| error.0.starts_with(RESTORE_FAILED)),
                    "{RESTORE_REPORTED}"
                );
                return;
            }
            let handle = spawned.unwrap();
            let InteractiveHandle {
                task,
                event_rx,
                queue,
                ..
            } = handle;
            // The session ends by itself, before anything could reach it.
            task.await;
            let errors: Vec<String> = iter::from_fn(|| event_rx.try_recv().ok())
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Error { message } => Some(message),
                    _ => None,
                })
                .collect();

            assert!(
                matches!(errors.as_slice(), [message] if message.starts_with(RESTORE_FAILED)),
                "{RESTORE_REPORTED}: {errors:?}"
            );
            assert!(
                matches!(queue.prompt(prompt(PROMPT)), Err(ControlError::Closed)),
                "{RESTORE_REPORTED}"
            );
            assert!(session.provider.models().is_empty(), "{RESTORE_REPORTED}");
        });
    }

    #[test_case(true ; "a_tab_gets_one")]
    #[test_case(false ; "headless_does_not")]
    fn a_tab_session_builds_its_task_host(task_host: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                task_host,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            let built = handle.task_host().is_some();
            shutdown_interactive(handle).await;

            assert_eq!(built, task_host, "{TASK_HOST}");
        });
    }

    #[test]
    fn the_handle_reads_what_the_sidecars_publish() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let system = handle.btw_prompt().load().system.clone();
            shutdown_interactive(handle).await;

            assert!(!system.is_empty(), "{PUBLISHED}");
        });
    }

    const CLIENT_RUN: u64 = 7;

    const NUMBERED: &str =
        "a run takes the id the runtime gives it, not the one it was queued under";

    const RECORD_KEPT: &str = "a session writes its record only when its client does not";

    const QUEUED_AFTER_RUN: &str = "what a client queues after a run must still run";

    #[test]
    fn a_run_takes_the_id_the_runtime_gives_it() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            handle.queue.sender().push(QueueItem::prepared(
                prompt(PROMPT),
                CLIENT_RUN,
                PromptAdmission::Queue,
                None,
            ));
            let run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_ne!(run, CLIENT_RUN, "{NUMBERED}");
        });
    }

    /// The TUI queues a `/compact` and a prompt typed after a run, and waits for each to drain.
    #[test]
    fn what_a_client_queues_after_a_run_still_runs() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                announce_drain: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            handle.queue.compact(None, None).unwrap();
            let compacted = within(QUEUED_AFTER_RUN, run_ended(&handle.event_rx)).await;
            within(QUEUED_AFTER_RUN, async {
                while !matches!(
                    handle
                        .event_rx
                        .recv_async()
                        .await
                        .expect(EVENTS_CLOSED)
                        .event,
                    AgentEvent::QueueDrained
                ) {}
            })
            .await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(QUEUED_AFTER_RUN, turn_run_id(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(compacted, DoneReason::EndTurn, "{QUEUED_AFTER_RUN}");
        });
    }

    /// What the session answered `request` with before the caller's next step, if it did.
    fn answered_at_once<T: Send + 'static>(
        handle: &InteractiveHandle,
        request: impl FnOnce(ControlReply<T>) -> GoalRequest,
    ) -> Option<T> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Goal(request(reply)).into())
            .unwrap();
        response.try_recv().ok()?.ok()
    }

    #[test_case(true, true ; "set_while_another_holds_its_record")]
    #[test_case(true, false ; "set_while_its_writer_stalls")]
    #[test_case(false, true ; "cleared_while_another_holds_its_record")]
    #[test_case(false, false ; "cleared_while_its_writer_stalls")]
    fn a_goal_change_never_waits_on_the_record(set: bool, record_held: bool) {
        const CHANGED_AT_ONCE: &str =
            "a goal set or cleared must never wait on the record or a save to answer";
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            handle.goal.set(GOAL).unwrap();
            let store = handle.store.upgrade().unwrap();
            let held = if record_held {
                Some(store.lock().await)
            } else {
                None
            };
            let paused = (!record_held).then(|| handle.writer.upgrade().unwrap().pause());

            let answered = if set {
                let admitted = answered_at_once(&handle, |reply| GoalRequest::Set {
                    condition: OTHER_GOAL.into(),
                    reply,
                });
                matches!(admitted, Some(GoalAdmission::Started { .. }))
            } else {
                answered_at_once(&handle, |reply| GoalRequest::Clear { reply })
                    .flatten()
                    .is_some()
            };
            handle.goal.clear();
            drop((held, paused));
            handle.written().await;
            let logged: Vec<String> = logged_goals(&session.state_dir)
                .into_iter()
                .map(|(_, condition, _)| condition)
                .collect();
            shutdown_interactive(handle).await;

            assert!(answered, "{CHANGED_AT_ONCE}");
            let expected: &[&str] = if set { &[GOAL, OTHER_GOAL] } else { &[GOAL] };
            assert_eq!(logged, expected, "{GOAL_SET_LOGGED}");
        });
    }

    #[test]
    fn a_stopped_task_takes_a_switch_for_its_next_continuation() {
        const STOPPED_TASK: &str = "stopped-task";
        const RETARGETED: &str = "a stopped task must keep a switch for its next continuation";
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            let history = handle.shares.subagent_history.clone();
            history.reserve(STOPPED_TASK).unwrap().complete(Vec::new());

            command(&handle, |reply| SessionCommand::Conversation {
                task_id: Some(STOPPED_TASK.into()),
                command: LiveCommand::Switch(Box::new(SettingsChange::thinking(
                    ThinkingConfig::Off,
                ))),
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            let switched = Some(StoredThinking::from(ThinkingConfig::Off));
            let held = history.snapshot().records()[STOPPED_TASK]
                .spec()
                .and_then(|spec| spec.thinking.clone());
            assert_eq!(held, switched, "{RETARGETED}");
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                stored.subagent_task_specs()[STOPPED_TASK].thinking,
                switched,
                "{RETARGETED}"
            );
        });
    }

    /// A running task whose lease already ended still holds a stopped record, so the answer
    /// is the runtime's own choice, not what the store reads afterwards.
    #[test_case(true ; "a_running_task_is_switched_live")]
    #[test_case(false ; "a_stopped_task_is_retargeted")]
    fn a_task_switch_answers_what_it_did(running: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            let history = handle.shares.subagent_history.clone();
            history.reserve(CHILD_TASK).unwrap().complete(Vec::new());
            let control = ConversationControl::default();
            if running {
                handle.task_conversations.observe(&Envelope {
                    event: AgentEvent::TextDelta {
                        text: ANSWER.into(),
                    },
                    subagent: Some(SubagentInfo {
                        control: Some(control.clone()),
                        ..child()
                    }),
                    run_id: CONTROL_RUN_ID,
                    task: None,
                });
            }

            let switched = command(&handle, |reply| SessionCommand::SwitchTask {
                task_id: CHILD_TASK.into(),
                change: Box::new(SettingsChange::thinking(ThinkingConfig::Off)),
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            let held = history.snapshot().records()[CHILD_TASK].spec().cloned();
            let expected = if running {
                TaskSwitched::Live
            } else {
                TaskSwitched::Retargeted(held.unwrap())
            };
            assert_eq!(switched, expected);
            assert_eq!(control.live.is_pending(), running);
        });
    }

    #[test]
    fn a_session_writes_its_record() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let stored = StoredSession::load(session_id(), &session.state_dir);
            assert!(!stored.unwrap().messages().is_empty(), "{RECORD_KEPT}");
        });
    }

    const REARM_KEPT_THE_BACKOFF: &str =
        "a prompt ends the save backoff, so a save still owed retries at once";

    const RUN_STARTS_MISSED: &str =
        "every subscribed reader sees each run start, beside the one consumer of run_rx";

    const OPENING_RUN_MISSED: &str =
        "a front end that subscribed before the session opened hears the resume it opens with";

    /// A prompt whose run never gets to save, refused after a stop failed, still ends the
    /// backoff of the save an earlier run owes, so that save goes through at once.
    #[test]
    fn a_prompt_ends_the_save_backoff() {
        smol::block_on(async {
            let reports = Broadcast::default();
            let received = reports.subscribe();
            let session = tab_session(TabRuntime {
                delivery_reports: reports,
                ..TabRuntime::default()
            });
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            SessionWriter::shared(&session.state_dir)
                .fail_next_save_sync(StorageError::Io(io::Error::other(EVENT_WRITE_FAILED)).into());
            responses.send(text_answer()).unwrap();
            let owed = within(REARM_KEPT_THE_BACKOFF, received.recv_async())
                .await
                .unwrap();
            handle.work_stop.latch.latch(true);
            let (held, release) = handle.pick_hold.arm();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(REARM_KEPT_THE_BACKOFF, held.recv_async())
                .await
                .unwrap();
            // Armed while the loop holds the prompt it picked, so the first wait it hears comes
            // after the loop refused that prompt and took up whatever was due.
            let idle = handle.idle_watch.arm();
            release.send(()).unwrap();
            within(REARM_KEPT_THE_BACKOFF, idle.recv_async())
                .await
                .unwrap();
            let saved = handle.saved_run.snapshot().1;
            let refused = iter::from_fn(|| handle.event_rx.try_recv().ok()).any(|envelope| {
                matches!(&envelope.event, AgentEvent::Error { message } if message.contains(STOP_FAILED_REFUSAL))
            });
            shutdown_interactive(handle).await;

            let attempt = match owed {
                DeliveryReport::Retrying { retry, .. } => Some(retry.attempt),
                _ => None,
            };
            assert_eq!(attempt, Some(1), "{RETRY_UNREPORTED}");
            assert!(refused, "{STOP_FAILURE_UNREPORTED}");
            assert!(saved.is_some(), "{REARM_KEPT_THE_BACKOFF}");
        });
    }

    const FLUSH_HELD_ON_THE_STOP: &str =
        "a record that fails lets the flush it was made for go while the background stops";

    const TOLD_BEFORE_THE_STOP: &str =
        "a record that fails is logged and told to clients before the background stop returns";

    const UNOPENABLE_STATE: &str = "not-a-state-dir";

    /// The forwarder's error for the failed record, then the loop's for the run it could not
    /// store.
    const ERRORS_WHILE_THE_STOP_HANGS: usize = 2;

    const MESSAGE_FIELD: &str = "message";

    /// The messages of every warning logged in the process.
    #[derive(Clone, Default)]
    struct Warnings(Arc<StdMutex<Vec<String>>>);

    impl Warnings {
        fn logged(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Visit for Warnings {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            if field.name() == MESSAGE_FIELD {
                self.0.lock().unwrap().push(format!("{value:?}"));
            }
        }
    }

    impl Subscriber for Warnings {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() == Level::WARN
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &TracingEvent<'_>) {
            event.record(&mut self.clone());
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    /// The loop asks the forwarder to record the run before staging it. A record that fails
    /// there is logged and told to clients at once, and stops the background. A stop that
    /// never returns still lets the loop's ask go, so the loop goes on to stage the run.
    #[test]
    fn a_failed_record_lets_its_flush_go_while_the_background_stop_hangs() {
        let warnings = Warnings::default();
        tracing::subscriber::set_global_default(warnings.clone()).unwrap();
        smol::block_on(async {
            let hold = Arc::new(ForwardHold::default());
            hold.arm();
            let mut session = TestSession::new(false);
            session.tab.forward_hold = Some(hold);
            let (responses, answers) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answers);
            let unopenable = session._temp.path().join(UNOPENABLE_STATE);
            fs::write(&unopenable, PROMPT).unwrap();
            let handle = session.spawn_session(true).await;
            let stops = handle
                .background
                .as_ref()
                .expect(NO_RUNTIME)
                .hold_stops()
                .await;
            let store = handle.store.upgrade().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let state = {
                let mut held = store.lock().await;
                let record = held.as_mut().unwrap();
                record.database = None;
                mem::replace(&mut record.dir, StateDir::from_path(unopenable))
            };
            responses.send(text_answer()).unwrap();

            let errors = within(FLUSH_HELD_ON_THE_STOP, async {
                let mut errors = Vec::new();
                while errors.len() < ERRORS_WHILE_THE_STOP_HANGS {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::Error { message } = envelope.event {
                        errors.push(message);
                    }
                }
                errors
            })
            .await;
            let logged = warnings.logged();
            store.lock().await.as_mut().unwrap().dir = state;
            drop(store);
            drop(stops);
            shutdown_interactive(handle).await;

            assert!(
                errors.iter().all(|error| error.starts_with(PERSIST_FAILED)),
                "{TOLD_BEFORE_THE_STOP}: {errors:?}"
            );
            assert!(
                logged.iter().any(|message| message == RECORD_FAILED)
                    && !logged.iter().any(|message| message == BACKGROUND_STOPPED),
                "{TOLD_BEFORE_THE_STOP}: {logged:?}"
            );
        });
    }

    #[test_case(true ; "beside_the_run_rx_consumer")]
    #[test_case(false ; "without_background_delivery")]
    fn every_reader_of_run_starts_sees_each_run(background: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn_session(background).await;
            let readers = [handle.run_starts.subscribe(), handle.run_starts.subscribe()];
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let consumed = handle.run_rx.try_iter().count();
            shutdown_interactive(handle).await;

            let seen = readers.map(|reader| reader.try_iter().count());
            assert_eq!(seen, [1, 1], "{RUN_STARTS_MISSED}");
            assert_eq!(consumed, usize::from(background), "{RUN_STARTS_MISSED}");
        });
    }

    #[test]
    fn a_reader_of_the_tabs_run_starts_hears_the_resume_the_session_opens_with() {
        smol::block_on(async {
            let tab = TabRuntime::default();
            let reader = tab.run_starts.subscribe();
            let session = TestSession {
                history: vec![Message::user(PROMPT.into())],
                tab,
                ..TestSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(true).await;
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let started: Vec<_> = reader.try_iter().map(|run| run.started_by).collect();
            assert_eq!(started, [Some(StartedBy::Resume)], "{OPENING_RUN_MISSED}");
        });
    }

    const DISPLAYED_UNANNOUNCED: &str =
        "a prompt its client already shows runs without being announced as consumed";

    const RUN_FAILED: &str = "the run failed";

    const PAUSED_AFTER_FAILURE: &str =
        "a failed run pauses the queue only while a controller gates the session's turns";

    const ROUTE_SELECTED: &str = "a prompt nobody wrote takes the selected route";

    const COMMITTED_MODEL_ID: &str = "claude-committed";

    /// An input nobody wrote, as a client queues a wake. With no preamble it only wakes the
    /// conversation for its peers.
    fn wake(preamble: Vec<Message>) -> AgentInput {
        AgentInput {
            preamble,
            ..prompt("")
        }
    }

    #[test]
    fn a_prompt_its_client_already_shows_runs_unannounced() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            handle
                .queue
                .sender()
                .push(displayed(prompt(PROMPT), handle.cancels.min_run_id()));
            let mut announced = false;
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                match envelope.event {
                    AgentEvent::QueueItemConsumed { .. }
                    | AgentEvent::QueueBatchConsumed { .. } => {
                        announced = true;
                    }
                    AgentEvent::Done { .. } if envelope.subagent.is_none() => break,
                    AgentEvent::Error { message } => panic!("turn failed: {message}"),
                    _ => {}
                }
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT],
                "{DISPLAYED_UNANNOUNCED}"
            );
            assert!(!announced, "{DISPLAYED_UNANNOUNCED}");
        });
    }

    /// Only a controller that gates the session's turns lifts the pause a failed run leaves, so
    /// the queue pauses only while one does: its next turn waits once the controller lets it go.
    #[test_case(false ; "without_a_gating_controller_the_queue_runs_on")]
    #[test_case(true ; "a_gating_controller_finds_it_paused")]
    fn a_failed_run_pauses_the_queue_for_a_gating_controller(gated: bool) {
        smol::block_on(async {
            let session = TestSession::new(false);
            session
                .provider
                .errors
                .lock()
                .unwrap()
                .push(AgentError::Config {
                    message: RUN_FAILED.into(),
                });
            let handle = session.spawn().await;
            let controller = gated.then(ControllerId::generate);
            if let Some(controller) = controller {
                handle.queue.allow_next_turn(controller, true);
            }
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.sender().set_paused(false);
            while !matches!(
                handle
                    .event_rx
                    .recv_async()
                    .await
                    .expect(EVENTS_CLOSED)
                    .event,
                AgentEvent::Error { .. }
            ) {}
            let mut rewound = rewind_when_settled(&handle).await;
            if let Some(controller) = controller {
                handle.queue.allow_next_turn(controller, true);
                rewound = rewind_when_settled(&handle).await;
            }
            shutdown_interactive(handle).await;

            let prompts = session.provider.user_prompts();
            if gated {
                assert_eq!(prompts, [PROMPT], "{PAUSED_AFTER_FAILURE}");
                assert!(
                    matches!(rewound, Err(RewindError::PromptsWaiting)),
                    "{PAUSED_AFTER_FAILURE}"
                );
            } else {
                assert_eq!(prompts, [PROMPT, SECOND_PROMPT], "{PAUSED_AFTER_FAILURE}");
            }
        });
    }

    #[cfg(unix)]
    const PICKED_AS_PEER: &str =
        "a peer wake a tab's runtime picked asks no model once its messages are taken";

    /// A tab's runtime picks a peer wake, and its messages are gone before the run takes them
    /// in.
    #[cfg(unix)]
    #[test]
    fn a_peer_wake_a_tabs_runtime_picked_runs_as_one() {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
            let session = TestSession {
                peer_host: Some(Arc::clone(&host)),
                messaging: MessagingConfig {
                    inbound: caudra_config::InboundPolicy::Accept,
                    ..MessagingConfig::default()
                },
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let (held, release) = handle.pick_hold.arm();
            let sender = host
                .register(PeerDescriptor {
                    session_id: SessionId::generate(),
                    name: PEER_REQUEST.into(),
                    cwd,
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound: caudra_config::InboundPolicy::Auto,
                    blocked: false,
                    busy: false,
                })
                .unwrap();
            let target = sender
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .find(|peer| peer.cwd == session.project)
                .expect(PICKED_AS_PEER)
                .target;
            sender
                .send_named(
                    &target,
                    PEERED,
                    None,
                    false,
                    RequestIdentity::call(PEER_REQUEST),
                )
                .await
                .unwrap();
            within(TURN_NEVER_ENDED, held.recv_async()).await.unwrap();
            handle
                .peer()
                .current()
                .and_then(|peer| peer.claim())
                .expect(PICKED_AS_PEER)
                .commit();
            release.send(()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true], "{PICKED_AS_PEER}");
            assert!(
                session.provider.requests.lock().unwrap().is_empty(),
                "{PICKED_AS_PEER}"
            );
        });
    }

    #[test]
    fn a_prompt_nobody_wrote_takes_the_selected_route() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            let shares = handle.shares();
            let slot = |id: &str| {
                let current = shares.model_slot.load_full();
                let mut model = current.model.clone();
                model.id = id.into();
                Arc::new(ModelSlot {
                    model,
                    provider: Arc::clone(&current.provider),
                    home: None,
                })
            };
            shares.effective_model_slot.store(slot(COMMITTED_MODEL_ID));
            shares.model_slot.store(slot(SELECTED_MODEL_ID));
            handle
                .queue
                .prompt(wake(vec![Message::observation(PROMPT.into())]))
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.models(),
                [SELECTED_MODEL_ID],
                "{ROUTE_SELECTED}"
            );
        });
    }

    const FOLLOWS_THE_SWITCH: &str =
        "work outside a tab's turns runs on the model the tab switched its slot to";

    const PICK_KEPT: &str = "a model a tab picks while a run streams outlasts the run";

    const COMPACTS_ON_PICK: &str =
        "a compaction between runs summarizes on the model the tab picked";

    /// A tab session over `session`'s provider that hands over its model slot, and the slot.
    fn slotted(mut session: TestSession) -> (TestSession, Arc<ArcSwap<ModelSlot>>) {
        let slot = Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: session.model.clone(),
            provider: Arc::clone(&session.provider) as Arc<dyn Provider>,
            home: None,
        }));
        session.tab.model = Some(Arc::clone(&slot));
        (session, slot)
    }

    #[test]
    fn a_tabs_task_host_follows_the_model_it_switched_to() {
        smol::block_on(async {
            let (session, slot) = slotted(tab_session(TabRuntime {
                task_host: true,
                ..TabRuntime::default()
            }));
            let handle = session.spawn().await;
            let shares = handle.shares();
            shares.effective_model_slot.store(picked(&slot));
            let task_host = shares.task_host.clone().unwrap();
            let followed = (task_host.model)().1.id.clone();
            shutdown_interactive(handle).await;

            assert_eq!(followed, SELECTED_MODEL_ID, "{FOLLOWS_THE_SWITCH}");
        });
    }

    #[test]
    fn a_model_a_tab_picks_while_a_run_streams_outlasts_the_run() {
        smol::block_on(async {
            let (session, slot) = slotted(tab_session(TabRuntime::default()));
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, session.started.recv_async())
                .await
                .unwrap();
            slot.store(picked(&slot));
            respond
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(slot.load().model.id, SELECTED_MODEL_ID, "{PICK_KEPT}");
        });
    }

    #[test]
    fn a_compaction_summarizes_on_the_model_a_tab_picked() {
        smol::block_on(async {
            let (session, slot) = slotted(tab_session(TabRuntime::default()));
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            slot.store(picked(&slot));
            handle.queue.compact(None, None).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.models().last().map(String::as_str),
                Some(SELECTED_MODEL_ID),
                "{COMPACTS_ON_PICK}"
            );
        });
    }

    const SHARED: &str = "a tab reads what the session's loop holds now";

    const SHARED_TASK: &str = "task-shared";

    const SWAPPED_CONVERSATION: &str = "A conversation the client swapped in.";

    const SWAPPED_MODEL_SPEC: &str = "anthropic/claude-swapped";

    const SWAPPED_PROFILE: &str = "review";

    const SWAPPED_PROFILE_BODY: &str = "Review every change twice.";

    const SWAPPED_INSTRUCTIONS: &str = "Instructions of the other root.";

    #[test]
    fn a_tab_reads_what_its_sessions_turn_left() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let handle = session.spawn().await;
            let shares = handle.shares();
            shares
                .subagent_history
                .reserve(SHARED_TASK)
                .unwrap()
                .complete(vec![Message::user(PROMPT.into())]);
            handle
                .queue
                .prompt(AgentInput {
                    mode: AgentMode::ReadOnly,
                    ..prompt(PROMPT)
                })
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let history = format!("{:?}", shares.history.load().messages);
            assert!(history.contains(PROMPT), "{SHARED}: {history}");
            assert_eq!(
                *shares.execution_mode.load_full(),
                AgentMode::ReadOnly,
                "{SHARED}"
            );
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert!(
                stored.subagent_messages().contains_key(SHARED_TASK),
                "{SHARED}"
            );
        });
    }

    #[test]
    fn a_tab_shares_the_locks_and_the_mail_of_its_sessions_tools() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                task_host: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            let shares = handle.shares();
            handle
                .queue
                .allow_automatic_runs(ControllerId::generate(), false, None);
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            let mail_waits = shares
                .mailbox
                .as_ref()
                .is_some_and(SessionMailbox::wake_pending);
            shutdown_interactive(handle).await;

            let task_host = shares.task_host.unwrap();
            assert!(
                Arc::ptr_eq(&shares.path_locks, &task_host.path_locks),
                "{SHARED}"
            );
            assert!(mail_waits, "{SHARED}");
        });
    }

    enum Swapped {
        History,
        Profile,
        Local,
    }

    #[test_case(Swapped::History ; "history")]
    #[test_case(Swapped::Profile ; "profile")]
    #[test_case(Swapped::Local ; "local")]
    fn a_client_swap_is_taken_up_before_the_runs_behind_its_boundary(swapped: Swapped) {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join("AGENTS.md"), SWAPPED_INSTRUCTIONS).unwrap();
            let handle = session.spawn().await;
            let swap = match swapped {
                Swapped::History => Swap::History {
                    history: History::new(vec![Message::user(SWAPPED_CONVERSATION.into())]),
                    model: Some(Arc::new(ModelSlot {
                        model: Model::from_spec(SWAPPED_MODEL_SPEC).unwrap(),
                        provider: session.provider.clone(),
                        home: None,
                    })),
                },
                Swapped::Profile => Swap::Profile(Some(Arc::new(SystemPromptProfile::builtin(
                    SWAPPED_PROFILE,
                    CONTROL_LABEL,
                    SWAPPED_PROFILE_BODY.into(),
                    SWAPPED_PROFILE,
                )))),
                Swapped::Local => Swap::Local {
                    cwd: other.clone(),
                    mcp: None,
                },
            };
            let shares = handle.shares();
            let boundary = handle.cancels.open_boundary();
            let installed = Arc::new(AtomicBool::new(false));
            shares
                .swaps
                .send(BoundarySwap {
                    boundary,
                    swap,
                    changes: None,
                    runtimes: Some(SwapRuntimes {
                        background: None,
                        install: Box::new({
                            let installed = Arc::clone(&installed);
                            move || installed.store(true, Ordering::Release)
                        }),
                    }),
                })
                .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            let cwd = handle.events.snapshot().cwd;
            shutdown_interactive(handle).await;

            assert_eq!(run, boundary, "{SWAP_TAKEN}");
            assert!(installed.load(Ordering::Acquire), "{SWAP_TAKEN}");
            let said = last_request_texts(&session);
            let system = session.provider.systems.lock().unwrap().last().cloned();
            let system = system.unwrap_or_default();
            match swapped {
                Swapped::History => {
                    assert!(
                        said.iter().any(|text| text == SWAPPED_CONVERSATION),
                        "{said:?}"
                    );
                    assert_eq!(
                        shares.effective_model_slot.load().model.spec(),
                        SWAPPED_MODEL_SPEC,
                        "{SWAP_TAKEN}"
                    );
                }
                Swapped::Profile => assert!(system.contains(SWAPPED_PROFILE_BODY), "{system}"),
                Swapped::Local => {
                    assert!(
                        system.contains(SWAPPED_INSTRUCTIONS)
                            || said.iter().any(|text| text.contains(SWAPPED_INSTRUCTIONS)),
                        "{said:?}"
                    );
                    assert_eq!(cwd, Some(other), "{SWAP_TAKEN}");
                }
            }
        });
    }

    const PROFILE_UNFOLLOWED: &str = "a tab reads the profile the session's next turn builds from";
    const EDITED_PROFILE_BODY: &str = "the swapped profile, as edited since";

    fn swapped_profile(body: &str) -> Arc<SystemPromptProfile> {
        Arc::new(SystemPromptProfile::builtin(
            SWAPPED_PROFILE,
            CONTROL_LABEL,
            body.into(),
            SWAPPED_PROFILE,
        ))
    }

    #[test]
    fn the_profile_a_tab_reads_follows_the_sessions_swaps_and_settings() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn().await;
            let settings = handle.shares().settings.clone();
            let body = || settings.profile().map(|profile| profile.body().to_owned());

            hand_over(
                &handle,
                Swap::Profile(Some(swapped_profile(SWAPPED_PROFILE_BODY))),
            )
            .await;
            let swapped = body();
            settings.publish(SessionSettings {
                config: session.config(),
                prompt_profiles: Arc::new(PromptProfileCatalog::default())
                    .keeping(Some(&swapped_profile(EDITED_PROFILE_BODY))),
                mcp: None,
            });
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            let adopted = body();
            shutdown_interactive(handle).await;

            assert_eq!(
                swapped.as_deref(),
                Some(SWAPPED_PROFILE_BODY),
                "{PROFILE_UNFOLLOWED}"
            );
            assert_eq!(
                adopted.as_deref(),
                Some(EDITED_PROFILE_BODY),
                "{PROFILE_UNFOLLOWED}"
            );
        });
    }

    const OPENED_WITHOUT_BACKGROUND: &str =
        "a session whose background tasks cannot start opens without them";

    const BACKGROUND_RECOVERED: &str =
        "the session's readers follow the background tasks a later boundary started";

    const LOST_RESULT_RECOVERED: &str =
        "an open recovers a task result an earlier build lost and lets its held wakes go";

    const LOST_TASK: &str = "lost-result-task";

    const LOST_INVOCATION: &str = "lost-result-invocation";

    const LOST_REPLY: &str = "the reply the earlier build never delivered";

    #[test]
    fn readers_follow_background_tasks_a_boundary_recovered_and_keep_them_afterward() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let refused = Refuse::next();
            let handle = session.spawn_session(true).await;
            drop(refused);
            let readers = handle.resources.clone();
            let opened_without = handle.background.is_none() && readers.load().background.is_none();

            hand_over(&handle, Swap::Profile(None)).await;
            let recovered = readers.load().background.clone();
            hand_over(&handle, Swap::Profile(None)).await;
            let kept = readers.load().background.clone();
            shutdown_interactive(handle).await;

            assert!(opened_without, "{OPENED_WITHOUT_BACKGROUND}");
            let recovered = recovered.expect(BACKGROUND_RECOVERED);
            assert!(
                kept.is_some_and(|kept| kept.same_runtime(&recovered)),
                "{BACKGROUND_RECOVERED}"
            );
        });
    }

    /// A finished background task whose result an earlier build lost, left running, with the
    /// wakes it held for that without a reason.
    fn lost_result(store: &mut SessionStore) {
        store.subagent_history = SubagentHistoryStore::seeded(HashMap::from([(
            LOST_TASK.to_owned(),
            Arc::new(vec![Message::user(PROMPT.into()), assistant(LOST_REPLY)]),
        )]));
        store.session.meta.automatic_wakes_suppressed = true;
        store.session.meta.wakes_suppressed_reason = None;
        store.save().unwrap();
        SessionDatabase::open(&store.dir)
            .unwrap()
            .save_background_task_runtime(
                session_id(),
                &TaskRecord {
                    payload: Default::default(),
                    owner: Default::default(),
                    created_at: 0,
                    updated_at: 0,
                    sequence: 1,
                    task_id: LOST_TASK.into(),
                    invocation_id: LOST_INVOCATION.into(),
                    root_call_id: LOST_TASK.into(),
                    generation: 1,
                    state: "running".into(),
                    background: true,
                    receipt_accepted: true,
                    mode: "build".into(),
                    request: serde_json::json!({"call_id": LOST_TASK, "label": LOST_TASK}),
                    outcome: None,
                    output_ref: None,
                    spec: Value::Null,
                    events: Vec::new(),
                },
                &TranscriptWrite::Save(StoredTranscript::new("[]").unwrap()),
                &RuntimeRetry::new(None, &|| false),
            )
            .unwrap();
    }

    #[test]
    fn an_open_recovers_a_lost_task_result_and_lets_the_wakes_held_for_it_go() {
        smol::block_on(async {
            let session = TestSession {
                seed_store: Some(lost_result),
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let (work, _) = handle.restored.take().expect(LOST_RESULT_RECOVERED);
            shutdown_interactive(handle).await;
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;

            assert_eq!(
                work.recovered,
                vec![LOST_TASK.to_owned()],
                "{LOST_RESULT_RECOVERED}"
            );
            assert!(
                work.jobs.iter().all(|job| job.task_id != LOST_TASK),
                "{LOST_RESULT_RECOVERED}"
            );
            assert!(!meta.automatic_wakes_suppressed, "{LOST_RESULT_RECOVERED}");
        });
    }

    const TAB_PERMISSIONS: &str =
        "a tab's session checks with the permissions the tab set up, leaving them as set";

    const TAB_MODEL: &str = "a tab's session runs on the model slot the tab holds";

    const TAB_MODEL_SPEC: &str = "anthropic/claude-tab";

    #[test_case(true ; "a_tab_hands_its_own")]
    #[test_case(false ; "headless_builds_its_own")]
    fn a_session_checks_with_the_permissions_its_tab_set_up(handed: bool) {
        smol::block_on(async {
            let tab_permissions = Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                PathBuf::new(),
                Arc::default(),
            ));
            let set_up = tab_permissions.mode();
            let session = tab_session(TabRuntime {
                permissions: handed.then(|| Arc::clone(&tab_permissions)),
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            let checks_with = Arc::clone(&handle.permissions);
            shutdown_interactive(handle).await;

            assert_eq!(
                Arc::ptr_eq(&checks_with, &tab_permissions),
                handed,
                "{TAB_PERMISSIONS}"
            );
            let (mode, expected) = if handed {
                (tab_permissions.mode(), set_up)
            } else {
                (checks_with.mode(), PermissionMode::Yolo)
            };
            assert_eq!(mode, expected, "{TAB_PERMISSIONS}");
        });
    }

    #[test]
    fn a_session_runs_on_the_model_slot_its_tab_holds() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let provider: Arc<dyn Provider> = session.provider.clone();
            let slot = |model: &Model| {
                Arc::new(ModelSlot {
                    model: model.clone(),
                    provider: Arc::clone(&provider),
                    home: None,
                })
            };
            let tab_slot = Arc::new(ArcSwap::new(slot(&session.model)));
            let session = TestSession {
                tab: TabRuntime {
                    model: Some(Arc::clone(&tab_slot)),
                    ..TabRuntime::default()
                },
                ..session
            };
            let handle = session.spawn().await;
            let shares = handle.shares();
            let model = Model::from_spec(TAB_MODEL_SPEC).unwrap();
            tab_slot.store(slot(&model));
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(Arc::ptr_eq(&shares.model_slot, &tab_slot), "{TAB_MODEL}");
            assert_eq!(session.provider.models(), [model.id], "{TAB_MODEL}");
        });
    }

    const TAB_STATE: &str = "a tab's session runs its tools on the state the tab holds";

    const TAB_RECORDER: &str =
        "each run records with the recorder its tab's slot holds as the run starts";

    const RESTORED_ONCE: &str = "what a session restored cut off is taken once";

    const TAB_BASH_LINES: usize = 17;

    const OPEN_CALL: &str = "open-call";

    #[test_case(true ; "a_tab_hands_its_own")]
    #[test_case(false ; "headless_makes_its_own")]
    fn a_session_runs_its_tools_on_the_state_its_tab_holds(handed: bool) {
        smol::block_on(async {
            let locks = PathLocks::fresh();
            let lines = ToolOutputLines {
                bash: TAB_BASH_LINES,
                ..ToolOutputLines::default()
            };
            let tab_resources = SessionResourceSlot::new(SessionReadResources {
                history: SharedHistory::default(),
                answers: Arc::default(),
                background: None,
            });
            let session = tab_session(TabRuntime {
                path_locks: handed.then(|| Arc::clone(&locks)),
                tool_output_lines: if handed {
                    lines
                } else {
                    ToolOutputLines::default()
                },
                resources: handed.then(|| tab_resources.clone()),
                task_host: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn().await;
            let shares = handle.shares();
            let resources = handle.resources.clone();
            shutdown_interactive(handle).await;

            let task_host = shares.task_host.unwrap();
            assert_eq!(
                Arc::ptr_eq(&task_host.path_locks, &locks),
                handed,
                "{TAB_STATE}"
            );
            assert_eq!(task_host.tool_output_lines == lines, handed, "{TAB_STATE}");
            assert!(
                Arc::ptr_eq(&resources.load().history, &shares.history),
                "{TAB_STATE}"
            );
            assert_eq!(
                Arc::ptr_eq(&tab_resources.load().history, &shares.history),
                handed,
                "{TAB_STATE}"
            );
        });
    }

    #[test]
    fn each_run_records_with_the_recorder_its_tab_slot_holds() {
        smol::block_on(async {
            let session = TestSession::new(false);
            let changes = Arc::new(FakeChanges::default());
            let opened = changes.recorder(&session.project);
            let swapped = changes.recorder(&session.project);
            let slot: RecorderSlot = Arc::new(ArcSwapOption::from(Some(Arc::new(opened.clone()))));
            let session = TestSession {
                tab: TabRuntime {
                    changes: Some(Arc::clone(&slot)),
                    ..TabRuntime::default()
                },
                ..session
            };
            let handle = session.spawn().await;
            slot.store(Some(Arc::new(swapped.clone())));
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!((opened.runs(), swapped.runs()), (0, 1), "{TAB_RECORDER}");
        });
    }

    #[test]
    fn a_session_hands_what_it_restored_cut_off_to_one_reader() {
        smol::block_on(async {
            let session = TestSession {
                history: vec![
                    Message::user(PROMPT.into()),
                    Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            OPEN_CALL,
                            TODOWRITE_TOOL_NAME,
                            serde_json::json!({}),
                        )],
                        ..Default::default()
                    },
                ],
                resume_interrupted: ResumeInterrupted::Off,
                ..TestSession::new(false)
            };
            let handle = session.spawn_session(true).await;
            let first = handle.restored.take();
            let again = handle.restored.take();
            shutdown_interactive(handle).await;

            let (_, dangling) = first.expect(RESTORED_ONCE);
            let closed: Vec<&str> = dangling.iter().map(|call| call.call_id.as_str()).collect();
            assert_eq!(closed, [OPEN_CALL], "{RESTORED_ONCE}");
            assert!(again.is_none(), "{RESTORED_ONCE}");
        });
    }

    const NO_BACKGROUND: &str = "a tab that asks for no background tasks must start without them";

    const HANDED_STORAGE: &str =
        "an attached session must keep its record where its front end keeps it";

    #[cfg(unix)]
    const HANDED_PEER_TOOLS: &str = "a session handed a peer host must reach its peers from `code`, never declaring the peer tools";

    #[cfg(unix)]
    const OWN_PEER: &str = "a session handed a peer host must register one peer of its own";

    #[test_case(true ; "a_tab_without_them")]
    #[test_case(false ; "the_hosts_default")]
    fn a_tab_can_start_its_session_without_background_tasks(without_background: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                without_background,
                ..TabRuntime::default()
            });
            let handle = session.spawn_session(true).await;
            let started = handle.background.is_some();
            shutdown_interactive(handle).await;

            assert_eq!(started, !without_background, "{NO_BACKGROUND}");
        });
    }

    #[test]
    fn an_attached_session_keeps_its_record_where_its_front_end_keeps_it() {
        smol::block_on(async {
            let session = TestSession {
                handed: true,
                ..TestSession::new(false)
            };
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let stored = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            assert!(
                format!("{:?}", stored.messages()).contains(PROMPT),
                "{HANDED_STORAGE}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_session_handed_a_peer_host_registers_its_peer_and_reaches_it_from_code() {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
            let registry = ToolRegistry::default();
            crate::tools::native::register(&registry).unwrap();
            let session = TestSession {
                registry: Arc::new(registry),
                peer_host: Some(Arc::clone(&host)),
                handed: true,
                ..TestSession::new(false)
            };
            let descriptor = |session_id, name: &str, cwd: PathBuf| PeerDescriptor {
                session_id,
                name: name.into(),
                cwd,
                mode: AgentMode::Build,
                permission_mode: PermissionMode::Ask,
                inbound: caudra_config::InboundPolicy::Auto,
                blocked: false,
                busy: false,
            };
            let handle = session.spawn().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let observer = host
                .register(descriptor(SessionId::generate(), PEER_REQUEST, cwd))
                .unwrap();
            let listed = observer
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .filter(|listed| listed.cwd == session.project)
                .count();
            shutdown_interactive(handle).await;

            let tools = session.provider.tools.lock().unwrap();
            let offered = |name: &str| {
                tools[0]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|tool| tool["name"] == name)
            };
            assert!(offered(CODE_TOOL_NAME), "{HANDED_PEER_TOOLS}");
            let definitions = session.registry.definitions_split(
                &Vars::new(),
                &DescriptionContext {
                    filter: &ToolFilter::All,
                    audience: ToolAudience::MAIN,
                    permissions: None,
                    space: None,
                },
                false,
            );
            for &name in PEER_TOOL_NAMES {
                assert!(
                    definitions.hosted.iter().any(|hosted| hosted == name) && !offered(name),
                    "{HANDED_PEER_TOOLS}: {name}"
                );
            }
            assert_eq!(listed, 1, "{OWN_PEER}");
        });
    }

    #[cfg(unix)]
    const HOLD_TOLD: &str = "a front end's hold must reach the session's peer";

    #[cfg(unix)]
    #[test]
    fn a_session_takes_the_work_of_its_consumer_groups() {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = group_member(&source, false);
            let handle = session.spawn().await;
            source.publish().await;
            within(GROUP_WORK_TAKEN, session.started.recv_async())
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            let requests = session.provider.requests.lock().unwrap();
            assert!(
                format!("{:?}", requests[0]).contains(crate::peers::TEST_WORK_TEXT),
                "{GROUP_WORK_TAKEN}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_front_end_hold_reaches_the_sessions_peer() {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let hold = PeerHold::default();
            let mut session = group_member(&source, false);
            session.tab.peer_hold = Some(hold.clone());
            let handle = session.spawn().await;
            let peer = handle.peer().current().expect(HOLD_TOLD);
            for blocked in [true, false] {
                hold.set(blocked, false);
                within(
                    HOLD_TOLD,
                    told(&peer, |descriptor| descriptor.blocked == blocked),
                )
                .await;
            }
            shutdown_interactive(handle).await;
        });
    }
}
