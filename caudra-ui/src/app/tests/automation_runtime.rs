use super::AUTH_REQUEST;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::AgentEvent;
use caudra_agent::automation::handle::AutomationHandle;
use caudra_agent::automation::manager::RuntimeDeps;
use caudra_agent::automation::testing::{AutomationFixture, BootHold};
use caudra_agent::session::{PlanEntry, SaveResponder, SessionRuntimes};
use caudra_automation::event::{InputKind, SessionStatus};
use caudra_automation::request::{AutomationError, AutomationRequest};
use caudra_automation::snapshot::{
    AutomationEvent, AutomationState, ErrorView, FiringStatus, FiringSummary, PauseSource,
    SettleBlocker,
};
use caudra_config::ToolKey;
use caudra_providers::AutomationEventOrigin;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{StoredAutomationControls, StoredPauseSource};
use ratatui::layout::Rect;
use serde_json::json;
use test_case::test_case;

use super::{
    App, Msg, PendingInput, Status, cancel_app, chord, click_at, click_status, kb, open_question,
    press_chord, rendered, rendered_wide, screen_hit, test_app, type_and_submit,
};
use crate::AppSession;
use crate::app::automation::{
    ARMED_PREFIX, ARMS_ONCE_SAVED, AutomationLink, DISARMED_PREFIX, FAILED_AT_LINE, INSPECTOR_HINT,
    InputWait,
};
use crate::app::{AUTOMATION_NOTICE_PREFIX, Mode, PlanState};
use crate::components::automation_inspector::{AutomationAction, EMPTY_CATALOG, LOADING};
use crate::components::command::words::{ARM_ARG, DISARM_ARG};
use crate::components::status_bar::{AutomationChip, StatusBarHitTarget};

pub(crate) const COURIER_MESSAGE: &str = "check CI";
const COURIER: &str = "courier";
const AUTOMATIONS_COMMAND: &str = "/automations";
const MISSING: &str = "missing";
const LINE: u32 = 7;
const OTHER_LINE: u32 = 8;
const ERROR_KIND: &str = "runtime";
const ERROR_MESSAGE: &str = "boom";
/// No state reaches this revision in a test, so a write at it conflicts.
const WRONG_REVISION: u64 = 1_000;
const ANSWER_DROPPED: &str = "an answer for a session the tab has left must not land";
const ONE_FLASH_A_MINUTE: &str = "a second failure within the minute must not flash again";
const FIRING_SHOWN: &str = "the inspector must open on the trace of the delivery clicked";
/// Wide enough that the trace heading shows the whole firing id.
const INSPECTOR_WIDTH: u16 = 160;
const ARMED_TRIGGER: &str = r#"triggers: [{ kind: "armed" }]"#;
const STORED_ARMED: &str = "nightly";
const NOTICE: &str = "another goal is active";
const PLAN_FILE: &str = "plan.md";
const TOOL: &str = "bash";
const PERMISSION_ID: &str = "permission";
const PERMISSION_ARG: &str = "execute";
const PROMPT: &str = "carry on";
const RUN_ID: u64 = 1;
const STATUS_SINCE: i64 = 0;
const COURIER_QUEUED: &str = "the courier must queue its message as it is armed";
const CONTROLS_SAVED: &str = "a session its runtime serves must save the runtime's controls";
const OPENING_ANSWERED: &str =
    "the opening must ask for other sessions' automations and the script it opens on";
const EVENT_WAIT: Duration = Duration::from_secs(30);
const BOOT_HELD: &str = "the runtime's boot must reach the hold";
const BOOTING_SHOWN: &str = "an inspector opened during the boot must say it is loading";
const BOOTED_LISTED: &str = "the inspector must list the scripts once the runtime booted";

/// A runtime of an app's session in the app's state directory, with a fixture's scripts and
/// clock, linked the way `AgentHandles::start_automations` links it.
pub(crate) struct LinkedAutomations {
    handle: AutomationHandle,
    work: SessionRuntimes,
    /// Every event from the start, beside the app's own: the handle's feed is the one the
    /// session serves, so a second reader of it would take events from the session.
    events: flume::Receiver<AutomationEvent>,
    _fixture: AutomationFixture,
}

impl LinkedAutomations {
    /// The session's record goes first: arming waits on it. A joined tab keeps no record of its
    /// host's session, so one its host has not stored yet is stored as the host's opener would.
    fn new(app: &mut App, fixture: AutomationFixture, launch: &[&str]) -> Self {
        if app.runtime_in_process {
            app.save_answered().recv().unwrap().unwrap();
        } else if AppSession::load(app.state.session.id, &app.storage).is_err() {
            app.storage_writer
                .save_sync(Arc::clone(&app.state.session))
                .unwrap();
        }
        Self::spawn(app, fixture, launch)
    }

    /// The courier's script in a session with no record yet, so what it arms waits for one.
    fn unsaved(app: &mut App) -> Self {
        Self::spawn(app, courier_fixture(), &[])
    }

    fn spawn(app: &mut App, fixture: AutomationFixture, launch: &[&str]) -> Self {
        let work = SessionRuntimes::new(
            app.state.session.id,
            PlanEntry::Keep,
            SaveResponder::Subscribers,
        );
        let events = work.subscribe();
        let automations = smol::block_on(work.start_automations(RuntimeDeps {
            state_dir: app.storage.clone(),
            facts: app.automation_facts(false, None, STATUS_SINCE),
            ..fixture.deps(app.state.session.id, launch)
        }))
        .unwrap();
        let handle = automations.handle().clone();
        app.automation = AutomationLink::new(automations);
        Self {
            handle,
            work,
            events,
            _fixture: fixture,
        }
    }

    pub(crate) fn idle(app: &mut App) -> Self {
        Self::new(app, AutomationFixture::default(), &[])
    }

    /// Armed from the command line with a courier whose `next` message already waits.
    pub(crate) fn courier(app: &mut App) -> Self {
        let linked = Self::new(app, courier_fixture(), &[COURIER]);
        while !linked
            .handle
            .state()
            .recent
            .iter()
            .any(|firing| !firing.status.is_pending())
        {
            linked
                .events
                .recv_timeout(EVENT_WAIT)
                .expect(COURIER_QUEUED);
        }
        assert_eq!(linked.handle.state().outbox.len(), 1, "{COURIER_QUEUED}");
        linked
    }

    /// Waits until the runtime has handled everything sent to it before.
    fn sync(&self) {
        smol::block_on(self.handle.request(AutomationRequest::List)).unwrap();
    }

    pub(crate) fn state(&self) -> Arc<AutomationState> {
        self.sync();
        self.handle.state()
    }

    pub(crate) fn stop(self) {
        smol::block_on(self.work.shutdown(|| ())).unwrap();
    }
}

/// A user script that queues its `next` message as it is armed.
fn courier_fixture() -> AutomationFixture {
    let fixture = AutomationFixture::default();
    fixture.script(
        &fixture.user_scripts(),
        COURIER,
        ARMED_TRIGGER,
        &format!(r#"await message("{COURIER_MESSAGE}");"#),
    );
    fixture
}

fn automations_command(app: &mut App, args: &str) {
    type_and_submit(app, &format!("{AUTOMATIONS_COMMAND} {args}"));
}

fn inspect_courier() -> AutomationRequest {
    AutomationRequest::Inspect {
        name: COURIER.into(),
        session_id: None,
    }
}

/// Opens the inspector on the courier and lands both answers the opening asks for, in
/// whichever order they come.
fn open_inspector_on_courier(app: &mut App) {
    app.open_automation_inspector(Some(COURIER));
    let answered = [app.await_automation_reply(), app.await_automation_reply()];
    assert!(
        answered.contains(&inspect_courier())
            && answered.contains(&AutomationRequest::Sessions { limit: None }),
        "{OPENING_ANSWERED}: {answered:?}"
    );
}

/// The courier's firing, as a script error at `line` would have ended it.
fn failure(linked: &LinkedAutomations, line: Option<u32>) -> AutomationEvent {
    let firing = linked.state().recent[0].clone();
    AutomationEvent::Firing {
        firing: Box::new(FiringSummary {
            status: FiringStatus::Failed,
            error: Some(ErrorView {
                kind: ERROR_KIND.into(),
                message: ERROR_MESSAGE.into(),
                line,
                column: None,
            }),
            ..firing
        }),
        absorbed: None,
    }
}

fn armed_courier(unseen_failures: usize) -> AutomationChip {
    AutomationChip {
        armed: 1,
        unseen_failures,
    }
}

pub(super) fn start_a_run(app: &mut App) {
    app.status = Status::Streaming;
    app.run_id = RUN_ID;
}

pub(super) fn press_esc_twice_during_a_run(app: &mut App) {
    start_a_run(app);
    cancel_app(app);
}

pub(super) fn press_ctrl_c_during_a_run(app: &mut App) {
    start_a_run(app);
    app.update(Msg::Key(kb::QUIT.to_key_event()));
}

pub(super) fn cancel_the_question(app: &mut App) {
    start_a_run(app);
    open_question(app);
    let _ = rendered(app);
    app.update(Msg::Key(kb::QUIT.to_key_event()));
}

fn permission_prompt(app: &mut App) {
    app.permission_prompt.open(
        PERMISSION_ID.into(),
        ToolKey::native(TOOL),
        vec![PERMISSION_ARG.into()],
        None,
    );
}

fn auth_retry(app: &mut App) {
    app.pending_input = PendingInput::AuthRetry {
        waiters: HashMap::from([(None, AUTH_REQUEST.into())]),
    };
}

fn ready_plan(app: &mut App) {
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(PathBuf::from(PLAN_FILE));
    app.plan_form.on_plan_ready();
}

fn ready_plan_during_a_run(app: &mut App) {
    ready_plan(app);
    start_a_run(app);
}

#[test_case(press_esc_twice_during_a_run, Some(PauseSource::User) ; "esc_esc_during_a_run")]
#[test_case(press_ctrl_c_during_a_run, Some(PauseSource::User) ; "ctrl_c_during_a_run")]
#[test_case(cancel_the_question, Some(PauseSource::User) ; "question_cancel")]
#[test_case(cancel_app, None ; "esc_esc_while_idle")]
fn stopping_the_run_pauses_every_automation_of_the_session(
    stop: fn(&mut App),
    expected: Option<PauseSource>,
) {
    let mut app = test_app();
    let linked = LinkedAutomations::idle(&mut app);

    stop(&mut app);

    let pause = linked.state().session.controls.pause.clone();
    assert_eq!(pause.map(|latch| latch.source), expected);
    linked.stop();
}

#[test]
fn a_prompt_from_the_user_lifts_the_pause() {
    let mut app = test_app();
    let linked = LinkedAutomations::idle(&mut app);
    app.pause_automations();
    assert!(linked.state().session.controls.pause.is_some());

    type_and_submit(&mut app, PROMPT);

    assert_eq!(linked.state().session.controls.pause, None);
    linked.stop();
}

#[test_case(|_| {}, false, None ; "nothing")]
#[test_case(|_| {}, true, Some(InputKind::Messages) ; "held_messages")]
#[test_case(permission_prompt, true, Some(InputKind::Permission) ; "a_permission_prompt_before_held_messages")]
#[test_case(open_question, false, Some(InputKind::Question) ; "a_question")]
#[test_case(auth_retry, false, Some(InputKind::Auth) ; "an_auth_retry")]
#[test_case(ready_plan, false, Some(InputKind::Plan) ; "a_ready_plan")]
#[test_case(ready_plan_during_a_run, false, None ; "a_plan_while_the_run_goes_on")]
fn the_session_waits_on_a_person_for_what_holds_it(
    setup: fn(&mut App),
    held_messages: bool,
    expected: Option<InputKind>,
) {
    let mut app = test_app();
    setup(&mut app);
    assert_eq!(
        app.input_wait(held_messages).map(|wait| wait.input),
        expected
    );
}

#[test]
fn a_permission_wait_names_the_tool_it_asks_for() {
    let mut app = test_app();
    permission_prompt(&mut app);
    assert_eq!(
        app.input_wait(false),
        Some(InputWait {
            input: InputKind::Permission,
            tool: Some(TOOL.into()),
        })
    );
}

#[test_case(|_| {}, false, SessionStatus::Idle ; "idle")]
#[test_case(|_| {}, true, SessionStatus::NeedsInput ; "held_messages")]
#[test_case(ready_plan, false, SessionStatus::Idle ; "a_ready_plan")]
#[test_case(start_a_run, false, SessionStatus::Working ; "a_run")]
#[test_case(permission_prompt, false, SessionStatus::NeedsInput ; "a_permission_prompt")]
fn facts_show_the_status_peers_see(
    setup: fn(&mut App),
    held_messages: bool,
    expected: SessionStatus,
) {
    let mut app = test_app();
    setup(&mut app);
    assert_eq!(
        app.automation_facts(held_messages, None, STATUS_SINCE)
            .status,
        expected
    );
}

#[test_case(start_a_run ; "a_run_goes_on")]
#[test_case(|app| { press_chord(app, chord::HELP); } ; "a_modal_is_open")]
#[test_case(|app| app.cancelling_run = Some(RUN_ID) ; "a_cancel_is_in_flight")]
#[test_case(|app| app.observe_automations(false, None, vec![SettleBlocker::PromptQueued]) ; "unsettled")]
#[test_case(|app| app.pause_automations() ; "paused")]
fn a_delivery_waits_while_the_session_cannot_take_its_turn(hold: fn(&mut App)) {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    assert!(app.automation_delivery_due());

    hold(&mut app);
    linked.sync();

    assert!(!app.automation_delivery_due());
    linked.stop();
}

/// A goal delivery the runtime refused reaches the tab as a notice, which flashes.
#[test]
fn a_notice_flashes_with_the_automation_that_sent_it() {
    let mut app = test_app();

    let _ = app.handle_automation_event(AutomationEvent::Notice {
        automation: COURIER.into(),
        fire_id: None,
        text: NOTICE.into(),
    });

    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("{AUTOMATION_NOTICE_PREFIX} {COURIER}: {NOTICE}").as_str())
    );
}

#[test]
fn a_save_keeps_what_the_runtime_holds_for_the_session() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    app.pause_automations();
    linked.sync();

    app.checkpoint();

    let stored = app
        .state
        .session
        .meta
        .automations
        .clone()
        .expect(CONTROLS_SAVED);
    assert_eq!(stored.armed, [COURIER]);
    assert_eq!(
        stored.pause.map(|latch| latch.source),
        Some(StoredPauseSource::User)
    );
    linked.stop();
}

#[test_case(false ; "no_runtime")]
#[test_case(true ; "the_runtime_of_another_session")]
fn without_its_runtime_a_save_keeps_the_stored_controls(stale_runtime: bool) {
    let mut app = test_app();
    let linked = stale_runtime.then(|| LinkedAutomations::courier(&mut app));
    let stored = StoredAutomationControls {
        armed: vec![STORED_ARMED.into()],
        ..StoredAutomationControls::default()
    };
    let session = app.state.session_mut();
    session.id = SessionId::generate();
    session.meta.automations = Some(stored.clone());

    app.checkpoint();

    assert_eq!(app.state.session.meta.automations, Some(stored));
    if let Some(linked) = linked {
        linked.stop();
    }
}

#[test_case(&format!("{DISARM_ARG} {COURIER}"), &format!("{DISARMED_PREFIX}{COURIER}") ; "disarm")]
#[test_case(&format!("{ARM_ARG} {COURIER}"), &format!("{ARMED_PREFIX}{COURIER}") ; "arm_again")]
#[test_case(
    &format!("{ARM_ARG} {MISSING}"),
    &AutomationError::UnknownAutomation { name: MISSING.into() }.to_string();
    "refused"
)]
fn an_arming_from_the_command_line_flashes_what_the_runtime_answered(args: &str, expected: &str) {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);

    automations_command(&mut app, args);
    app.await_automation_reply();

    assert_eq!(app.status_bar.flash_text(), Some(expected));
    linked.stop();
}

#[test]
fn an_arming_in_an_unsaved_session_says_it_arms_once_saved() {
    let mut app = test_app();
    let linked = LinkedAutomations::unsaved(&mut app);

    automations_command(&mut app, &format!("{ARM_ARG} {COURIER}"));
    app.await_automation_reply();

    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("{COURIER}{ARMS_ONCE_SAVED}").as_str())
    );
    linked.stop();
}

#[test]
fn an_answer_for_a_session_the_tab_has_left_is_dropped() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    automations_command(&mut app, &format!("{DISARM_ARG} {COURIER}"));
    app.state.session_mut().id = SessionId::generate();

    app.await_automation_reply();

    assert_eq!(app.status_bar.flash_text(), None, "{ANSWER_DROPPED}");
    linked.stop();
}

/// A conflicting state write lands in the inspector, which asks for the script again.
#[test]
fn an_answer_reaches_the_inspector_and_what_it_asks_next_goes_out() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    open_inspector_on_courier(&mut app);

    app.handle_automation_action(AutomationAction::Request(AutomationRequest::SetState {
        name: COURIER.into(),
        state: json!({}),
        expected_revision: WRONG_REVISION,
    }));
    app.await_automation_reply();

    assert_eq!(app.await_automation_reply(), inspect_courier());
    linked.stop();
}

#[test]
fn an_event_while_the_inspector_is_open_asks_again_for_what_moved() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    open_inspector_on_courier(&mut app);
    smol::block_on(linked.handle.request(AutomationRequest::Disarm {
        name: COURIER.into(),
    }))
    .unwrap();
    let disarmed = linked.state().find(COURIER).cloned().unwrap();

    let _ = app.handle_automation_event(AutomationEvent::Automation(Box::new(disarmed)));

    assert_eq!(app.await_automation_reply(), inspect_courier());
    assert_eq!(app.status_bar.automations(), &AutomationChip::default());
    linked.stop();
}

#[test]
fn failures_count_on_the_chip_and_flash_once_until_the_inspector_shows_them() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);

    let _ = app.handle_automation_event(failure(&linked, Some(LINE)));
    let _ = app.handle_automation_event(failure(&linked, Some(OTHER_LINE)));

    assert_eq!(app.status_bar.automations(), &armed_courier(2));
    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("{COURIER}{FAILED_AT_LINE}{LINE}{INSPECTOR_HINT}").as_str()),
        "{ONE_FLASH_A_MINUTE}"
    );

    automations_command(&mut app, "");
    let _ = app.handle_automation_event(failure(&linked, None));

    assert!(app.automation_inspector.is_open());
    assert_eq!(app.status_bar.automations(), &armed_courier(0));
    linked.stop();
}

#[test]
fn an_inspector_opened_during_the_boot_lists_the_scripts_once_booted() {
    let mut app = test_app();
    let hold = BootHold::of(app.state.session.id);
    let linked = LinkedAutomations::new(&mut app, courier_fixture(), &[]);
    assert!(hold.entered(EVENT_WAIT), "{BOOT_HELD}");

    automations_command(&mut app, "");
    let booting = rendered_wide(&mut app, INSPECTOR_WIDTH);
    drop(hold);
    smol::block_on(linked.handle.booted());
    let _ = app.poll_automations();
    let booted = rendered_wide(&mut app, INSPECTOR_WIDTH);

    assert!(
        booting.contains(LOADING) && !booting.contains(EMPTY_CATALOG),
        "{BOOTING_SHOWN}"
    );
    assert!(booted.contains(COURIER), "{BOOTED_LISTED}");
    linked.stop();
}

#[test]
fn the_chip_counts_what_is_armed_and_a_click_on_it_opens_the_inspector() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    let _ = app.poll_automations();
    assert_eq!(app.status_bar.automations(), &armed_courier(0));

    assert!(click_status(&mut app, StatusBarHitTarget::Automations).is_empty());

    assert!(app.automation_inspector.is_open());
    linked.stop();
}

#[test]
fn a_click_on_a_delivery_opens_the_inspector_on_its_firing() {
    let mut app = test_app();
    let linked = LinkedAutomations::courier(&mut app);
    let fire_id = linked.state().recent[0].fire_id.clone();
    let _ = app.chats[0].handle_event(
        AgentEvent::Injected {
            text: COURIER_MESSAGE.into(),
            message_id: None,
            task_event: None,
            peer_event: None,
            automation_event: Some(AutomationEventOrigin {
                automation: COURIER.into(),
                fire_id: fire_id.clone(),
                seq: 0,
            }),
            autopilot_event: None,
        },
        None,
    );
    let (row, column) = screen_hit(&mut app, COURIER);

    click_at(&mut app, Rect::new(column, row, 1, 1));

    assert!(app.automation_inspector.is_open());
    assert!(
        rendered_wide(&mut app, INSPECTOR_WIDTH).contains(&fire_id),
        "{FIRING_SHOWN}"
    );
    linked.stop();
}
