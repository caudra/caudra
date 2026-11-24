//! The host a test's tabs open their sessions on, as a running TUI opens them on its embedded
//! host, and what a tab hands it.

use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::net::Shutdown;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
#[cfg(unix)]
use std::thread;
use std::time::Instant;

use arc_swap::{ArcSwap, ArcSwapOption};
#[cfg(unix)]
use caudra_acp::AttachedSession;
#[cfg(unix)]
use caudra_acp::NativeReads;
#[cfg(unix)]
use caudra_acp::native::{LinkControllers, NativeLink, OperationIds, attach};
use caudra_acp::{
    AcpAccounts, AcpHost, AcpParams, AcpRuntime, AcpRuntimeGuard, Open, SharedMcp, TabAutomations,
    TabChannel, TabMcp, TabParams,
};
#[cfg(unix)]
use caudra_acp::{ConnectionPolicy, PolicySource, RemotePolicy};
use caudra_agent::AgentMode;
use caudra_agent::agent::aside::{AsideThread, SessionAsides};
use caudra_agent::agent::task_runner::WorkflowHostContext;
use caudra_agent::automation::catalog::Frontend;
#[cfg(unix)]
use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::context::{ContextStore, RequestPrefix};
use caudra_agent::headless::{AdoptionPolicy, PickHold, TabRuntime};
use caudra_agent::learning::LearnerHandle;
use caudra_agent::memory::compactor::Ledger;
use caudra_agent::peers::PeerHost;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::session::control::{
    AgentCommand, AutomationControl, AutomationFuture, ControlCapabilities, ControlError,
    ControlReply, RunControl, SessionCommand, SessionControl, SessionController, SessionRequest,
    TaskControl, TaskFuture, TaskOperation, TaskTarget, UnsupportedControl, WorkflowControl,
    WorkflowFuture,
};
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session::turn::ModelSlot;
use caudra_agent::session::{
    PlanEntry, RunCancels, SessionAutomations, SessionEvents, SessionResourceSlot, SessionRuntimes,
};
use caudra_agent::task_guidance::GuidanceEnd;
use caudra_agent::tools::{PathLocks, ToolRegistry};
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentConfig, AgentEvent, AnswerBroker, CancelMap, Envelope, GoalHandle, McpConfigErrors,
    McpHandle, SharedHistory, SubagentHistoryStore,
};
use caudra_automation::request::{AutomationRequest, SessionSignal};
use caudra_providers::provider::Provider;
use caudra_providers::{CacheKey, Model, ThinkingConfig, Timeouts};
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SessionRef};
#[cfg(unix)]
use caudra_storage::sessions::PermissionMode;
use caudra_storage::sessions::SessionLease;
#[cfg(unix)]
use caudra_storage::sessions::StoredMode;
use caudra_workflow::WorkflowRequest;
use flume::{Receiver, RecvTimeoutError, Sender};
#[cfg(unix)]
use smol::net::unix::UnixStream;

use crate::agent::{AgentHandles, SharedBtwPrompt};
use crate::app::App;
use crate::components::test_model;
use crate::event_loop::LoopAsks;
use crate::{AppSession, TabOpener};

const TABS_ONLY: &str = "a test host opens only the sessions its tabs hand it";
const NO_ASIDES: &str = "the app must ask a test's runtime its side questions";
const HOST_STOPPED: &str = "the test's host stopped";
#[cfg(unix)]
const REMOTE_CONTROLLER: &str = "a tab of another process";
#[cfg(unix)]
const UNNAMED_SESSION: &str = "the host opened a session it named nothing";
/// Picks how a test's tabs reach the sessions they show: [`NATIVE_HOST`] has the host own each
/// and the tab join it across a native channel, anything else hands the tab its slot in place.
#[cfg(unix)]
const HOST_ENV: &str = "CAUDRA_UI_TEST_HOST";
#[cfg(unix)]
const NATIVE_HOST: &str = "native";
/// Why a test keeps its tabs in place under [`NATIVE_HOST`], by the ruling that keeps it there.
#[cfg(unix)]
const RESTORE: &str = "R-6RESTORE: the wire refuses restoring a joined tab's session (respawn, \
    rewind, revert, reset, a new session in the tab), which only a tab running it can restart";
#[cfg(unix)]
const SETTINGS: &str = "R-6RESTORE: the host builds a joined session's prompt from its own \
    settings and profiles, which a tab's reload never reaches";
#[cfg(unix)]
const CONTROLLER: &str = "R-6RESTORE: other controllers reach a joined tab's session on the \
    host, which labels each by its link, never through the tab's loop as these rows drive them. \
    The host labels a joined tab's own answers by its link too, where the native-wins rows \
    expect the tab's user. \
    The prepared-prompt rows stay for that label and the mode, level and speed the host resolves \
    itself (S4): R-6PREAMBLE's native pins \
    a_joined_tabs_prepared_prompt_keeps_its_preamble_and_mcp_prompt and \
    a_capped_link_refuses_a_joined_tabs_mcp_prompt_but_not_its_preamble cover the preamble and \
    the MCP prompt on the joined path. \
    R-6FORKROWS: since R-6PRIVACY a joined tab publishes nothing, so no hub controller sends a \
    fork through a joined tab's copy. The tab's own user forks a joined tab on its host, pinned by \
    a_fork_the_host_made_opens_in_a_remote_tab_with_its_draft_and_warning, \
    a_remote_tab_forks_on_its_host_and_says_why_the_host_refused and \
    a_fork_across_a_link_runs_on_a_host_that_runs_its_forks";
#[cfg(unix)]
const TAKEOVER: &str = "R-6TAKEOVER: a joined tab's session already runs on the server, so it \
    has nothing to move or release";
#[cfg(unix)]
const DRAFT: &str = "R-6SAVE: only the tab that opened the session saves its client state and \
    drops its record while empty, so a joined tab's draft never lands in the saved record, and \
    its host keeps the record however empty. The host's record keeps the mode a joined tab picks \
    (a_picked_mode_reaches_the_record_its_session_runs_under)";
#[cfg(unix)]
const QUEUED_PROMPTS: &str = "R-6QUEUEDCTL: a joined tab's copy refuses a controller placing, \
    reading, sending on or taking over its queued prompts, and a plan choice, as lane B's remote \
    tab does (a_remote_tab_offers_its_queue_but_not_its_queued_prompts, \
    a_remote_tab_refuses_a_controller_the_queued_prompts_it_cannot_ask_its_host_for). Nothing is \
    lost: since R-6PRIVACY a joined tab publishes nothing, so a hub's controllers reach the host's \
    session, where these work, and never a joined tab's copy. The tab's own user replaces, sends \
    on and makes the plan choice through the queue asks its copy forwards";
#[cfg(unix)]
const PUBLICATION: &str = "R-6EXC2: a joined tab holds no publication of its own; the host \
    publishes its session. A joined tab losing its hub is pinned by \
    a_remote_tab_whose_link_dropped_opens_its_session_again_in_place, \
    a_dropped_tab_the_host_refuses_says_why_and_asks_again_only_when_told and \
    a_dropped_tab_detached_before_it_opens_again_stays_closed. \
    R-6FORKROWS: a fork a controller across a link asks of a tab reaches only an in-place tab, \
    since a remote tab forks through its host (fork_on_host) and serve adopts its own forks, so \
    when the hubs serve such a fork is an in-place tab's publication";
#[cfg(unix)]
const CEILING: &str = "T18: a joined tab is a remote tab, which its session cuts at the \
    ceiling, where a tab running its session in process is flagged and never cut. \
    only_a_remote_tab_cuts_its_events_at_their_ceiling pins both tabs in either mode";
#[cfg(unix)]
const RESTORED: &[&str] = &[
    "app::tests::background_runtime::a_background_completion_during_a_transition_is_delivered_once",
    "agent::tests::a_continue_resumes_the_cut_off_turn_in_its_route",
    "agent::tests::a_live_respawn_keeps_each_held_prompt_once_under_its_id",
    "agent::tests::a_plan_the_tab_handed_off_stays_out_of_its_next_run",
    "agent::tests::a_respawned_loop_declares_the_tools_of_the_injected_registry",
    "agent::tests::a_workflow_question_stays_answerable_after_the_main_loop_respawns",
    "agent::tests::native_subscriber_survives_respawn_with_the_same_run_fence",
    "agent::tests::respawn_readers_follow_a_recovered_background_runtime_and_keep_it_afterward",
    "agent::tests::respawn_seeds_the_generation_from_the_history_it_restarts::test_case_1_unsaved_compaction",
    "agent::tests::respawn_seeds_the_generation_from_the_history_it_restarts::test_case_2_storage_ahead",
    "agent::tests::respawn_seeds_the_generation_from_the_history_it_restarts::test_case_4_reloaded_without_mirror",
    "agent::tests::respawn_twice_keeps_channel_and_delivers_restored_queue",
    "agent::tests::respawn_without_workflows_keeps_execution_mode_and_route",
    "agent::tests::respawned_runtime_selects_route_at_admission",
    "agent::tests::task_host_without_workflows_tracks_live_session_and_respawn",
    "event_loop::control::reverts::a_queued_run_the_agent_starts_on_its_own_refuses_the_revert_previewed_before_it",
    "event_loop::control::reverts::a_restore_releases_the_file_revert_previewed_before_it",
    "event_loop::control::tests::a_cancel_naming_a_run_before_the_boundary_is_stale::test_case_1_same_session",
    "event_loop::control::tests::a_controller_reaches_the_runtime_across_the_tabs_own_respawn",
    "event_loop::control::tests::a_prompt_sent_during_a_restore_runs_after_it",
    "event_loop::control::tests::a_tab_whose_runtime_writes_it_rewinds_and_unreverts_through_that_runtime",
    "event_loop::control::tests::a_transition_keeps_prepared_extras_without_reintroducing_removed_rows",
    "event_loop::control::tests::history_control_refuses_busy_workspace_sibling_without_partial_restore",
    "event_loop::control::tests::history_control_restores_and_unreverts_through_existing_respawn",
    "event_loop::control::tests::published_tab::a_hub_aside_uses_the_replacement_apps_context",
    "event_loop::control::tests::published_tab::a_hub_prompt_waiting_through_a_transition_runs_once_with_its_extras",
    "event_loop::control::tests::published_tab::a_local_cd_restarts_workflows_where_the_session_now_is",
    "event_loop::control::tests::published_tab::a_native_history_boundary_stops_live_delivery_until_load_resynchronizes",
    "event_loop::control::tests::published_tab::a_publication_keeps_sending_across_a_transition::test_case_1_restore",
    "event_loop::control::tests::published_tab::a_published_tab_lists_workflows_started_by_a_replacement_runtime",
    "event_loop::control::tests::published_tab::a_side_question_spends_only_on_the_session_it_was_asked_in",
    "event_loop::control::tests::published_tab::native_and_remote_prompts_run_once_in_owner_order_through_a_scripted_provider::test_case_2_replacement_incarnation",
    "event_loop::control::tests::published_tab::native_and_remote_question_answers_close_both_cards_once::test_case_3_remote_wins_after_respawn",
    "event_loop::control::tests::published_tab::native_and_remote_question_answers_close_both_cards_once::test_case_4_native_wins_after_respawn",
    "event_loop::linked::tests::a_private_tab_stays_private_through_respawn_then_can_be_shared_again",
    "event_loop::linked::tests::a_transition_retains_the_publication",
    "event_loop::tests::a_failed_runtime_stop_reaches_the_tab",
    "event_loop::tests::a_restore_lets_go_of_its_transitions_once_stored",
    "event_loop::tests::a_rewind_another_controller_made_reloads_the_tab",
    "event_loop::tests::a_test_tabs_runtime_asks_its_loop_as_a_running_tabs_does",
];

#[cfg(unix)]
const RELOADED: &[&str] = &[
    "agent::tests::a_bound_prompt_names_its_profile_until_a_rebuild",
    "agent::tests::a_configuration_change_keeps_the_cached_prefix_until_a_rebuild",
    "agent::tests::a_respawned_agent_builds_from_the_profile_as_last_reloaded",
    "agent::tests::manual_compaction_rebuilds_the_profile_for_the_effective_conversation_model",
    "agent::tests::manual_compaction_refreshes_standing_context_without_an_extra_turn",
    "agent::tests::a_session_runs_on_the_profile_it_loaded_once_the_file_is_lost",
    "agent::tests::the_shared_sidecars_publish_the_prefix_a_turn_sends",
    "event_loop::config_reload::tests::a_tabs_settings_change_reaches_its_runtime_warmer::test_case_1_turned_on",
    "event_loop::control::tests::published_tab::a_publication_keeps_sending_across_a_transition::test_case_2_profile",
    "event_loop::control::tests::published_tab::native_and_remote_question_answers_close_both_cards_once::test_case_5_remote_wins_after_a_profile_switch",
    "event_loop::control::tests::published_tab::native_and_remote_question_answers_close_both_cards_once::test_case_6_native_wins_after_a_profile_switch",
];

#[cfg(unix)]
const CONTROLLED: &[&str] = &[
    "event_loop::control::tests::a_tabs_esc_never_issues_its_next_run_to_other_controllers",
    "event_loop::control::tests::controlled_compact_admission_preserves_owner_queue_identity",
    "event_loop::control::tests::one_shot_prepared_queue_edit_preserves_admission_and_replaces_all_content",
    "event_loop::control::tests::pending_external_prompt_is_admitted_before_native_submission",
    "event_loop::control::tests::prepared_queue_submit_preserves_the_full_input",
    "event_loop::control::tests::published_tab::a_question_pending_through_a_transition_is_answered_once::test_case_2_profile_native_wins",
    "event_loop::control::tests::published_tab::a_question_pending_through_a_transition_is_answered_once::test_case_4_rebind_native_wins",
    "event_loop::control::tests::published_tab::native_and_remote_permission_answers_close_both_cards_once::test_case_2_native_wins",
    "event_loop::control::tests::published_tab::native_and_remote_prompts_run_once_in_owner_order_through_a_scripted_provider::test_case_1_initial_incarnation",
    "event_loop::control::tests::published_tab::native_and_remote_question_answers_close_both_cards_once::test_case_2_native_wins",
    "event_loop::control::tests::published_tab::native_and_remote_question_answers_close_both_cards_once::test_case_8_native_wins_after_a_rebind",
    "event_loop::control::tests::queue_controls_edit_move_hold_and_remove_with_attribution",
    "event_loop::control::tests::withdrawal_uses_controller_identity_not_display_label",
    "event_loop::linked::tests::native_fork_handoff_retains_both_tabs_and_the_childs_publication",
    "event_loop::tests::a_prompt_another_controller_queues_names_it_once::test_case_1_a_named_controller",
];

#[cfg(unix)]
const TAKEN_OVER: &[&str] = &[
    "event_loop::control::tests::a_tab_moving_to_a_remote_directory_is_taken_over_once_it_moved",
    "event_loop::control::tests::a_tab_restoring_stays_until_its_restore_lands::test_case_1_take_over",
    "event_loop::peers::tests::release::a_draft_typed_after_the_save_landed_is_saved_before_the_session_goes",
    "event_loop::peers::tests::release::a_save_held_up_for_seconds_lets_go_within_the_deadline",
    "event_loop::peers::tests::release::a_session_let_go_is_stored_with_its_last_change",
    "event_loop::peers::tests::release::a_tab_moved_to_the_server_answers_once_its_runtime_let_go",
    "event_loop::peers::tests::release::a_tab_moved_to_the_server_now_cancels_its_background_tasks",
    "event_loop::peers::tests::release::a_take_over_given_up_during_the_save_leaves_the_session_here",
    "event_loop::peers::tests::release::a_taker_reading_at_the_reported_version_sees_the_last_save",
    "event_loop::peers::tests::release::the_only_tab_moved_to_the_server_answers_once_its_lease_is_free",
];

#[cfg(unix)]
const DRAFTED: &[&str] = &[
    "app::tests::background_runtime::a_runtime_record_keeps_the_modes_as_the_tab_does",
    "event_loop::control::tests::a_relocation_saves_a_tab_through_the_runtime_writing_it",
    "event_loop::control::tests::a_tab_emptied_just_before_exit_leaves_no_row",
    "event_loop::control::tests::a_tab_holds_its_next_turn_while_a_workspace_change_waits_on_its_save",
    "event_loop::control::tests::a_tab_whose_runtime_writes_its_session_has_no_way_to_write_it",
    "event_loop::peers::tests::saved_by_the_writer::a_tab_saves_through_whoever_writes_its_session",
    "event_loop::tests::a_published_tab_whose_draft_is_cleared_keeps_its_session",
    "event_loop::tests::a_tab_whose_draft_is_cleared_leaves_no_session",
    "event_loop::peers::tests::vacate::a_save_held_up_for_seconds_agrees_within_the_deadline",
    "event_loop::peers::tests::vacate::a_save_outlasting_the_deadline_refuses_the_removal",
    "event_loop::tests::an_untouched_tab_leaves_no_session",
];

#[cfg(unix)]
const QUEUED_PROMPTS_CONTROLLED: &[&str] = &[
    "event_loop::control::tests::a_controller_places_reads_and_sends_waiting_prompts",
    "event_loop::control::tests::a_controller_plan_prompt_takes_its_plan_choice",
    "event_loop::control::tests::a_controller_replaces_the_running_turn_with_a_waiting_prompt",
    "event_loop::control::tests::a_refused_send_leaves_the_prompt_held",
    "event_loop::control::tests::a_refused_takeover_leaves_the_prompt_waiting_and_the_run_going",
    "event_loop::control::tests::a_takeover_refused_after_the_take_puts_the_prompt_back",
    "event_loop::control::tests::a_takeover_with_no_run_going_keeps_one_copy_ahead_of_the_queue",
];

#[cfg(unix)]
const UNCUT: &[&str] = &["event_loop::tests::a_tab_is_flagged_but_never_cut_past_its_ceiling"];

#[cfg(unix)]
const PUBLISHED: &[&str] = &[
    "event_loop::linked::tests::a_fork_asked_across_a_link_answers_once_the_hubs_serve_it::test_case_1_served",
    "event_loop::linked::tests::a_fork_asked_across_a_link_answers_once_the_hubs_serve_it::test_case_2_never_served",
    "event_loop::linked::tests::a_publication_answered_before_settling_is_held_without_a_flash",
    "event_loop::linked::tests::withdrawing_a_tab_leaves_its_native_lease_and_runtime_owned::test_case_1_close_exposure",
];

/// The tests whose tabs run their sessions in place whatever [`HOST_ENV`] says, by name as the
/// harness names their threads (a test names every case of it), each list with why.
#[cfg(unix)]
const IN_PLACE_ONLY: &[(&[&str], &str)] = &[
    (RESTORED, RESTORE),
    (RELOADED, SETTINGS),
    (CONTROLLED, CONTROLLER),
    (TAKEN_OVER, TAKEOVER),
    (DRAFTED, DRAFT),
    (QUEUED_PROMPTS_CONTROLLED, QUEUED_PROMPTS),
    (PUBLISHED, PUBLICATION),
    (UNCUT, CEILING),
];

/// Makes the guard each session a tab opens stops its runtime through.
pub(crate) type StopGuards = Arc<dyn Fn() -> Box<dyn AcpRuntimeGuard> + Send + Sync>;

/// A runtime whose stop waits until the test lifts the barrier, telling the test it got there.
struct StopBarrier {
    reached: Sender<()>,
    lifted: Receiver<()>,
}

impl AcpRuntimeGuard for StopBarrier {
    fn shutdown(&mut self) -> Result<(), String> {
        let _ = self.reached.send(());
        let _ = self.lifted.recv();
        Ok(())
    }
}

/// Guards whose stops each wait at one barrier until the returned sender drops, and where each
/// stop says it reached the barrier.
pub(crate) fn stop_barrier() -> (StopGuards, Receiver<()>, Sender<()>) {
    let (reached_tx, reached) = flume::unbounded();
    let (lift, lifted) = flume::bounded(0);
    let guards: StopGuards = Arc::new(move || {
        Box::new(StopBarrier {
            reached: reached_tx.clone(),
            lifted: lifted.clone(),
        })
    });
    (guards, reached, lift)
}

/// Signs in to every model, `0` the one sessions open on by default.
pub(crate) struct ModelAccounts(pub(crate) Model);

impl AcpAccounts for ModelAccounts {
    fn check(&self, _: &Model) -> Result<(), String> {
        Ok(())
    }

    fn default_model(&self) -> Result<Model, String> {
        Ok(self.0.clone())
    }

    fn model_specs(&self) -> Vec<String> {
        vec![self.0.spec()]
    }
}

/// Opens tabs' sessions in slots of a host of their own over `storage`, as the TUI's embedded
/// host runs them, which runs while the opener does. The host's stop closes every slot, so
/// whoever holds the opener holds it until the tabs it opened are gone, as the TUI's host
/// outlives its tabs.
pub(crate) fn opener(storage: StateDir, model: Model) -> TabOpener {
    let host = serving_host(storage, model);
    slots(move || Ok(Arc::clone(&host)))
}

/// Opens each tab's session in a slot of the host `host` names while it runs: in place, or
/// owned by the host and joined across a native channel when [`HOST_ENV`] says [`NATIVE_HOST`]
/// and the test is not [`IN_PLACE_ONLY`].
fn slots(
    host: impl Fn() -> Result<Arc<AcpHost>, &'static str> + Send + Sync + 'static,
) -> TabOpener {
    #[cfg(unix)]
    if std::env::var(HOST_ENV).as_deref() == Ok(NATIVE_HOST) && !listed_in_place() {
        return native_slots(host, None);
    }
    in_place_slots(host)
}

/// Whether the test running on this thread, which the harness names after it, is one of
/// [`IN_PLACE_ONLY`] or a case of one.
#[cfg(unix)]
fn listed_in_place() -> bool {
    thread::current().name().is_some_and(|test| {
        IN_PLACE_ONLY
            .iter()
            .flat_map(|(listed, _)| listed.iter())
            .any(|listed| {
                test.strip_prefix(listed)
                    .is_some_and(|case| case.is_empty() || case.starts_with("::"))
            })
    })
}

/// [`opener`], its tabs joining sessions the host owns across a native channel when `native`,
/// else handed their slots in place, whatever [`HOST_ENV`] says.
#[cfg(unix)]
pub(crate) fn opener_hosted(storage: StateDir, model: Model, native: bool) -> TabOpener {
    let host = serving_host(storage, model);
    let host = move || Ok(Arc::clone(&host));
    match native {
        true => native_slots(host, None),
        false => in_place_slots(host),
    }
}

/// [`opener_on`], its tabs joining sessions `host` owns across native channels held to
/// `policy`, whatever [`HOST_ENV`] says.
#[cfg(unix)]
pub(crate) fn joined_opener_on(host: &Arc<AcpHost>, policy: Option<PolicySource>) -> TabOpener {
    let host = Arc::downgrade(host);
    native_slots(move || host.upgrade().ok_or(HOST_STOPPED), policy)
}

/// A link's policy whose sessions run at most in `cap`.
#[cfg(unix)]
pub(crate) fn capped(cap: PermissionMode) -> PolicySource {
    Arc::new(move || RemotePolicy {
        connection: ConnectionPolicy {
            allow_new_sessions: false,
            roots: Vec::new(),
            max_permission_mode: cap.clone(),
        },
        paused: false,
        enabled: true,
    })
}

/// Hands each tab the slot of the host `host` names its session runs in, in place.
fn in_place_slots(
    host: impl Fn() -> Result<Arc<AcpHost>, &'static str> + Send + Sync + 'static,
) -> TabOpener {
    Arc::new(move |open, tab| {
        let opening = host().map(|host| host.open_native(open, tab));
        Box::pin(async move {
            opening
                .map_err(str::to_owned)?
                .await
                .map_err(|error| error.to_string())
        })
    })
}

/// Runs each tab's session in a slot of the host `host` names, which the host owns as a server
/// owns a session moved to it: no tab of the host's runs it, and the host serves it to its
/// clients. The tab joins it over a native channel, as a tab of another process does, and
/// keeps a copy built from what the channel carries, held to `policy`. Releasing the tab closes
/// the slot, as the test's host outlives none of its tabs. [`HOSTED`] holds each slot's
/// runtime.
#[cfg(unix)]
fn native_slots(
    host: impl Fn() -> Result<Arc<AcpHost>, &'static str> + Send + Sync + 'static,
    policy: Option<PolicySource>,
) -> TabOpener {
    let ids = Arc::new(OperationIds::default());
    Arc::new(move |open, tab| {
        let mode = opening_mode(&open);
        let private = matches!(&open, Open::Attach { lease, .. } if lease.is_private());
        let (hosted, tab) = hosted(tab);
        let host = host();
        let (ids, policy) = (Arc::clone(&ids), policy.clone());
        Box::pin(async move {
            let host = host.map_err(str::to_owned)?;
            let mut slot = host
                .open_native(open, hosted)
                .await
                .map_err(|error| error.to_string())?;
            let owned = slot.session.take();
            let session = slot.events.snapshot.session_id.ok_or(UNNAMED_SESSION)?;
            HostedReads::hold(session, &slot.reads);
            let served = host
                .publisher()
                .publish(session, mode)
                .await
                .map_err(|error| error.to_string())?;
            let joined = host
                .open_native(Open::Running { session }, TabParams::default())
                .await
                .map_err(|error| error.to_string())?;
            let link = NativeLink::admit(joined, policy, false)?;
            let (tab_end, host_end) = UnixStream::pair().map_err(|error| error.to_string())?;
            let serving = smol::spawn(async move {
                link.serve(
                    &LinkControllers::default(),
                    REMOTE_CONTROLLER.into(),
                    host_end.clone(),
                    host_end,
                )
                .await;
                drop((served, slot));
            });
            let mut attachment = attach(tab_end.clone(), tab_end, &tab, ids).await?;
            if private {
                hide(attachment.control.as_ref()).await?;
            }
            attachment.session = match (attachment.session.take(), owned) {
                (Some(channel), Some(owned)) => {
                    Some(AttachedSession::across(channel, serving, owned))
                }
                (channel, owned) => {
                    serving.detach();
                    channel.or(owned)
                }
            };
            Ok(attachment)
        })
    })
}

/// Has the host hide a session a private tab opened from its other clients, as the tab keeps
/// a session it runs itself from its hubs.
#[cfg(unix)]
async fn hide(control: &dyn SessionControl) -> Result<(), String> {
    let (reply, answer) = ControlReply::channel();
    control
        .request(
            SessionCommand::SetPrivate {
                private: true,
                reply,
            }
            .into(),
        )
        .map_err(|error| error.to_string())?;
    answer
        .recv_async()
        .await
        .unwrap_or(Err(ControlError::Closed))
        .map_err(|error| error.to_string())
}

/// The mode the session `open` names opens in, which the host runs its clients' prompts in
/// until one of them switches it.
#[cfg(unix)]
fn opening_mode(open: &Open) -> AgentMode {
    match open {
        Open::Attach {
            session,
            plan: Some(plan),
            ..
        } if session.meta.mode == Some(StoredMode::Plan) => AgentMode::planning(plan.clone()),
        _ => AgentMode::Build,
    }
}

/// Splits what a tab hands the host into what the host runs its session with, and what the
/// tab keeps to read the session's copy through. The host gets its own permissions, autopilot,
/// model slot and file locks, and hears nothing the tab hears but across the channel: its
/// reports, holds and refusals reach the session as the channel carries them. No loop of the
/// host's runs the session, so the host asks none for restore holds or removals, and the host
/// keeps the session's record however empty, as a server keeps those of the sessions it owns.
#[cfg(unix)]
fn hosted(tab: TabParams) -> (TabParams, TabParams) {
    let TabParams {
        runtime,
        prompt_slots,
        session_hooks,
        host_lua,
        mcp,
        change_stores,
        automations,
        automation_launch,
        autopilot,
        peer_host,
        workspace,
        resolver,
    } = tab;
    let hosted = TabRuntime {
        permissions: runtime.permissions.as_ref().map(|permissions| {
            let forked = permissions.fork();
            forked.set_autopilot(permissions.autopilot().as_ref().map(hosted_autopilot));
            Arc::new(forked)
        }),
        model: runtime
            .model
            .as_ref()
            .map(|slot| Arc::new(ArcSwap::new(slot.load_full()))),
        path_locks: None,
        resources: None,
        run_starts: Default::default(),
        reconcile_reports: Default::default(),
        delivery_reports: Default::default(),
        adoptions: Default::default(),
        person_prompts: Default::default(),
        client_automations: None,
        submission_refusal: None,
        controller: None,
        peer_hold: None,
        restore_guard: None,
        vacate_hook: None,
        drops_empty: None,
        guidance_end: GuidanceEnd::HandBack,
        ..runtime.clone()
    };
    (
        TabParams {
            runtime: hosted,
            prompt_slots,
            session_hooks,
            host_lua,
            mcp,
            change_stores,
            automations,
            automation_launch,
            autopilot,
            peer_host,
            workspace,
            resolver,
        },
        TabParams {
            runtime,
            ..TabParams::default()
        },
    )
}

/// The engagement a host owning a tab's session runs it with, restored from what the tab held,
/// as a host restores a session's from its record: a fork of the tab's permissions holds none.
#[cfg(unix)]
fn hosted_autopilot(tab: &AutopilotHandle) -> AutopilotHandle {
    let hosted = AutopilotHandle::default();
    hosted.mirror(tab.stored().as_ref(), tab.recent_decisions(), tab.limits());
    hosted
}

/// A host over `storage` that serves each tab's session to its clients while the tab publishes
/// it.
pub(crate) fn serving_host(storage: StateDir, model: Model) -> Arc<AcpHost> {
    Arc::new(AcpHost::for_tabs(params(model), storage, None, None))
}

/// Opens what `host` runs as a tab of another process does: joined on the host, served over a
/// native channel, and kept as a copy on the tab's end, with no handle shared between the two.
#[cfg(unix)]
pub(crate) fn remote_opener(host: &Arc<AcpHost>) -> TabOpener {
    remote_opener_under(host, None)
}

/// [`remote_opener`], over links held to `policy`.
#[cfg(unix)]
pub(crate) fn remote_opener_under(host: &Arc<AcpHost>, policy: Option<PolicySource>) -> TabOpener {
    remote_opener_over(host, policy, Arc::default())
}

/// The links a [`remote_opener_cut`] opened, which the test drops as a network would.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct RemoteLinks(Mutex<Vec<UnixStream>>);

#[cfg(unix)]
impl RemoteLinks {
    /// Drops every link open now. A link opened after stays up.
    pub(crate) fn cut(&self) {
        for link in locked(&self.0).drain(..) {
            let _ = link.shutdown(Shutdown::Both);
        }
    }
}

/// [`remote_opener`], with the links it opens, for the test to drop.
#[cfg(unix)]
pub(crate) fn remote_opener_cut(host: &Arc<AcpHost>) -> (TabOpener, Arc<RemoteLinks>) {
    let links = Arc::new(RemoteLinks::default());
    (remote_opener_over(host, None, Arc::clone(&links)), links)
}

#[cfg(unix)]
fn remote_opener_over(
    host: &Arc<AcpHost>,
    policy: Option<PolicySource>,
    links: Arc<RemoteLinks>,
) -> TabOpener {
    let host = Arc::clone(host);
    let ids = Arc::new(OperationIds::default());
    Arc::new(move |open, tab| {
        let joining = host.open_native(open, TabParams::default());
        let (ids, policy, links) = (Arc::clone(&ids), policy.clone(), Arc::clone(&links));
        Box::pin(async move {
            let joined = joining.await.map_err(|error| error.to_string())?;
            let link = NativeLink::admit(joined, policy, false)?;
            let (tab_end, host_end) = UnixStream::pair().map_err(|error| error.to_string())?;
            locked(&links.0).push(tab_end.clone());
            smol::spawn(async move {
                link.serve(
                    &LinkControllers::default(),
                    REMOTE_CONTROLLER.into(),
                    host_end.clone(),
                    host_end,
                )
                .await;
            })
            .detach();
            attach(tab_end.clone(), tab_end, &tab, ids).await
        })
    })
}

/// A host over `storage` serving a TUI's tabs, which opens what its clients create or fork
/// through `tabs`.
pub(crate) fn tab_host(storage: StateDir, model: Model, tabs: TabChannel) -> Arc<AcpHost> {
    Arc::new(AcpHost::for_tabs(params(model), storage, None, Some(tabs)))
}

/// Opens tabs' sessions on `host` while it runs, leaving the test to shut it down.
pub(crate) fn opener_on(host: &Arc<AcpHost>) -> TabOpener {
    let host = Arc::downgrade(host);
    slots(move || host.upgrade().ok_or(HOST_STOPPED))
}

/// [`opener_on`], handing each tab its slot in place whatever [`HOST_ENV`] says, as the host's
/// own tab runs the session the remote tabs a test joins to it compare with.
pub(crate) fn host_tab_on(host: &Arc<AcpHost>) -> TabOpener {
    let host = Arc::downgrade(host);
    in_place_slots(move || host.upgrade().ok_or(HOST_STOPPED))
}

fn params(model: Model) -> AcpParams {
    AcpParams {
        model: model.clone(),
        timeouts: Timeouts::default(),
        thinking: Some(ThinkingConfig::default()),
        system_prompt_profile_override: None,
        permission_mode: None,
        model_policy: Arc::default(),
        runtime_resolver: Arc::new(|_, _| Err(TABS_ONLY.to_owned())),
        accounts: Arc::new(ModelAccounts(model)),
        stored_tools: Arc::default(),
    }
}

/// What the tab showing a test's app hands the host each time it opens a session there, as the
/// event loop's `tab_params` does. The host runs while the tab does.
pub(crate) struct Tab {
    pub(crate) opener: TabOpener,
    pub(crate) model_slot: Arc<ArcSwap<ModelSlot>>,
    pub(crate) permissions: Arc<PermissionManager>,
    pub(crate) prompt_profiles: Arc<PromptProfileCatalog>,
    pub(crate) registry: Arc<ToolRegistry>,
    pub(crate) without_background: bool,
    pub(crate) automations: TabAutomations,
    /// The hold a test arms to act between the tab's session picking its next run and arming it.
    pub(crate) pick_hold: Option<Arc<PickHold>>,
    /// What the tab's sessions stop their runtime through, none unless a test says so.
    pub(crate) stop_guards: Option<StopGuards>,
    /// The loop the tab's runtimes ask for restore holds and hand removals back to, as the
    /// event loop's tabs ask theirs: one gone unless a test runs the tab in a loop.
    pub(crate) loop_asks: LoopAsks,
    /// The MCP servers the tab's sessions open with, none unless a test gives some.
    pub(crate) servers: Option<McpHandle>,
    /// The agent messaging the tab's sessions register with, none unless a test gives
    /// some.
    pub(crate) peers: Option<Arc<PeerHost>>,
}

/// The runtime of each session a host owns for a tab in this process, by the session's id,
/// which a test reaches as the host does: the tab joined to it reads only what the channel
/// carries. The last runtime to open a session holds its entry.
static HOSTED: LazyLock<Mutex<HashMap<SessionId, HostedReads>>> = LazyLock::new(Mutex::default);

#[derive(Clone)]
struct HostedReads {
    events: SessionEvents,
    resources: SessionResourceSlot,
    history: SubagentHistoryStore,
    goal: GoalHandle,
    autopilot: Option<AutopilotHandle>,
    runtimes: SessionRuntimes,
    model_route: Arc<ArcSwap<ModelSlot>>,
    queue: SessionQueue,
    context: ContextStore,
    btw_prompt: SharedBtwPrompt,
    learner: Arc<ArcSwapOption<LearnerHandle>>,
    cancels: Arc<RunCancels>,
    answers: Arc<AnswerBroker>,
    permissions: Arc<PermissionManager>,
    subagent_cancels: Arc<CancelMap<String>>,
    stored_history: SharedHistory,
}

impl HostedReads {
    #[cfg(unix)]
    fn hold(session: SessionId, reads: &NativeReads) {
        locked(&HOSTED).insert(
            session,
            Self {
                events: reads.events.clone(),
                resources: reads.resources.clone(),
                history: reads.shares.subagent_history.clone(),
                goal: reads.goal.clone(),
                autopilot: reads.autopilot.clone(),
                runtimes: reads.runtimes.clone(),
                model_route: Arc::clone(&reads.shares.effective_model_slot),
                queue: reads.queue.clone(),
                context: reads.context.clone(),
                btw_prompt: Arc::clone(&reads.btw_prompt),
                learner: Arc::clone(&reads.shares.learner),
                cancels: Arc::clone(&reads.cancels),
                answers: Arc::clone(&reads.answers),
                permissions: Arc::clone(&reads.permissions),
                subagent_cancels: Arc::clone(&reads.subagent_cancels),
                stored_history: Arc::clone(&reads.shares.history),
            },
        );
    }

    /// What the host owning `session` for a tab runs it with, `None` while a tab runs it.
    fn of(session: SessionId) -> Option<Self> {
        locked(&HOSTED).get(&session).cloned()
    }
}

/// The background tasks of whoever runs the session `handles` reads: its own runtime in
/// place, or the one the host runs it with for the tab.
pub(crate) fn runtime_tasks(handles: &AgentHandles) -> Option<BackgroundTasks> {
    handles.background().or_else(|| {
        HostedReads::of(handles.session_id())?
            .resources
            .load()
            .background
            .clone()
    })
}

/// The workflows whoever runs the session `handles` reads runs.
pub(crate) fn runtime_workflow(handles: &AgentHandles) -> Option<WorkflowHandle> {
    handles
        .workflow_handle()
        .or_else(|| HostedReads::of(handles.session_id())?.runtimes.workflow())
}

/// The automations whoever runs the session `handles` reads runs.
pub(crate) fn runtime_automations(handles: &AgentHandles) -> Option<Arc<SessionAutomations>> {
    handles.automations().or_else(|| {
        HostedReads::of(handles.session_id())?
            .runtimes
            .automations()
    })
}

/// The goal whoever runs the session `handles` reads pursues.
pub(crate) fn runtime_session_goal(handles: &AgentHandles) -> GoalHandle {
    HostedReads::of(handles.session_id()).map_or_else(|| handles.goal.clone(), |hosted| hosted.goal)
}

/// Where whoever runs the session `handles` reads publishes, which a joined tab's copy only
/// follows.
pub(crate) fn runtime_events(handles: &AgentHandles) -> SessionEvents {
    HostedReads::of(handles.session_id())
        .map_or_else(|| handles.events.clone(), |hosted| hosted.events)
}

/// The history whoever runs the session `handles` reads holds, which a joined tab's copy only
/// follows.
pub(crate) fn runtime_stored_history(handles: &AgentHandles) -> SharedHistory {
    HostedReads::of(handles.session_id()).map_or_else(
        || Arc::clone(&handles.history),
        |hosted| hosted.stored_history,
    )
}

/// The queue whoever runs the session `handles` reads claims its runs from, which a joined
/// tab's copy only lists.
pub(crate) fn runtime_queue(handles: &AgentHandles) -> SessionQueue {
    HostedReads::of(handles.session_id())
        .map_or_else(|| handles.queue.clone(), |hosted| hosted.queue)
}

/// Where whoever runs the session `handles` reads counts its context, which a joined tab
/// asks its host for.
pub(crate) fn runtime_context(handles: &AgentHandles) -> ContextStore {
    HostedReads::of(handles.session_id())
        .map_or_else(|| handles.context_store.clone(), |hosted| hosted.context)
}

/// The prompt whoever runs the session `handles` reads prepares its side questions with, which
/// a joined tab's copy never fills.
pub(crate) fn runtime_btw_prompt(handles: &AgentHandles) -> SharedBtwPrompt {
    HostedReads::of(handles.session_id()).map_or_else(
        || Arc::clone(&handles.btw_prompt),
        |hosted| hosted.btw_prompt,
    )
}

/// The model route the turns of whoever runs the session `handles` reads take.
pub(crate) fn runtime_model_route(handles: &AgentHandles) -> Arc<ArcSwap<ModelSlot>> {
    HostedReads::of(handles.session_id()).map_or_else(
        || Arc::clone(&handles.effective_model_slot),
        |hosted| hosted.model_route,
    )
}

/// The learner slot whoever runs the session `app` shows asks to run a pass, which a joined
/// tab's own slot never reaches.
pub(crate) fn runtime_learner(app: &App) -> Option<Arc<ArcSwapOption<LearnerHandle>>> {
    HostedReads::of(app.state.session.id)
        .map_or_else(|| app.learner.clone(), |hosted| Some(hosted.learner))
}

/// Where whoever runs the session `app` shows keeps its subagents' histories.
pub(crate) fn runtime_history(app: &App) -> Option<SubagentHistoryStore> {
    app.subagent_history
        .clone()
        .or_else(|| Some(HostedReads::of(app.state.session.id)?.history))
}

/// The runs whoever runs the session `handles` reads cancels, which a joined tab's copy
/// only follows.
pub(crate) fn runtime_cancels(handles: &AgentHandles) -> Arc<RunCancels> {
    HostedReads::of(handles.session_id())
        .map_or_else(|| Arc::clone(&handles.cancels), |hosted| hosted.cancels)
}

/// Where whoever runs the session `handles` reads asks its questions, which a joined tab's
/// copy only shows.
pub(crate) fn runtime_answers(handles: &AgentHandles) -> Arc<AnswerBroker> {
    HostedReads::of(handles.session_id())
        .map_or_else(|| Arc::clone(&handles.answers), |hosted| hosted.answers)
}

/// The permissions whoever runs the session `app` shows asks under, which a joined tab's own
/// only show.
pub(crate) fn runtime_permissions(app: &App) -> Arc<PermissionManager> {
    HostedReads::of(app.state.session.id)
        .map_or_else(|| Arc::clone(&app.permissions), |hosted| hosted.permissions)
}

/// The subagents whoever runs the session `handles` reads stops by task id, which a joined
/// tab's copy never holds.
pub(crate) fn runtime_subagent_cancels(handles: &AgentHandles) -> Option<Arc<CancelMap<String>>> {
    HostedReads::of(handles.session_id()).map_or_else(
        || {
            handles
                .task_host
                .as_ref()
                .map(|host| Arc::clone(&host.subagent_cancels))
        },
        |hosted| Some(hosted.subagent_cancels),
    )
}

impl Tab {
    /// A tab over `storage` whose sessions run on `provider` under `app`'s permissions.
    pub(crate) fn new(storage: &StateDir, app: &App, provider: Arc<dyn Provider>) -> Self {
        Self {
            opener: opener(storage.clone(), test_model()),
            model_slot: Arc::new(ArcSwap::from_pointee(ModelSlot {
                model: test_model(),
                provider,
                home: None,
            })),
            permissions: Arc::clone(&app.permissions),
            prompt_profiles: Arc::default(),
            registry: Arc::clone(ToolRegistry::global_arc()),
            without_background: true,
            automations: TabAutomations {
                frontend: Frontend::Tui,
                armings: Vec::new(),
                user_config_dir: None,
            },
            pick_hold: None,
            stop_guards: None,
            loop_asks: LoopAsks::unheard(),
            servers: None,
            peers: None,
        }
    }

    /// See [`runtime_tasks`].
    pub(crate) fn runtime_tasks(&self, handles: &AgentHandles) -> Option<BackgroundTasks> {
        runtime_tasks(handles)
    }

    /// See [`runtime_events`].
    pub(crate) fn runtime_events(&self, handles: &AgentHandles) -> SessionEvents {
        runtime_events(handles)
    }

    /// The session work of whoever runs the session `handles` reaches.
    pub(crate) fn session_runtimes(&self, handles: &AgentHandles) -> SessionRuntimes {
        HostedReads::of(handles.session_id())
            .map_or_else(|| handles.runtimes.clone(), |hosted| hosted.runtimes)
    }

    /// See [`runtime_workflow`].
    pub(crate) fn runtime_workflow(&self, handles: &AgentHandles) -> Option<WorkflowHandle> {
        runtime_workflow(handles)
    }

    /// See [`runtime_history`].
    pub(crate) fn runtime_history(&self, app: &App) -> Option<SubagentHistoryStore> {
        runtime_history(app)
    }

    /// The history of whoever runs the session `handles` reads, which a joined tab's copy
    /// never holds.
    pub(crate) fn runtime_session_history(&self, handles: &AgentHandles) -> SharedHistory {
        HostedReads::of(handles.session_id()).map_or_else(
            || handles.history.clone(),
            |hosted| hosted.resources.load().history.clone(),
        )
    }

    /// The goal whoever runs the session `app` shows pursues: the tab's own in place, or the
    /// host's, which a joined tab's copy follows.
    pub(crate) fn runtime_goal(&self, app: &App) -> GoalHandle {
        HostedReads::of(app.state.session.id)
            .map_or_else(|| app.state.goal.clone(), |hosted| hosted.goal)
    }

    /// The engagement whoever runs the session `app` shows runs it under.
    pub(crate) fn runtime_autopilot(&self, app: &App) -> AutopilotHandle {
        HostedReads::of(app.state.session.id)
            .and_then(|hosted| hosted.autopilot)
            .unwrap_or_else(|| app.state.autopilot.clone())
    }

    pub(crate) fn params(
        &self,
        app: &App,
        config: AgentConfig,
        path_locks: Arc<PathLocks>,
    ) -> TabParams {
        let prompt_profiles =
            Arc::clone(&self.prompt_profiles).keeping(app.state.system_prompt_profile.as_ref());
        let registry = Arc::clone(&self.registry);
        let stop_guards = self.stop_guards.clone();
        let (restore_guard, vacate_hook) = self.loop_asks.tab_hooks(app.state.session.id);
        TabParams {
            runtime: TabRuntime {
                permissions: Some(Arc::clone(&self.permissions)),
                model: Some(Arc::clone(&self.model_slot)),
                path_locks: Some(path_locks),
                changes: Some(Arc::clone(&app.change_recorder)),
                announce_drain: true,
                render_html: true,
                open_on_restore_error: true,
                task_host: true,
                peer_checkpoint: true,
                handed_resume: true,
                peer_hold: Some(app.peer_hold.clone()),
                restore_guard: Some(restore_guard),
                vacate_hook: Some(vacate_hook),
                drops_empty: Some(app.ui_config.default_mode),
                without_background: self.without_background,
                plan_entry: PlanEntry::Keep,
                mode_adoption: AdoptionPolicy::Deferred,
                pick_hold: self.pick_hold.clone(),
                ..TabRuntime::default()
            },
            mcp: Some(TabMcp {
                opened: shared(self.servers.clone()),
                start: Arc::new(|_| Box::pin(async { shared(None) })),
            }),
            automation_launch: self.automations.clone(),
            resolver: Some(Arc::new(move |_, _| {
                Ok(AcpRuntime {
                    config: config.clone(),
                    prompt_profiles: Arc::clone(&prompt_profiles),
                    registry: Arc::clone(&registry),
                    guard: stop_guards.as_ref().map(|guard| guard()),
                    ..AcpRuntime::default()
                })
            })),
            peer_host: self.peers.clone(),
            ..TabParams::default()
        }
    }

    /// Opens `session` under `lease` in the tab showing `app`, with `config`.
    pub(crate) fn attach(
        &self,
        session: AppSession,
        lease: Arc<SessionLease>,
        app: &App,
        config: AgentConfig,
    ) -> AgentHandles {
        AgentHandles::attach(
            &self.opener,
            attaching(session, lease, app),
            self.params(app, config, Arc::default()),
            McpConfigErrors::new(PathBuf::new()),
        )
        .unwrap()
    }

    /// Opens `app`'s own session, with `config`.
    pub(crate) fn open_app(&self, app: &App, config: AgentConfig) -> AgentHandles {
        self.attach(app_session(app), lease(app), app, config)
    }
}

/// A tab's session runtime reduced to its side conversations, which a test's app asks on as a
/// tab asks its own. What the runtime publishes waits until the test delivers it, as the event
/// loop delivers it between two frames, and every client attached hears it as it is published.
pub(crate) struct AsideHarness {
    asides: SessionAsides,
    host: Arc<WorkflowHostContext>,
    /// Kept so the runtime's weak sender stays open, as a running session keeps its stream.
    _session: Sender<Envelope>,
    published: Receiver<Envelope>,
    undelivered: Mutex<VecDeque<Envelope>>,
    clients: Mutex<Vec<Sender<Envelope>>>,
}

impl AsideHarness {
    fn relay(&self, envelope: Envelope) {
        for client in locked(&self.clients).iter() {
            let _ = client.send(envelope.clone());
        }
        locked(&self.undelivered).push_back(envelope);
    }

    fn relay_published(&self) {
        while let Ok(envelope) = self.published.try_recv() {
            self.relay(envelope);
        }
    }

    /// Everything published and not yet delivered, oldest first.
    pub(crate) fn take(&self) -> Vec<Envelope> {
        self.relay_published();
        locked(&self.undelivered).drain(..).collect()
    }

    /// Whether something `wanted` was published, waiting for it until `deadline`.
    pub(crate) fn await_event(
        &self,
        deadline: Instant,
        wanted: impl Fn(&AgentEvent) -> bool,
    ) -> bool {
        self.relay_published();
        if locked(&self.undelivered)
            .iter()
            .any(|envelope| wanted(&envelope.event))
        {
            return true;
        }
        while let Ok(envelope) = self.published.recv_deadline(deadline) {
            let found = wanted(&envelope.event);
            self.relay(envelope);
            if found {
                return true;
            }
        }
        false
    }

    /// Whether the last run started unwound, its calls off the permission broker, waiting for
    /// it until `deadline`.
    pub(crate) fn await_unwound(&self, deadline: Instant) -> bool {
        self.asides.unwound().is_some_and(|unwound| {
            matches!(
                unwound.recv_deadline(deadline),
                Err(RecvTimeoutError::Disconnected)
            )
        })
    }

    /// What a client attached now reads off the session's stream.
    pub(crate) fn attach(&self) -> Receiver<Envelope> {
        let (client, received) = flume::unbounded();
        locked(&self.clients).push(client);
        received
    }

    pub(crate) fn thread(
        &self,
        task_id: Option<&str>,
        clarifying: bool,
    ) -> Option<(u64, AsideThread)> {
        self.asides.thread(task_id, clarifying)
    }

    /// Binds the prefix side questions continue, as the session's next request would.
    pub(crate) fn bind(&self, prefix: Option<RequestPrefix>) {
        self.asides.source().bind(prefix);
    }
}

/// The runtime an [`AsideHarness`] stands in for, which answers side questions and leaves every
/// other request to `rest`, which nobody reads.
struct AsideControl {
    harness: Arc<AsideHarness>,
    rest: SessionController,
}

impl RunControl for AsideControl {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.rest.run_command(command)
    }
}

impl TaskControl for AsideControl {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        self.rest.task_control(target, operation)
    }
}

impl WorkflowControl for AsideControl {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        self.rest.workflow_control(request)
    }
}

impl AutomationControl for AsideControl {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        self.rest.automation_control(request)
    }

    fn automation_signal(&self, signal: SessionSignal) {
        self.rest.automation_signal(signal);
    }
}

impl SessionControl for AsideControl {
    fn capabilities(&self) -> ControlCapabilities {
        self.rest.capabilities()
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        let SessionRequest::Command(SessionCommand::Aside(request)) = request else {
            return self.rest.request(request);
        };
        self.harness.asides.apply(request);
        self.harness.relay_published();
        Ok(())
    }
}

fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Gives `app` a session runtime that answers side questions over the conversation, tasks and
/// prompt `app` holds, calling `host`'s tools, as the tab's own runtime answers them. It keeps
/// no thread yet.
pub(crate) fn install_asides(app: &mut App, host: Arc<WorkflowHostContext>) -> Arc<AsideHarness> {
    let (session, published) = flume::unbounded();
    let asides = SessionAsides::for_tests(
        Arc::clone(&host),
        Arc::clone(app.shared_history.get_or_insert_with(Arc::default)),
        session.downgrade(),
        Ledger {
            state: app.storage.clone(),
            cwd: app.state.session.cwd.clone(),
        },
        app.context_store.clone().unwrap_or_default(),
        app.subagent_history.clone().unwrap_or_default(),
    );
    let session_ref = SessionRef::from(app.state.session.id);
    asides
        .source()
        .bind(app.btw_prompt.as_ref().and_then(|prompt| {
            let prompt = prompt.load();
            (!prompt.system.is_empty()).then(|| prompt.prefix(CacheKey::session(&session_ref)))
        }));
    let harness = Arc::new(AsideHarness {
        asides,
        host,
        _session: session,
        published,
        undelivered: Mutex::default(),
        clients: Mutex::default(),
    });
    let (rest, _) = SessionController::channel(ControlCapabilities::matching(|capability| {
        matches!(capability, UnsupportedControl::AsideThreads)
    }));
    app.session_runtime = Some(Arc::new(AsideControl {
        harness: Arc::clone(&harness),
        rest,
    }));
    app.btw.harness = Some(Arc::clone(&harness));
    harness
}

/// [`install_asides`] again with the host `app`'s runtime calls, so it reads what `app` holds now.
pub(crate) fn reinstall_asides(app: &mut App) -> Arc<AsideHarness> {
    let host = Arc::clone(&app.btw.harness.as_ref().expect(NO_ASIDES).host);
    install_asides(app, host)
}

/// The MCP servers of a root, `handle` or none, which a test's tab shares as a running TUI
/// shares its roots'.
fn shared(handle: Option<McpHandle>) -> SharedMcp {
    SharedMcp {
        handle,
        hold: Arc::new(()),
    }
}

/// Attaches `session` under `lease` in the tab showing `app`, executing in the mode the tab
/// holds in force.
pub(crate) fn attaching(mut session: AppSession, lease: Arc<SessionLease>, app: &App) -> Open {
    session.meta.execution_mode = Some(app.state.applied_mode.into());
    let cwd = PathBuf::from(&session.cwd);
    Open::Attach {
        session: Box::new(session),
        lease,
        cwd,
        plan: app.state.plan.target(),
    }
}

/// `app`'s session as the tab opens it, on the profile the tab resolved.
pub(crate) fn app_session(app: &App) -> AppSession {
    let mut session = AppSession::clone(&app.state.session);
    session.meta.system_prompt_profile = Some(app.state.system_prompt_profile_name.clone());
    session
}

pub(crate) fn lease(app: &App) -> Arc<SessionLease> {
    Arc::new(SessionLease::acquire(&app.storage, app.state.session.id).unwrap())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::app::tests::{PendingProvider, test_app};

    const NOT_A_COPY: &str = "a native slots tab must read a copy of its session";
    const SLOT_KEPT: &str = "a native slots tab must close its host's slot as it lets go";
    const NOT_SERVED: &str = "a native slots tab's host must own and serve the session it shows";

    /// A native slots tab reads the copy the channel builds, and releasing it closes the slot
    /// the host runs the session in, so the session is free once the tab let go.
    #[test]
    fn a_native_slots_tab_reads_a_copy_and_releases_its_slot() {
        let mut app = test_app();
        let host = serving_host(app.storage.clone(), test_model());
        let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
        tab.opener = native_slots(move || Ok(Arc::clone(&host)), None);
        let handles = tab.open_app(&app, AgentConfig::default());
        handles.attach_app(&mut app);
        let copied = !app.runtime_in_process;
        smol::block_on(handles.release());
        let free = SessionLease::acquire(&app.storage, app.state.session.id);

        assert!(copied, "{NOT_A_COPY}");
        assert!(free.is_ok(), "{SLOT_KEPT}");
    }

    /// The session a native slots tab shows is one its host owns and serves, which any other
    /// client of the host may join beside the tab, as a server serves a session moved to it.
    #[test]
    fn a_native_slots_tab_joins_a_session_its_host_serves() {
        let mut app = test_app();
        let host = serving_host(app.storage.clone(), test_model());
        let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
        let serving = Arc::clone(&host);
        tab.opener = native_slots(move || Ok(Arc::clone(&serving)), None);
        let handles = tab.open_app(&app, AgentConfig::default());
        handles.attach_app(&mut app);
        let session = app.state.session.id;

        let other =
            smol::block_on(host.open_native(Open::Running { session }, TabParams::default()));
        smol::block_on(handles.release());

        assert!(other.is_ok(), "{NOT_SERVED}");
    }
}
