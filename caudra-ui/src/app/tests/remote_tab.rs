//! A tab whose session another process runs, which reads it through a native channel as the
//! host's own tab reads it in place.

use std::time::Duration;

use caudra_acp::Open;
use caudra_agent::context::ContextKey;
use caudra_agent::prompt::profile::SystemPromptProfile;
use caudra_agent::session::query::SessionQuery;
use caudra_agent::{AgentConfig, McpConfigErrors, SettingsChange};
use caudra_config::{Feature, FeatureFlags};
use caudra_providers::ThinkingConfig;
use caudra_storage::sessions::PermissionMode;
use smol::{Timer, future};
use test_case::test_case;

use super::*;
use crate::agent::AgentHandles;
use crate::test_host::{Tab, opener_on, remote_opener, serving_host};

const COUNTED_WITHIN: Duration = Duration::from_secs(60);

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
fn within(mut reached: impl FnMut() -> bool) -> bool {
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
struct Linked {
    host: Arc<caudra_acp::AcpHost>,
    tab: Tab,
    local: AgentHandles,
    remote: AgentHandles,
    remote_app: App,
    publication: caudra_acp::Publication,
}

impl Linked {
    fn open(app: &mut App, config: &AgentConfig) -> Self {
        let mut tab = Tab::new(&app.storage, app, Arc::new(PendingProvider));
        let host = serving_host(app.storage.clone(), test_model());
        tab.opener = opener_on(&host);
        let local = tab.open_app(app, config.clone());
        local.attach_app(app);
        let session = app.state.session.id;
        let publication =
            smol::block_on(host.publisher().publish(session, AgentMode::Build)).unwrap();
        let mut remote_app = test_app();
        remote_app.features = config.features;
        let remote = AgentHandles::attach(
            &remote_opener(&host),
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

    fn close(mut self) {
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
    tab.opener = opener_on(&host);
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

    let _ = remote_app.poll_main_context();
    remote_app.follow_session(SessionQuery::RequestPrefix(None));
    remote_app.follow_session(SessionQuery::PendingRequest(REQUEST_ID.into()));
    let asked = remote_app.take_pending_answers();
    let asks = asked.len();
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
