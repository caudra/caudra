//! R-4CRESUME: a remote tab shows what its host's reopening found cut off as the host's tab
//! does, and its `/continue` resumes it once across every tab of the session.

use caudra_agent::AgentConfig;
use caudra_agent::restart::{MainState, NOTHING_AWAITS_RESUME, ResumeOffer};
use caudra_agent::session::control::WorkspaceRebindTarget;
use caudra_config::{PermissionsConfig, ResumeInterrupted};
use caudra_storage::background::{StoredTranscript, TaskRecord, TranscriptWrite};
use caudra_storage::now_epoch;
use caudra_storage::sessions::{RuntimeRetry, SessionDatabase, StoredOpenRun};
use serde_json::json;
use test_case::test_case;

use super::remote_tab::{Linked, within};
use super::*;
use crate::app::restart::{INTERRUPTED_NOTICE, RESUMED_NOTICE};

const MAX_AGE_HOURS: u64 = 24;
const TASK_ID: &str = "brave-otter";
const TASK_PROMPT: &str = "Review the parser";
const DIVERGED: &str = "a remote tab must show the cut-off work as the host's tab does";
const RESUMED_TWICE: &str = "the cut-off work must resume once across the session's tabs";
const PENDING_AFTER_RESUME: &str = "a tab joining after the resume must see none pending";
const BACKGROUND_ONLY_KEPT: &str =
    "a resume of background tasks alone must end the other tab's offer as it ends the host tab's";
const UNREFUSED: &str = "a resume nothing awaits must be refused as a task kill is";
const MOVE_DIVERGED: &str = "a resume after a workspace move must restart the cut-off task on the session's background tasks, on either tab";

fn config(configured: ResumeInterrupted) -> AgentConfig {
    AgentConfig {
        resume_interrupted: configured,
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    }
}

/// Saves `app`'s session as one a shutdown cut off, mid-turn when `mid_turn`, with an agent task
/// the main chat started still running when `with_task`.
fn cut_off(app: &mut App, mid_turn: bool, with_task: bool) {
    let session = app.state.session_mut();
    session.updated_at = now_epoch();
    session.meta.open_run = mid_turn.then_some(StoredOpenRun {
        started_at: 0,
        resume_attempts: 0,
        shut_down_at: Some(0),
    });
    app.restore_resumed_session();
    app.storage_writer
        .save_sync(Arc::clone(&app.state.session))
        .unwrap();
    if !with_task {
        return;
    }
    let record = TaskRecord {
        payload: Default::default(),
        owner: Default::default(),
        created_at: 1,
        updated_at: 1,
        sequence: 1,
        task_id: TASK_ID.into(),
        invocation_id: TASK_ID.into(),
        root_call_id: TASK_ID.into(),
        generation: 1,
        state: "running".into(),
        background: true,
        receipt_accepted: true,
        mode: "build".into(),
        request: json!({"call_id": TASK_ID, "label": TASK_ID, "prompt": TASK_PROMPT}),
        outcome: None,
        output_ref: None,
        spec: json!({}),
        events: Vec::new(),
    };
    let history = vec![Message::user(TASK_PROMPT.into())];
    let transcript = StoredTranscript::new(&json!(history).to_string()).unwrap();
    SessionDatabase::open(&app.storage)
        .unwrap()
        .save_background_task_runtime(
            app.state.session.id,
            &record,
            &TranscriptWrite::Save(transcript),
            &RuntimeRetry::new(None, &|| false),
        )
        .unwrap();
}

/// The host's tab and a remote tab on a session reopened with cut-off work, each having taken
/// it as the event loop hands it over.
fn reopened(app: &mut App, configured: ResumeInterrupted, with_task: bool) -> Linked {
    reopened_cut_off(app, configured, true, with_task)
}

/// [`reopened`], cut off mid-turn only when `mid_turn`.
fn reopened_cut_off(
    app: &mut App,
    configured: ResumeInterrupted,
    mid_turn: bool,
    with_task: bool,
) -> Linked {
    cut_off(app, mid_turn, with_task);
    let mut linked = Linked::open_with(
        app,
        &config(configured),
        |tab| tab.without_background = !with_task,
        |_| {},
    );
    let restored = [
        linked
            .local
            .restore_interruption(app, configured, MAX_AGE_HOURS),
        linked
            .remote
            .restore_interruption(&mut linked.remote_app, configured, MAX_AGE_HOURS),
        linked
            .remote
            .restore_interruption(&mut linked.remote_app, configured, MAX_AGE_HOURS),
    ];
    assert_eq!(restored, [true, true, false], "{DIVERGED}");
    linked
}

/// The notices a tab shows of the cut-off work, and the chats it opened for its tasks.
fn shown(app: &mut App) -> (Vec<String>, Vec<String>) {
    let chat = app.main_chat();
    let notices = (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .filter(|message| {
            message.role == DisplayRole::Notice
                && (message.text.starts_with(INTERRUPTED_NOTICE)
                    || message.text.starts_with(RESUMED_NOTICE))
        })
        .map(|message| message.text.clone())
        .collect();
    let mut chats: Vec<_> = app.chat_index.keys().cloned().collect();
    chats.sort();
    (notices, chats)
}

/// Lands every answer `app` waits on from its session's runtime.
fn land_answers(app: &mut App) {
    for landing in app.take_pending_answers() {
        smol::block_on(landing)(app);
    }
}

#[test_case(ResumeInterrupted::Ask ; "ask")]
#[test_case(ResumeInterrupted::Off ; "off")]
fn a_remote_tab_shows_the_cut_off_work_as_its_hosts_tab_does(configured: ResumeInterrupted) {
    let mut app = test_app();
    let mut linked = reopened(&mut app, configured, true);

    let (on_host, on_remote) = (shown(&mut app), shown(&mut linked.remote_app));
    linked.close();

    assert_eq!(on_remote, on_host, "{DIVERGED}");
    assert_eq!(on_host.0.len(), 1, "{DIVERGED}");
    assert_eq!(on_host.1, [TASK_ID], "{DIVERGED}");
}

#[test_case(false ; "the_host_tab_first")]
#[test_case(true ; "the_remote_tab_first")]
fn continue_on_either_tab_resumes_the_cut_off_turn_once(remote_first: bool) {
    let mut app = test_app();
    let mut linked = reopened(&mut app, ResumeInterrupted::Ask, false);
    let offered = shown(&mut linked.remote_app).0;

    let host_restarted = if remote_first {
        let _ = linked.remote_app.continue_run();
        land_answers(&mut linked.remote_app);
        let resumed = within(|| linked.local.restored.resume_offer() == ResumeOffer::Resumed);
        assert!(resumed, "{RESUMED_TWICE}");
        let dropped = app.sync_interrupted();
        dropped && !app.continue_run().is_empty()
    } else {
        let restarted = !app.continue_run().is_empty();
        let _ = linked.remote_app.continue_run();
        land_answers(&mut linked.remote_app);
        restarted
    };
    let offer = linked.local.restored.resume_offer();
    let remote_offers = linked.remote_app.remote_resume.is_some();
    let host_offers = app.interrupted.is_some();
    let (on_host, on_remote) = (shown(&mut app).0, shown(&mut linked.remote_app).0);
    linked.close();

    assert_eq!(on_remote, on_host, "{DIVERGED}");
    assert_eq!(offered.len(), 1, "{DIVERGED}");
    assert_eq!(host_restarted, !remote_first, "{RESUMED_TWICE}");
    assert_eq!(offer, ResumeOffer::Resumed, "{RESUMED_TWICE}");
    assert!(!remote_offers && !host_offers, "{RESUMED_TWICE}");
}

#[test]
fn a_remote_tab_joining_after_the_resume_shows_none_pending() {
    let mut app = test_app();
    cut_off(&mut app, true, false);
    let mut claimed = false;
    let mut linked = Linked::open_with(
        &mut app,
        &config(ResumeInterrupted::Ask),
        |_| {},
        |app| {
            let reminder = app.session_reminder.as_ref().unwrap();
            claimed = within(|| reminder.view().is_some()) && reminder.claim_resume();
        },
    );
    let handed_over = linked.remote.restore_interruption(
        &mut linked.remote_app,
        ResumeInterrupted::Ask,
        MAX_AGE_HOURS,
    );
    let notices = shown(&mut linked.remote_app).0;
    let offers = linked.remote_app.remote_resume.is_some();
    linked.close();

    assert!(claimed, "{PENDING_AFTER_RESUME}");
    assert!(handed_over, "{PENDING_AFTER_RESUME}");
    assert!(notices.is_empty() && !offers, "{PENDING_AFTER_RESUME}");
}

#[test]
fn a_remote_tabs_resume_nothing_awaits_is_refused_as_a_task_kill_is() {
    let mut app = test_app();
    let mut linked = reopened(&mut app, ResumeInterrupted::Ask, false);
    app.session_reminder.as_ref().unwrap().supersede();

    let _ = linked.remote_app.continue_run();
    land_answers(&mut linked.remote_app);
    let flashed = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    linked.close();

    assert!(
        flashed.is_some_and(|text| text.contains(NOTHING_AWAITS_RESUME)),
        "{UNREFUSED}"
    );
}

/// What the tab that did not resume shows once the other resumed the main chat's background
/// tasks alone, which starts no run, whether it dropped its offer, and whether any tab still
/// offers one.
fn resumed_on_the_other_tab(remote_resumes: bool) -> (Vec<String>, bool, bool) {
    let mut app = test_app();
    let mut linked = reopened_cut_off(&mut app, ResumeInterrupted::Ask, false, true);
    let background_only = app.interrupted.as_ref().is_some_and(|interruption| {
        interruption.main == MainState::AwaitingBackground
            && interruption.work.resumable().next().is_some()
    });
    let dropped = if remote_resumes {
        let _ = linked.remote_app.continue_run();
        land_answers(&mut linked.remote_app);
        within(|| {
            linked
                .local
                .restore_interruption(&mut app, ResumeInterrupted::Ask, MAX_AGE_HOURS)
        })
    } else {
        let _ = app.continue_run();
        within(|| {
            linked.remote.restore_interruption(
                &mut linked.remote_app,
                ResumeInterrupted::Ask,
                MAX_AGE_HOURS,
            )
        })
    };
    let observer = match remote_resumes {
        true => shown(&mut app).0,
        false => shown(&mut linked.remote_app).0,
    };
    let offers = app.interrupted.is_some() || linked.remote_app.remote_resume.is_some();
    linked.close();
    (observer, background_only && dropped, offers)
}

#[test]
fn a_background_only_resume_ends_a_remote_tabs_offer_as_it_ends_the_host_tabs() {
    let (on_remote, remote_dropped) = {
        let (shown, dropped, offers) = resumed_on_the_other_tab(false);
        assert!(!offers, "{BACKGROUND_ONLY_KEPT}");
        (shown, dropped)
    };
    let (on_host, host_dropped, host_offers) = resumed_on_the_other_tab(true);

    assert!(remote_dropped && host_dropped, "{BACKGROUND_ONLY_KEPT}");
    assert!(!host_offers, "{BACKGROUND_ONLY_KEPT}");
    assert_eq!(on_remote, on_host, "{DIVERGED}");
    assert_eq!(on_host.len(), 2, "{DIVERGED}");
}

/// Moves the session to another directory while its cut-off work awaits a resume, then has the
/// remote tab, else the host's tab, resume it in build mode. Whether the move kept the session's
/// background tasks and the offer, and whether the cut-off task then restarted on them.
fn continued_after_a_move(remote_resumes: bool) -> (bool, bool) {
    let mut app = test_app();
    let mut linked = reopened_cut_off(&mut app, ResumeInterrupted::Ask, false, true);
    let runtime = linked.local.background().unwrap();
    let moved_to = private_tempdir();
    let receipt = linked
        .local
        .request_rebind(
            WorkspaceRebindTarget::Local {
                cwd: moved_to.path().to_path_buf(),
                permissions: PermissionsConfig::default(),
            },
            &app,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    linked.local.follow_boundary(&receipt, &mut app);
    let kept = linked
        .local
        .background()
        .is_some_and(|moved| moved.same_runtime(&runtime))
        && linked.local.restored.resume_offer() == ResumeOffer::Open;
    linked
        .local
        .execution_mode
        .store(Arc::new(AgentMode::Build));
    if remote_resumes {
        let _ = linked.remote_app.continue_run();
        land_answers(&mut linked.remote_app);
    } else {
        let _ = app.continue_run();
    }
    let restarted = within(|| runtime.active_count() > 0);
    linked.close();
    (kept, restarted)
}

#[test]
fn continue_after_a_move_restarts_the_cut_off_task_as_the_hosts_tab_does() {
    let on_host = continued_after_a_move(false);
    let on_remote = continued_after_a_move(true);

    assert_eq!(on_remote, on_host, "{MOVE_DIVERGED}");
    assert_eq!(on_host, (true, true), "{MOVE_DIVERGED}");
}
