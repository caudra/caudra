//! A tab whose session another process runs, which reads it through a native channel as the
//! host's own tab reads it in place.

use std::time::Duration;

use caudra_acp::{Open, PolicySource};
use caudra_agent::autopilot::{ActionName, AutopilotDecision, AutopilotHandle, DecisionKind};
use caudra_agent::context::ContextKey;
use caudra_agent::permissions::PERMISSION_NOT_SAVED;
use caudra_agent::prompt::profile::SystemPromptProfile;
use caudra_agent::session::control::{AutopilotRequest, GoalAdmission, QueueOutcome, QueueRefusal};
use caudra_agent::session::query::SessionQuery;
use caudra_agent::{AgentConfig, McpConfigErrors, SettingsChange};
use caudra_config::{AutopilotConfig, Feature, FeatureFlags};
use caudra_providers::ThinkingConfig;
use caudra_storage::autopilot::AutopilotStopper;
use caudra_storage::sessions::PermissionMode;
use smol::{LocalExecutor, Timer, future};
use test_case::test_case;

use super::background_runtime::{CommandHook, controller_prompt};
use super::*;
use crate::agent::AgentHandles;
use crate::components::audit_log::PanelTab;
use crate::components::status_bar::AutopilotChip;
use crate::test_host::{Tab, host_tab_on, remote_opener, remote_opener_under, serving_host};

pub(super) const COUNTED_WITHIN: Duration = Duration::from_secs(60);

const SECTION_DIVERGED: &str = "a remote tab must show each section the host's tab shows";
const SHARED_LOCALLY: &str = "a remote tab must ask its host what the host's runtime reads";
const READ_DIVERGED: &str = "a remote tab must read what the host's tab reads";
const CONTEXT_NEVER_LANDED: &str = "the host's tab never counted its context";
const UNASKED: &str = "a remote tab must ask its host for each read it follows";
const EDIT_GUESSED: &str =
    "a remote tab must weigh its host's prompt against its host's profile, never its own";
const REQUEST_ID: &str = "no-such-request";
const PROFILE: &str = "review";
const RUNS_DIVERGED: &str = "a remote tab must show the workflow runs the host's tab shows";
const NEVER_STARTED: &str = "a remote tab's workflow start never reached the host's runtime";
const REVIEWED_SCOPE: &str = "main";
const PICK_DIVERGED: &str =
    "a pick made while the conversation runs must reach the host's run from a remote tab too";
const PICK_UNSHOWN: &str = "a pick the run has yet to take must show as pending";
const PICK_LOST: &str = "the host's runtime must keep a pick for the run that takes it";
const PICK_LINGERED: &str = "a remote tab must stop showing a pick once its host's next run began";
const NEXT_RUN_TEXT: &str = "next run";
const ANSWER_TEXT: &str = "the answer";
const ANSWER_DIVERGED: &str = "a remote tab must answer the host's question as the host's tab does";
const NEVER_LANDED: &str = "the host never said whether the question was open";
const PERMISSION_REQUEST: &str = "remote-tab-permission";
const LOCAL_COMMAND: &str = "alpha-tool run";
const REMOTE_COMMAND: &str = "beta-tool run";
const SPEND_DIVERGED: &str = "a tab's side spend must count once on the session it shows";
const SIDE_USAGE: TokenUsage = TokenUsage {
    input: 1_200,
    output: 300,
    cache_creation: 0,
    cache_read: 0,
};
const HOLD_DIVERGED: &str = "a remote tab must hold its host's session as the host's tab does";
const ANSWER_REFUSED: &str = "may not save a permission rule";
const ENGAGEMENT_DIVERGED: &str =
    "a remote tab must engage its host's autopilot as the host's tab does";
const RAN_LOCALLY: &str = "a remote tab must never restore or decide an engagement of its own";
const GOAL_DIVERGED: &str =
    "a remote tab must show its host's goal and autopilot as the host's tab does";
const HOST_LIMITS: &str = "a remote tab must show its host's autopilot limits, never its own";
const DECISIONS_DIVERGED: &str = "a remote tab must hold the decisions its host's autopilot made";
const GOAL_CONDITION: &str = "every fixture parses";
const DECISION_SUBJECT: &str = "shell: cargo test";
const DECISION_REASON: &str = "the user asked for the tests";
const DECISIONS: u32 = 2;
const SCREEN_WIDTH: u16 = 160;
const SCREEN_ROWS: usize = 24;
const STATUS_ROWS: usize = 2;
const HELD_PROMPT: &str = "wait for the host";
const HOST_UNHELD: &str = "the host's tab never held its next turn";
const HOST_GUARD_SKIPPED: &str =
    "a remote tab's prompt must wait behind its host's hold and run once it lifts";
const PROMPT_DIVERGED: &str =
    "a remote tab must answer the host's permission prompt as the host's tab does";

/// What a tab shows of its session from the handles it attached.
fn sections(app: &App) -> String {
    let history = app
        .shared_history
        .as_ref()
        .map(|history| history.load_full());
    format!(
        "{:?}",
        (
            &app.session_selection,
            history
                .as_ref()
                .map(|history| (&history.messages, history.rewrite_generation)),
            app.effective_model_slot
                .as_ref()
                .map(|slot| slot.load().model.spec()),
        )
    )
}

fn context_counted(handles: &AgentHandles) -> bool {
    within(|| handles.context_store.latest(&ContextKey::Main).is_some())
}

/// Whether `reached` holds before [`COUNTED_WITHIN`] passes.
pub(super) fn within(mut reached: impl FnMut() -> bool) -> bool {
    smol::block_on(future::or(
        async {
            while !reached() {
                future::yield_now().await;
            }
            true
        },
        async {
            Timer::after(COUNTED_WITHIN).await;
            false
        },
    ))
}

/// Opens a session on a host for `app`'s tab, publishes it, and attaches a remote tab to it,
/// with `config` on both ends.
pub(super) struct Linked {
    host: Arc<caudra_acp::AcpHost>,
    tab: Tab,
    pub(super) local: AgentHandles,
    pub(super) remote: AgentHandles,
    pub(super) remote_app: App,
    publication: caudra_acp::Publication,
}

impl Linked {
    fn open(app: &mut App, config: &AgentConfig) -> Self {
        Self::open_after(app, config, |_| {})
    }

    /// As [`Self::open`], with `before_join` run on the host's tab before the remote tab
    /// attaches.
    fn open_after(app: &mut App, config: &AgentConfig, before_join: impl FnOnce(&App)) -> Self {
        Self::open_with(app, config, |_| {}, before_join)
    }

    /// As [`Self::open_after`], with `prepare` run on the host's tab before it opens the session.
    pub(super) fn open_with(
        app: &mut App,
        config: &AgentConfig,
        prepare: impl FnOnce(&mut Tab),
        before_join: impl FnOnce(&App),
    ) -> Self {
        Self::open_under(app, config, prepare, before_join, None)
    }

    /// As [`Self::open_with`], over a link held to `policy`.
    pub(super) fn open_under(
        app: &mut App,
        config: &AgentConfig,
        prepare: impl FnOnce(&mut Tab),
        before_join: impl FnOnce(&App),
        policy: Option<PolicySource>,
    ) -> Self {
        let mut tab = Tab::new(&app.storage, app, Arc::new(PendingProvider));
        let host = serving_host(app.storage.clone(), test_model());
        tab.opener = host_tab_on(&host);
        prepare(&mut tab);
        let local = tab.open_app(app, config.clone());
        local.attach_app(app);
        before_join(app);
        let session = app.state.session.id;
        let publication =
            smol::block_on(host.publisher().publish(session, AgentMode::Build)).unwrap();
        let mut remote_app = test_app();
        Arc::make_mut(&mut remote_app.state.session).id = session;
        remote_app.features = config.features;
        remote_app.restore_autopilot(client_limits());
        let remote = AgentHandles::attach(
            &remote_opener_under(&host, policy),
            Open::Running { session },
            tab.params(&remote_app, config.clone(), Arc::default()),
            McpConfigErrors::new(PathBuf::new()),
        )
        .unwrap();
        remote.attach_app(&mut remote_app);
        Self {
            host,
            tab,
            local,
            remote,
            remote_app,
            publication,
        }
    }

    pub(super) fn close(mut self) {
        self.remote.close();
        drop(self.publication);
        self.local.close();
        drop(self.host);
    }
}

#[test]
fn a_remote_tab_shows_and_reads_what_the_hosts_tab_does() {
    let mut app = test_app();
    let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
    let host = serving_host(app.storage.clone(), test_model());
    tab.opener = host_tab_on(&host);
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut local = tab.open_app(&app, config.clone());
    local.attach_app(&mut app);
    let mode_locally = local.execution_mode.load_full();
    let session = app.state.session.id;
    let publication = smol::block_on(host.publisher().publish(session, AgentMode::Build)).unwrap();
    let mut remote_app = test_app();
    let mut remote = AgentHandles::attach(
        &remote_opener(&host),
        Open::Running { session },
        tab.params(&remote_app, config, Arc::default()),
        McpConfigErrors::new(PathBuf::new()),
    )
    .unwrap();
    let mode_remotely = remote.execution_mode.load_full();
    remote.attach_app(&mut remote_app);
    let counted = context_counted(&local);

    let runtime = remote_app.session_runtime.clone().unwrap();
    let (relay, relayed) = flume::unbounded();
    remote_app.session_runtime = Some(Arc::new(CommandHook::queries_relayed(
        Arc::clone(&runtime),
        relay,
    )));
    let _ = remote_app.poll_main_context();
    remote_app.follow_session(SessionQuery::RequestPrefix(None));
    remote_app.follow_session(SessionQuery::PendingRequest(REQUEST_ID.into()));
    let asked = remote_app.take_pending_answers();
    let asks = asked.len();
    remote_app.session_runtime = Some(runtime);
    for (reply, answer) in relayed.drain() {
        reply.send(answer.recv().unwrap());
    }
    for landing in asked {
        smol::block_on(landing)(&mut remote_app);
    }
    let read_locally = app.session_context(ContextKey::Main);
    let read_remotely = remote_app.session_context(ContextKey::Main);
    let bound_locally = app.main_prompt().map(|prompt| prompt.system.clone());
    let bound_remotely = remote_app.main_prompt().map(|prompt| prompt.system.clone());
    remote_app.state.system_prompt_profile = Some(Arc::new(SystemPromptProfile::builtin(
        PROFILE,
        PROFILE,
        String::new(),
        PROFILE,
    )));
    remote_app.execute_system_prompt();
    let shared = (
        remote_app.runtime_in_process,
        remote_app.context_store.is_some(),
        remote_app.subagent_history.is_some(),
        remote_app.btw_prompt.is_some(),
        remote_app.tools_preview_source.is_some(),
    );
    let (shown_locally, shown_remotely) = (sections(&app), sections(&remote_app));
    remote.close();
    drop(publication);
    local.close();

    assert!(counted, "{CONTEXT_NEVER_LANDED}");
    assert_eq!(shown_remotely, shown_locally, "{SECTION_DIVERGED}");
    assert_eq!(mode_remotely, mode_locally, "{SECTION_DIVERGED}");
    assert_eq!(
        shared,
        (false, false, false, false, false),
        "{SHARED_LOCALLY}"
    );
    assert!(read_locally.is_some(), "{CONTEXT_NEVER_LANDED}");
    assert_eq!(read_remotely, read_locally, "{READ_DIVERGED}");
    assert_eq!(asks, 3, "{UNASKED}");
    assert!(bound_locally.is_some(), "{CONTEXT_NEVER_LANDED}");
    assert_eq!(bound_remotely, bound_locally, "{READ_DIVERGED}");
    assert!(!remote_app.system_prompt_modal.edited(), "{EDIT_GUESSED}");
}

#[test_case(true ; "with_a_workflow_runtime")]
#[test_case(false ; "without_one")]
fn a_remote_tab_follows_the_workflow_runs_the_hosts_tab_shows(workflows: bool) {
    let mut app = test_app();
    let config = AgentConfig {
        features: if workflows {
            FeatureFlags::NONE.with(Feature::Workflows)
        } else {
            FeatureFlags::NONE
        },
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);
    linked
        .tab
        .permissions
        .set_session_mode(Some(PermissionMode::Yolo));
    let available = (
        linked.remote_app.workflow.available(),
        app.workflow.available(),
    );
    let mut started = !workflows;
    if workflows {
        linked.remote_app.execute_builtin_workflow(
            crate::app::workflow::REVIEW_CHANGES_WORKFLOW,
            REVIEWED_SCOPE,
        );
        started = within(|| {
            let _ = linked.remote_app.poll_workflow_replies();
            !linked.remote_app.workflow.runs().is_empty()
        });
    }
    let host_runs = || {
        linked
            .local
            .workflow_handle()
            .map(|workflow| workflow.state().runs.clone())
            .unwrap_or_default()
    };
    let converged = within(|| {
        linked.remote.apply_to_app(&mut linked.remote_app);
        linked.remote_app.workflow.runs() == host_runs()
    });
    let shown = (
        linked.remote_app.workflow.runs().to_vec(),
        linked.remote.active_workflow_runs(),
    );
    let hosts = (host_runs(), linked.local.active_workflow_runs());
    linked.close();

    assert!(started, "{NEVER_STARTED}");
    assert_eq!(available, (workflows, workflows), "{RUNS_DIVERGED}");
    assert!(converged, "{RUNS_DIVERGED}");
    assert_eq!(shown, hosts, "{RUNS_DIVERGED}");
    assert_eq!(hosts.1, usize::from(workflows), "{NEVER_STARTED}");
}

/// What the host's running conversation took of a pick the tab made while it ran, and whether
/// the tab shows the pick as pending.
fn pick_while_running(app: &mut App, host: &AgentHandles) -> (Option<ThinkingConfig>, bool) {
    let live = &host.cancels.control().live;
    app.status = Status::Streaming;
    app.forward_main(SettingsChange::thinking(ThinkingConfig::Off));
    let shown = app
        .main_control
        .as_ref()
        .is_some_and(|control| control.live.is_pending());
    within(|| live.is_pending());
    for landing in app.take_pending_answers() {
        smol::block_on(landing)(app);
    }
    (
        live.take_pending().and_then(|change| change.thinking),
        shown,
    )
}

/// Whether the host's runtime still holds a pick the tab made while its run ran once the
/// session's next run began, and whether the tab still shows it.
fn pick_across_runs(app: &mut App, host: &AgentHandles) -> (bool, bool) {
    let live = &host.cancels.control().live;
    app.status = Status::Streaming;
    app.forward_main(SettingsChange::thinking(ThinkingConfig::Off));
    within(|| live.is_pending());
    app.follow_runs(&mut Envelope {
        event: AgentEvent::TextDelta {
            text: NEXT_RUN_TEXT.into(),
        },
        subagent: None,
        run_id: app.run_id + 1,
        workflow: None,
        task: None,
    });
    let shown = app
        .main_control
        .as_ref()
        .is_some_and(|control| control.live.is_pending());
    (live.take_pending().is_some(), shown)
}

#[test]
fn a_remote_tab_hands_a_pick_to_the_hosts_running_conversation_as_its_tab_does() {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);

    let (taken_locally, shown_locally) = pick_while_running(&mut app, &linked.local);
    let (taken_remotely, shown_remotely) =
        pick_while_running(&mut linked.remote_app, &linked.local);
    linked.close();

    assert_eq!(taken_locally, Some(ThinkingConfig::Off), "{PICK_DIVERGED}");
    assert_eq!(taken_remotely, taken_locally, "{PICK_DIVERGED}");
    assert!(shown_locally, "{PICK_UNSHOWN}");
    assert!(shown_remotely, "{PICK_UNSHOWN}");
}

#[test]
fn a_remote_tab_shows_a_pick_until_its_hosts_next_run_began() {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);

    let locally = pick_across_runs(&mut app, &linked.local);
    let remotely = pick_across_runs(&mut linked.remote_app, &linked.local);
    linked.close();

    assert_eq!(locally, (true, true), "{PICK_LOST}");
    assert_eq!(remotely, (true, false), "{PICK_LINGERED}");
}

/// Whether `app` found `request_id` open when it answered it.
fn answer_from(app: &mut App, request_id: &str) -> bool {
    let (heard, open) = flume::bounded(1);
    app.answer_question(request_id, ANSWER_TEXT.into(), move |_, answered| {
        let _ = heard.send(answered);
    });
    let landed = within(|| {
        for landing in app.take_pending_answers() {
            smol::block_on(landing)(app);
        }
        !open.is_empty()
    });
    assert!(landed, "{NEVER_LANDED}");
    open.try_recv().unwrap()
}

/// What the host's question heard from `app`, and whether `app` found it open the first time
/// and again after it was answered.
fn answering(app: &mut App, host: &AgentHandles) -> (Option<String>, bool, bool) {
    let question = smol::block_on(host.answers.ask(
        &caudra_agent::EventSender::new(flume::unbounded().0, 0),
        caudra_agent::types::QuestionEvent::default(),
    ));
    let first = answer_from(app, question.request_id());
    let again = answer_from(app, question.request_id());
    (question.try_recv().ok(), first, again)
}

#[test]
fn a_remote_tab_answers_the_hosts_question_as_its_tab_does() {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);

    let locally = answering(&mut app, &linked.local);
    let remotely = answering(&mut linked.remote_app, &linked.local);
    let shared = linked.remote_app.answers.is_some();
    linked.close();

    assert_eq!(
        locally,
        (Some(ANSWER_TEXT.into()), true, false),
        "{ANSWER_DIVERGED}"
    );
    assert_eq!(remotely, locally, "{ANSWER_DIVERGED}");
    assert!(!shared, "{SHARED_LOCALLY}");
}

/// What `app`'s `answer` to the host's prompt for `command` showed and did: whether the call
/// ran, the lifetimes of the rules it filed in the host's `permissions`, whether the prompt
/// stayed, and what the tab flashed.
fn permission_answered(
    app: &mut App,
    permissions: &Arc<PermissionManager>,
    command: &str,
    answer: PermissionAnswer,
) -> (bool, Vec<PermissionLifetime>, bool, Option<String>) {
    let filed = || {
        permissions
            .structured_rule_inventory()
            .unwrap()
            .into_iter()
            .map(|record| record.rule.lifetime)
            .collect::<Vec<_>>()
    };
    let before = filed();
    let manager = Arc::clone(permissions);
    let (event_tx, event_rx) = flume::unbounded();
    let event_sender = EventSender::new(event_tx, app.run_id);
    let (abandon, cancel) = CancelToken::new();
    let input = serde_json::json!({"command": command});
    let scopes = PermissionScopes::single(command.into());
    // The call runs only while this thread drives it, so nothing it does races the answer.
    let executor = LocalExecutor::new();
    let enforcing = executor.spawn(async move {
        manager
            .enforce(
                &ToolKey::native(SHELL_TOOL_NAME),
                &scopes,
                &input,
                &event_sender,
                Some(&caudra_agent::AnswerBroker::default()),
                PERMISSION_REQUEST,
                &cancel,
                None,
            )
            .await
    });
    let envelope = smol::block_on(executor.run(event_rx.recv_async())).unwrap();
    assert!(matches!(envelope.event, AgentEvent::PermissionRequest(_)));
    app.finish_permission_jobs();
    app.permission_prompt.open(
        PERMISSION_REQUEST.into(),
        ToolKey::native(SHELL_TOOL_NAME),
        vec![command.into()],
        None,
    );
    app.request_permission_answer(PermissionDecision {
        request_id: PERMISSION_REQUEST.into(),
        answer,
    });
    app.finish_permission_jobs();
    let open = app.permission_prompt.is_open();
    let flashed = app.status_bar.flash_text().map(String::from);
    // Only a call still asking waits for its run to be abandoned. An answered one ends by
    // itself, and abandoning it before it acted on an allow would refuse the call.
    if open {
        drop(abandon);
    }
    let ran = smol::block_on(executor.run(enforcing)).is_ok();
    let mut rules = filed();
    for lifetime in before {
        if let Some(kept) = rules.iter().position(|rule| *rule == lifetime) {
            rules.remove(kept);
        }
    }
    (ran, rules, open, flashed)
}

#[test_case(PermissionAnswer::AllowOnce, true, true, &[] ; "allow_once")]
#[test_case(PermissionAnswer::AllowSession, true, true, &[PermissionLifetime::Conversation] ; "allow_session")]
#[test_case(PermissionAnswer::AllowAlwaysLocal, true, true, &[PermissionLifetime::Project] ; "allow_always_local")]
#[test_case(PermissionAnswer::AllowAlwaysGlobal, true, true, &[PermissionLifetime::Global] ; "allow_always_global")]
#[test_case(PermissionAnswer::Deny, true, false, &[] ; "deny")]
#[test_case(PermissionAnswer::DenyWithGuidance(ANSWER_TEXT.into()), true, false, &[] ; "deny_with_guidance")]
#[test_case(PermissionAnswer::DenyAlwaysLocal, true, false, &[PermissionLifetime::Project] ; "deny_always_local")]
#[test_case(PermissionAnswer::DenyAlwaysGlobal, true, false, &[PermissionLifetime::Global] ; "deny_always_global")]
#[test_case(PermissionAnswer::AllowAlwaysLocal, false, false, &[] ; "allow_always_unsaved")]
#[test_case(PermissionAnswer::DenyAlwaysGlobal, false, false, &[] ; "deny_always_unsaved")]
fn a_remote_tab_answers_the_hosts_permission_prompt_as_its_tab_does(
    answer: PermissionAnswer,
    persistent: bool,
    ran: bool,
    filed: &[PermissionLifetime],
) {
    let mut app = test_app();
    if persistent {
        app.permissions = Arc::new(PermissionManager::new_persistent_in(
            PermissionsConfig::default(),
            app.permissions.project_cwd(),
            Arc::default(),
            app.storage.clone(),
        ));
    }
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);
    let permissions = Arc::clone(&app.permissions);

    let locally = permission_answered(&mut app, &permissions, LOCAL_COMMAND, answer.clone());
    let remotely =
        permission_answered(&mut linked.remote_app, &permissions, REMOTE_COMMAND, answer);
    let shared = Arc::ptr_eq(&linked.remote_app.permissions, &permissions);
    linked.close();

    let unsaved = (!persistent).then(|| PERMISSION_NOT_SAVED.to_owned());
    assert_eq!(
        locally,
        (ran, filed.to_vec(), !persistent, unsaved),
        "{PROMPT_DIVERGED}"
    );
    assert_eq!(remotely, locally, "{PROMPT_DIVERGED}");
    assert!(!shared, "{SHARED_LOCALLY}");
}

/// A host that refuses an answer, as one does a rule its link may not file, leaves the remote
/// tab's prompt as a rule the tab could not save leaves it, and closes one for a single call or
/// for a request the host no longer holds, as the tab closes one its manager no longer holds.
#[test_case(PermissionAnswer::AllowAlwaysLocal, true, true ; "an_allow_rule")]
#[test_case(PermissionAnswer::DenyAlwaysGlobal, true, true ; "a_deny_rule")]
#[test_case(PermissionAnswer::AllowOnce, true, false ; "a_single_call")]
#[test_case(PermissionAnswer::AllowAlwaysLocal, false, false ; "a_request_gone")]
fn a_remote_tab_shows_an_answer_its_host_did_not_take_as_its_tab_does(
    answer: PermissionAnswer,
    refused: bool,
    kept: bool,
) {
    let mut app = test_app();
    let (control, session) = SessionController::channel(ControlCapabilities::all());
    app.session_runtime = Some(Arc::new(control));
    app.runtime_in_process = false;
    app.permission_prompt.open(
        PERMISSION_REQUEST.into(),
        ToolKey::native(SHELL_TOOL_NAME),
        vec![REMOTE_COMMAND.into()],
        None,
    );
    let host = std::thread::spawn(move || {
        let Ok(SessionRequest::Command(SessionCommand::PermissionAnswer { reply, .. })) =
            session.recv()
        else {
            panic!("{UNASKED}");
        };
        reply.send(match refused {
            true => Err(ControlError::Failed(ANSWER_REFUSED.into())),
            false => Ok(false),
        });
    });

    app.request_permission_answer(PermissionDecision {
        request_id: PERMISSION_REQUEST.into(),
        answer,
    });
    app.finish_permission_jobs();
    host.join().unwrap();

    assert_eq!(
        (app.status_bar.flash_text(), app.permission_prompt.is_open()),
        (kept.then_some(PERMISSION_NOT_SAVED), kept),
        "{PROMPT_DIVERGED}"
    );
}

/// What `app` shows of its session's spend once it heard the host count `expected`.
fn spend_shown(app: &mut App, handles: &AgentHandles, expected: f64) -> (Option<f64>, TokenUsage) {
    within(|| {
        while let Ok(envelope) = handles.agent_rx.try_recv() {
            app.update(Msg::Agent(Box::new(envelope)));
        }
        app.state.cost == Some(expected)
    });
    (app.state.cost, app.state.token_usage)
}

/// A side spend a tab makes, as `/extract` does, the host counts once as the session's own, and
/// every tab on the session shows it, wherever the tab that spent runs.
#[test]
fn a_remote_tab_spends_on_its_hosts_session_as_its_tab_does() {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);
    let spend = || ClientSpend {
        provider: LEDGER_PROVIDER.into(),
        account: None,
        model: LEDGER_MODEL.into(),
        purpose: LedgerPurpose::Extract,
        usage: SIDE_USAGE,
        cost: Some(LEDGER_COST),
        billing: Billing::Api,
    };

    app.settle_side_spend(spend());
    let once = (
        spend_shown(&mut app, &linked.local, LEDGER_COST),
        spend_shown(&mut linked.remote_app, &linked.remote, LEDGER_COST),
    );
    linked.remote_app.settle_side_spend(spend());
    let twice = (
        spend_shown(&mut app, &linked.local, 2.0 * LEDGER_COST),
        spend_shown(&mut linked.remote_app, &linked.remote, 2.0 * LEDGER_COST),
    );
    linked.close();

    let counted = |times: u64| {
        (
            Some(times as f64 * LEDGER_COST),
            TokenUsage {
                input: times * SIDE_USAGE.input,
                output: times * SIDE_USAGE.output,
                ..TokenUsage::default()
            },
        )
    };
    assert_eq!(once, (counted(1), counted(1)), "{SPEND_DIVERGED}");
    assert_eq!(twice, (counted(2), counted(2)), "{SPEND_DIVERGED}");
}

/// What a tab holds of its session on facts only the tab knows.
#[derive(Clone, Copy, Debug)]
enum Hold {
    NextTurn,
    AutomaticRuns,
    Peer,
    Submissions,
    AutomationDelivery,
}

impl Hold {
    /// Has `app` hold the session through `handles`, or let it go.
    fn set(self, app: &mut App, handles: &AgentHandles, held: bool) {
        match self {
            Self::NextTurn => handles.allow_next_turn(!held),
            Self::AutomaticRuns => {
                app.automatic_wakes_suppressed = held;
                handles.allow_automatic_runs(app);
            }
            Self::Peer => handles.hold_peer(&app.peer_hold, held, held),
            Self::Submissions => {
                app.plan_choice_pending.store(held, Ordering::Relaxed);
                handles.refuse_submissions(app);
            }
            Self::AutomationDelivery => handles.allow_automation_delivery(!held),
        }
    }

    /// Whether the session `host` runs is held so.
    fn held(self, host: &AgentHandles) -> bool {
        match self {
            Self::NextTurn => host.queue.turn_held(),
            Self::AutomaticRuns => host.queue.automatic_held(),
            Self::Peer => host.queue.peer_hold().blocked() && host.queue.peer_hold().paused(),
            Self::Submissions => {
                let (reply, admitted) = ControlReply::channel();
                host.runtime_control()
                    .request(
                        SessionCommand::Goal(GoalRequest::Set {
                            condition: String::new(),
                            reply,
                        })
                        .into(),
                    )
                    .unwrap();
                admitted.recv().unwrap().unwrap()
                    == GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(
                        crate::app::queue::MODE_DECISION_PENDING.into(),
                    ))
            }
            Self::AutomationDelivery => !host.automation_delivery_allowed(),
        }
    }
}

/// Whether the host's session took `app`'s hold, then its letting go.
fn holding(kind: Hold, app: &mut App, handles: &AgentHandles, host: &AgentHandles) -> (bool, bool) {
    kind.set(app, handles, true);
    let held = within(|| kind.held(host));
    kind.set(app, handles, false);
    (held, within(|| !kind.held(host)))
}

#[test_case(Hold::NextTurn ; "next_turn")]
#[test_case(Hold::AutomaticRuns ; "automatic_runs")]
#[test_case(Hold::Peer ; "peer")]
#[test_case(Hold::Submissions ; "submissions")]
#[test_case(Hold::AutomationDelivery ; "automation_delivery")]
fn a_remote_tab_holds_its_hosts_session_as_its_tab_does(kind: Hold) {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);

    let locally = holding(kind, &mut app, &linked.local, &linked.local);
    let remotely = holding(kind, &mut linked.remote_app, &linked.remote, &linked.local);
    linked.close();

    assert_eq!(locally, (true, true), "{HOLD_DIVERGED}");
    assert_eq!(remotely, locally, "{HOLD_DIVERGED}");
}

/// R-CBYDESIGN: a prompt a remote tab sends waits behind the hold its host keeps on its next
/// turn, and runs once the host lets go. The host's guards decide when it runs, never the tab.
#[test]
fn a_remote_tabs_prompt_waits_behind_its_hosts_held_turn() {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let linked = Linked::open(&mut app, &config);
    linked.local.allow_next_turn(false);
    let held = within(|| linked.local.queue.turn_held());

    let outcome = smol::block_on(controller_prompt(&linked.remote_app, HELD_PROMPT));
    let waiting = linked.local.queue.sender().len();
    linked.local.allow_next_turn(true);
    let ran = within(|| linked.local.queue.sender().is_empty());
    linked.close();

    assert!(held, "{HOST_UNHELD}");
    assert!(matches!(outcome, QueueOutcome::Queued(_)), "{outcome:?}");
    assert_eq!(waiting, 1, "{HOST_GUARD_SKIPPED}");
    assert!(ran, "{HOST_GUARD_SKIPPED}");
}

/// Whether `app`'s engagement reached the host's session, which the host then stops.
fn engaging(app: &mut App, host: &AgentHandles) -> bool {
    app.engage_autopilot(false);
    let engaged = within(|| host.events.snapshot().state.autopilot.is_some());
    stop_autopilot(host);
    engaged && within(|| host.events.snapshot().state.autopilot.is_none())
}

/// Stops the engagement of `host`'s session by command.
fn stop_autopilot(host: &AgentHandles) {
    let (reply, stopped) = ControlReply::channel();
    host.runtime_control()
        .request(
            SessionCommand::Autopilot {
                request: AutopilotRequest::Stop {
                    by: AutopilotStopper::Command,
                },
                reply,
            }
            .into(),
        )
        .unwrap();
    stopped.recv().unwrap().unwrap();
}

/// Whether `app` took up the engaged autopilot its session's record holds, and decides the plan
/// its session implements.
fn runs_autopilot_itself(app: &mut App) -> (bool, bool) {
    let stored = AutopilotHandle::default();
    stored.engage(false, None);
    let mut session = AppSession::clone(&app.state.session);
    session.meta.autopilot = stored.stored().map(Box::new);
    app.state.session = Arc::new(session);
    app.restore_autopilot(AutopilotConfig::default());
    (
        app.state.autopilot.is_engaged() && app.take_autopilot_check(),
        app.implement_handoff.is_some(),
    )
}

/// The limits a remote tab's own config holds, which its host's never are.
fn client_limits() -> AutopilotConfig {
    AutopilotConfig {
        max_continuations: Some(1),
        max_cost: Some(0.5),
        max_minutes: Some(2),
        error_retries: 1,
    }
}

fn host_limits() -> AutopilotConfig {
    AutopilotConfig {
        max_continuations: Some(40),
        max_cost: Some(12.0),
        max_minutes: Some(90),
        error_retries: 6,
    }
}

fn decided(seq: u32, autopilot: &AutopilotHandle) -> AutopilotDecision {
    AutopilotDecision {
        seq,
        at_ms: autopilot.now_ms(),
        kind: DecisionKind::Permission,
        action: ActionName::Allow,
        subject: DECISION_SUBJECT.into(),
        reason: DECISION_REASON.into(),
        agent: None,
        tool_use_id: None,
        history_len: 0,
        model: None,
        usage: None,
        cost: None,
        engagement: autopilot.engagement(),
        item: None,
        payload: None,
        outcome: None,
    }
}

/// Sets a goal on the host's session and engages its autopilot, which then decides.
fn pursue_goal(host: &App) {
    host.state.goal.set(GOAL_CONDITION).unwrap();
    let autopilot = &host.state.autopilot;
    autopilot.engage(true, Some(GOAL_CONDITION.into()));
    for seq in 1..=DECISIONS {
        autopilot.record(decided(seq, autopilot));
    }
}

/// `text` with its digits masked: a remote tab's clocks run on from what its host last sent,
/// so they trail the host's own by the time the link took.
pub(super) fn unclocked(text: &str) -> String {
    text.chars()
        .map(|char| if char.is_ascii_digit() { '#' } else { char })
        .collect()
}

/// What `app` shows of its session's goal and autopilot: the screen with its status bar and
/// chip, then the autopilot panel and the goal panel, and what they read from. The workspace
/// each test app opens in is left out, and so are the clocks and the animated splash.
fn goal_shown(app: &mut App) -> String {
    let workspace = app.state.session.cwd.clone();
    let screen = |app: &mut App| rendered_wide(app, SCREEN_WIDTH);
    let shown = |screen: String| unclocked(&screen.replace(&workspace, ""));
    let status = shown(
        screen(app)
            .chars()
            .skip(usize::from(SCREEN_WIDTH) * (SCREEN_ROWS - STATUS_ROWS))
            .collect(),
    );
    app.open_autopilot_panel(PanelTab::Status);
    let autopilot = shown(screen(app));
    app.autopilot_panel.close();
    app.open_goal_panel(PanelTab::Status);
    let goal = shown(screen(app));
    app.goal_panel.close();
    let mut held_goal = app.state.goal.stored();
    held_goal.log = None;
    if let Some(active) = held_goal.active.as_mut() {
        active.elapsed_ms = 0;
    }
    let mut engagement = app.state.autopilot.stored();
    if let Some(engagement) = engagement.as_mut() {
        engagement.elapsed_ms = 0;
    }
    let chip = app.autopilot_chip().map(|chip| AutopilotChip {
        summary: unclocked(&chip.summary),
        ..chip
    });
    format!(
        "{status}\n{autopilot}\n{goal}\n{held_goal:?}\n{engagement:?}\n{:?}\n{:?}\n{chip:?}",
        app.state.autopilot.limits(),
        app.state.autopilot.recent_decisions(),
    )
}

#[test]
fn a_remote_tab_joined_after_decisions_shows_its_hosts_goal_and_autopilot() {
    let mut app = test_app();
    app.restore_autopilot(host_limits());
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open_after(&mut app, &config, pursue_goal);

    let shown = within(|| goal_shown(&mut app) == goal_shown(&mut linked.remote_app));
    let limits = linked.remote_app.state.autopilot.limits();
    let decisions = linked.remote_app.state.autopilot.recent_decisions().len();
    let chipped = linked.remote_app.autopilot_chip().is_some();
    stop_autopilot(&linked.local);
    let followed = within(|| {
        app.autopilot_chip().is_none() && goal_shown(&mut app) == goal_shown(&mut linked.remote_app)
    });
    linked.close();

    assert!(shown, "{GOAL_DIVERGED}");
    assert_eq!(limits, host_limits(), "{HOST_LIMITS}");
    assert_eq!(decisions, DECISIONS as usize, "{DECISIONS_DIVERGED}");
    assert!(chipped, "{GOAL_DIVERGED}");
    assert!(followed, "{GOAL_DIVERGED}");
}

#[test]
fn a_remote_tab_engages_its_hosts_autopilot_as_its_tab_does() {
    let mut app = test_app();
    app.restore_autopilot(AutopilotConfig::default());
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open(&mut app, &config);

    let locally = engaging(&mut app, &linked.local);
    let remotely = engaging(&mut linked.remote_app, &linked.local);
    let in_process = runs_autopilot_itself(&mut app);
    let copied = runs_autopilot_itself(&mut linked.remote_app);
    linked.close();

    assert!(locally, "{ENGAGEMENT_DIVERGED}");
    assert_eq!(remotely, locally, "{ENGAGEMENT_DIVERGED}");
    assert_eq!(in_process, (true, true), "{RAN_LOCALLY}");
    assert_eq!(copied, (false, false), "{RAN_LOCALLY}");
}
