use std::path::{Path, PathBuf};
use std::slice;
use std::sync::Arc;

use arc_swap::ArcSwapOption;

use caudra_agent::autopilot::{
    ActionName, AutopilotCaveat, AutopilotDecision, DecisionKind, DecisionOutcome, EngagementSpend,
    StoodDown,
};
use caudra_agent::permissions::{AutopilotNote, PermissionRequest};
use caudra_agent::session::control::{ClientImplement, RunController};
use caudra_agent::types::{Answerer, AutopilotEvent};
use caudra_agent::{AgentEvent, DoneReason, GoalVerdict};
use caudra_config::{AutopilotConfig, ToolKey};
use caudra_hooks::event::{AutopilotView, InputKind, SessionStatus, StartedBy};
use caudra_hooks::snapshot::PauseSource;
use caudra_providers::transcript_pages::TRANSCRIPT_PAGE_MESSAGES;
use caudra_providers::{AutopilotMessageKind, AutopilotOrigin, Message, TokenUsage};
use caudra_storage::autopilot::{
    AutopilotEnd, AutopilotStopper, StoredAutopilotDecision, StoredAutopilotEngagement,
};
use caudra_storage::goal_log::GoalEvaluationOutcome;
use caudra_storage::sessions::SessionDatabase;
use crossterm::event::{KeyCode, KeyEvent};
use test_case::test_case;

use super::goal_log::{EVALUATION as GOAL_EVALUATION, check as goal_check};
use super::hook_runtime::{
    LinkedHooks, cancel_the_question, press_ctrl_c_during_a_run, press_esc_twice_during_a_run,
    start_a_run,
};
use super::{
    App, BlockKind, HANDOFF_PLAN_CONTENT, Msg, Notification, PaneState, PaneStatus, PlanState,
    Status, agent_msg, btw_ready_app, btw_ready_like, build_app, cancel_app, click_status,
    done_event, drain_writer, key, open_question, plan_app, queued_msg, rendered, rendered_wide,
    tempdir_app, test_app, test_model, test_writer,
};
use crate::AppSession;
use crate::app::Mode;
use crate::app::autopilot::{
    ENDED_ROW, ENGAGED_ROW, NOT_ENGAGED_MSG, PLAN_LEFT_TO_YOU, decision_body, ended_row,
};
use crate::app::hooks::InputWait;
use crate::components::audit_log::{PanelAction, PanelTab, ROW_NOT_LOADED};
use crate::components::autopilot_panel::{
    ANSWERED_TAG, CANCELLED_TAG, DENIED_UNATTENDED_TAG, ENGAGED_STATE, ENGAGEMENT_HEADER,
    ERROR_END, HUMAN_FIRST_TAG, MODEL_KEY, NO_ENTRIES, REASON_SEPARATOR, STOP_KEY, STOPPED,
    SUPERSEDED_TAG, TAKEN_OVER_TAG, WAITING_STATE, end_reason,
};
use crate::components::goal_panel::not_met_row;
use crate::components::keybindings::key as kb;
use crate::components::status_bar::StatusBarHitTarget;
use crate::components::{DisplayMessage, DisplayRole, Overlay};
use caudra_agent::session::persist::AutopilotWrite;

const AUTOPILOT: &str = "/autopilot";
const AUTOPILOT_LOG: &str = "/autopilot log";
/// Wide enough that the Log shows its list and detail side by side.
const LOG_WIDTH: u16 = 160;
const LIVE_SUBJECT: &str = "cargo clippy";
const UNSHOWN_SUBJECT: &str = "a row the transcript never drew";
/// Enough rows after a decision to scroll it out of a frame.
const TRANSCRIPT_ROWS: usize = 60;
const AUTOPILOT_OFF: &str = "/autopilot off";
const AUTOPILOT_GOAL: &str = "/autopilot the tests pass";
const GOAL: &str = "the tests pass";
const HAND_SET_GOAL: &str = "/goal the build is green";
const GOAL_CLEAR: &str = "/goal clear";
const SEQ: u32 = 0;
const AUTOPILOT_ENGAGEMENT: u32 = 1;
/// The run `agent_msg` sends under.
const RUN_ID: u64 = 1;
const DECISION_SUBJECT: &str = "bash";
const DECISION_REASON: &str = "the tests need running";
const SHARED_HANDLE: &str = "the agents must read the session's own handle";
const STOP_IS_KEPT: &str = "only the user's stops end autopilot";
const PANEL_OPENS: &str = "an engaged session's bare /autopilot opens the panel";
const PERMISSION_ID: &str = "autopilot-permission";
const PERMISSION_TOOL: &str = "bash";
const PERMISSION_COMMAND: &str = "cargo test";
const ESCALATION_REASON: &str = "the user must choose";
const RETRY_ATTEMPT: u32 = 2;
const RETRY_LIMIT: u32 = 5;
const RETRY_DELAY_MS: u64 = 30_000;
const RETRY_ERROR: &str = "overloaded";
const PARTIAL_TEXT: &str = "partial reply";
const PARTIAL_THINKING: &str = "partial reasoning";
const ANY_KEY: char = 'y';
const CLAIMED: &str = "the first touch takes the card from autopilot";
const STOOD_DOWN: &str = "a decision autopilot stood down from must leave its card to the human";
const NOT_ANSWERED: &str = "the touch that took the card answers nothing";
const KEEPS_ITS_EFFECT: &str = "a key that takes a form still does what it does there";
const NO_NOTICE_WHILE_DECIDING: &str = "a card autopilot is deciding asks nothing of the user";
const DECIDING_KEEPS_FOCUS: &str = "a card autopilot is deciding takes nothing from the user";
const PERMISSION_DIR: &str = "/tmp";
const PLAN_FILE: &str = "plan.md";
const STATUS_SINCE: i64 = 0;
const NOT_HUMAN_INPUT: &str =
    "what autopilot does in the user's place must leave the hook pause latch alone";
const TURN_STARTED: &str = "autopilot's turn must start";
const IMPLEMENT_UNDECIDED: &str =
    "the app must hand the session what it made of the plan the run chose, once the run ends";
const NOTHING_DONE: &str = "0 continuations";
const SPENT_CONTINUATIONS: u32 = 12;
const SPENT_COST: f64 = 0.42;
const SPENT_MS: u64 = 18 * 60_000;
const SPENT_RETRIES: u32 = 2;
const SPEND_SUMMARY: &str = "12 continuations · $0.42 · 18 min · 2 retries";
const HUMAN_ANSWER: &str = "allow once";
const PLAN_FEEDBACK: &str = "split the second step";
const FIRST_PROMPT: &str = "fix the flaky test";
const SECOND_PROMPT: &str = "now the docs";
const LATER_SEQ: u32 = 1;
const STOOD_DOWN_SEQ: u32 = 2;
const SECOND_ENGAGEMENT: u32 = 2;
const GOAL_CHECK_SEQ: u64 = 1;
const RETITLED_ONCE: &str = "a settled decision keeps its one row, retitled";
const LOGGED_WITHOUT_ACTION: &str = "a decision autopilot stood down from is logged as such";
const SETTLED_BY_THE_USER: &str = "the user's answer to an escalated plan settles it";
const LOG_PLACEMENT: &str =
    "restored log rows sit at their history length, an engagement's start first";
/// Prompts after the first, enough that a restore opens on a tail without it.
const LATER_PROMPTS: usize = 3 * TRANSCRIPT_PAGE_MESSAGES;
const ROW_BUILT_EARLY: &str = "a row before the restored tail must wait for a page to build it";
const JUMP_UNBUILT: &str = "a jump must build the transcript back to the row it names";
const EMPTY_SESSION_KEPT: &str = "an empty session is kept only while autopilot is engaged in it";
const ENGAGEMENT_LOGGED: &str = "a kept session's engagement must reach the log";
const CAVEAT_MODEL: &str = "openai/gpt-6-astra";
const CAVEAT_REASON: &str = "not signed in";
const NO_CHECK_UNENGAGED: &str = "a session never engaged owes no readiness check";
const CHECK_ON_ENGAGE: &str = "an engagement must be checked for what it runs without";
const CHECKED_ONCE: &str = "an engagement is checked once";
const CAVEAT_CHANGES_NOTHING: &str = "a caveat must leave autopilot engaged";
const LEFT_TO_THE_HOST: &str = "a tab with no implement handoff must leave the plan to its host";

fn enable(app: &mut App) {
    app.restore_autopilot(AutopilotConfig::default());
}

fn autopilot_app() -> App {
    let mut app = test_app();
    enable(&mut app);
    app
}

fn engaged_app() -> App {
    let mut app = autopilot_app();
    app.engage_autopilot(false);
    app
}

fn command(app: &mut App, line: &str) {
    app.run_cmdline(line, 0).unwrap();
}

fn stopped(by: AutopilotStopper) -> Option<AutopilotEnd> {
    Some(AutopilotEnd::Stopped { by })
}

fn last_end(app: &App) -> Option<AutopilotEnd> {
    app.state
        .autopilot
        .stored()
        .and_then(|stored| stored.last_end)
}

fn decision(app: &App) -> AutopilotDecision {
    AutopilotDecision {
        seq: SEQ,
        at_ms: app.state.autopilot.now_ms(),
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
        engagement: None,
        item: None,
        payload: None,
        outcome: None,
    }
}

fn cancelled_run(app: &mut App) {
    start_a_run(app);
    app.update(agent_msg(AgentEvent::Done {
        usage: TokenUsage::default(),
        num_turns: 1,
        reason: DoneReason::Cancelled,
    }));
}

fn has_plan_row(app: &mut App, content: &str) -> bool {
    let chat = &mut app.chats[0];
    chat.flush();
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .any(|message| message.role == DisplayRole::Assistant && message.text == content)
}

/// `app` hands the session what it makes of a plan autopilot chose to implement.
fn handing_implement(app: &mut App) -> Arc<ArcSwapOption<ClientImplement>> {
    let handoff = Arc::<ArcSwapOption<ClientImplement>>::default();
    let replies = Arc::clone(&handoff);
    app.implement_handoff = Some(Arc::new(move |decided| {
        replies.store(Some(Arc::new(decided)));
    }));
    handoff
}

/// The opening `app` handed the session for run `chosen_by`, `None` when it left the plan
/// to the user.
fn handed_opening(handoff: &ArcSwapOption<ClientImplement>, chosen_by: u64) -> Option<Message> {
    let decided = handoff.load_full().expect(IMPLEMENT_UNDECIDED);
    assert_eq!(decided.chosen_by, chosen_by, "{IMPLEMENT_UNDECIDED}");
    decided.opening.clone()
}

#[test]
fn the_handle_is_attached_to_the_permissions() {
    let mut app = test_app();

    app.restore_autopilot(AutopilotConfig::default());

    assert!(app.permissions.autopilot().is_some());
}

fn has_autopilot_row(app: &App, text: &str) -> bool {
    let chat = &app.chats[0];
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .any(|message| message.role == DisplayRole::Autopilot && message.text == text)
}

/// The last row of the main transcript, when it is autopilot's.
fn last_autopilot_row(app: &App) -> Option<String> {
    let chat = &app.chats[0];
    chat.message_at(chat.message_count().checked_sub(1)?)
        .filter(|message| message.role == DisplayRole::Autopilot)
        .map(|message| message.text.clone())
}

/// The main transcript's rows for decision `seq`, by text.
fn decision_rows(app: &App, seq: u32) -> Vec<String> {
    let chat = &app.chats[0];
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .filter(|message| message.role == DisplayRole::AutopilotDecision(u64::from(seq)))
        .map(|message| message.text.clone())
        .collect()
}

/// Records the decision on the session's handle, as the agent does, and
/// hands the App the event.
fn log_decision(app: &mut App, kind: DecisionKind, action: ActionName) {
    let decided = AutopilotDecision {
        kind,
        action,
        reason: ESCALATION_REASON.into(),
        ..decision(app)
    };
    let event = app.state.autopilot.record(decided);
    autopilot_event(app, event);
}

#[test]
fn bare_autopilot_engages_opens_the_panel_and_stops() {
    let mut app = autopilot_app();

    command(&mut app, AUTOPILOT);
    assert_eq!(last_autopilot_row(&app).as_deref(), Some(ENGAGED_ROW));
    assert!(
        app.permissions
            .autopilot()
            .is_some_and(|attached| attached.is_engaged()),
        "{SHARED_HANDLE}"
    );

    command(&mut app, AUTOPILOT);
    assert!(app.autopilot_panel.is_open(), "{PANEL_OPENS}");
    app.autopilot_panel.close();

    command(&mut app, AUTOPILOT_OFF);
    assert!(!app.state.autopilot.is_engaged());
    assert_eq!(last_end(&app), stopped(AutopilotStopper::Command));

    command(&mut app, AUTOPILOT_OFF);
    assert_eq!(app.status_bar.flash_text(), Some(NOT_ENGAGED_MSG));
}

#[test]
fn only_a_new_engagement_is_owed_a_readiness_check() {
    let mut app = autopilot_app();
    assert!(!app.take_autopilot_check(), "{NO_CHECK_UNENGAGED}");

    command(&mut app, AUTOPILOT_GOAL);
    assert!(app.take_autopilot_check(), "{CHECK_ON_ENGAGE}");
    assert!(!app.take_autopilot_check(), "{CHECKED_ONCE}");

    command(&mut app, AUTOPILOT_GOAL);
    assert!(!app.take_autopilot_check(), "{CHECKED_ONCE}");
}

#[test_case(AutopilotCaveat::NoDecisionEndpoint ; "no_decision_endpoint")]
#[test_case(AutopilotCaveat::ContentScreeningOff ; "content_screening_off")]
#[test_case(AutopilotCaveat::DelegateUnavailable {
    model: CAVEAT_MODEL.into(),
    reason: CAVEAT_REASON.into(),
} ; "delegate_unavailable")]
fn a_caveat_follows_the_engaged_row(caveat: AutopilotCaveat) {
    let mut app = engaged_app();

    app.note_autopilot_event(AutopilotEvent::Caveat {
        engagement: AUTOPILOT_ENGAGEMENT,
        caveat: caveat.clone(),
    });

    assert_eq!(last_autopilot_row(&app), Some(caveat.to_string()));
    assert!(app.state.autopilot.is_engaged(), "{CAVEAT_CHANGES_NOTHING}");
}

#[test]
fn a_caveat_for_an_engagement_that_ended_shows_nothing() {
    let mut app = engaged_app();
    command(&mut app, AUTOPILOT_OFF);
    let rows = app.chats[0].message_count();

    app.note_autopilot_event(AutopilotEvent::Caveat {
        engagement: AUTOPILOT_ENGAGEMENT,
        caveat: AutopilotCaveat::NoDecisionEndpoint,
    });

    assert_eq!(app.chats[0].message_count(), rows);
}

#[test_case(AUTOPILOT_GOAL, None, true ; "autopilot_sets_it")]
#[test_case(AUTOPILOT_GOAL, Some(HAND_SET_GOAL), false ; "replaced_by_hand")]
#[test_case(AUTOPILOT_GOAL, Some(GOAL_CLEAR), false ; "cleared_by_hand")]
#[test_case(AUTOPILOT, Some(HAND_SET_GOAL), false ; "set_by_hand_while_engaged")]
fn autopilot_owns_only_the_goal_it_set(engage: &str, by_hand: Option<&str>, owns: bool) {
    let mut app = autopilot_app();

    command(&mut app, engage);
    if let Some(line) = by_hand {
        command(&mut app, line);
    }

    assert!(app.state.autopilot.is_engaged());
    assert_eq!(app.state.autopilot.owns_goal(), owns);
}

#[test_case(press_esc_twice_during_a_run, stopped(AutopilotStopper::Interrupt) ; "esc_esc_during_a_run")]
#[test_case(press_ctrl_c_during_a_run, stopped(AutopilotStopper::Interrupt) ; "ctrl_c_during_a_run")]
#[test_case(cancel_the_question, stopped(AutopilotStopper::QuestionCancel) ; "question_cancel")]
#[test_case(cancel_app, None ; "esc_esc_while_idle")]
#[test_case(cancelled_run, None ; "a_cancelled_run")]
fn only_the_users_stops_end_autopilot(stop: fn(&mut App), expected: Option<AutopilotEnd>) {
    let mut app = engaged_app();

    stop(&mut app);

    assert_eq!(
        app.state.autopilot.is_engaged(),
        expected.is_none(),
        "{STOP_IS_KEPT}"
    );
    assert_eq!(last_end(&app), expected);
}

/// The decision's row lands after the session's, and a reload restores
/// both.
#[test]
fn an_engagement_and_its_decisions_survive_a_reload() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    enable(&mut app);
    app.state.goal.set(GOAL).unwrap();
    app.engage_autopilot(true);
    app.run_id = RUN_ID;
    let decision = decision(&app);
    app.update(agent_msg(AgentEvent::Autopilot(AutopilotEvent::Decided(
        Box::new(decision.clone()),
    ))));
    let row = decision_body(&decision.clone().into());
    assert_eq!(decision_rows(&app, SEQ), slice::from_ref(&row));
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, &dir).unwrap();
    let stored = loaded.meta.autopilot.clone();
    assert!(
        stored
            .as_ref()
            .is_some_and(|stored| stored.engaged && stored.owns_goal)
    );

    let mut restored = build_app(dir.clone(), Arc::new(test_writer(dir)));
    restored
        .apply_loaded_session(loaded, &test_model())
        .unwrap();

    assert!(restored.state.autopilot.is_engaged());
    assert!(restored.take_autopilot_check(), "{CHECK_ON_ENGAGE}");
    assert!(restored.goal_checkin_due());
    assert!(has_autopilot_row(&restored, ENGAGED_ROW));
    assert_eq!(decision_rows(&restored, SEQ), [row]);
    assert!(restored.state.autopilot.owns_goal());
    assert_eq!(restored.state.autopilot.recent_decisions(), vec![decision]);
}

fn engage_and_stop(app: &mut App) {
    command(app, AUTOPILOT);
    command(app, AUTOPILOT_OFF);
}

/// Engaging keeps an otherwise empty session, so the engagement's log
/// entry has the session's row to land on. An ended one keeps nothing.
#[test_case(|_| {}, false ; "untouched")]
#[test_case(|app| command(app, AUTOPILOT), true ; "bare_autopilot")]
#[test_case(engage_and_stop, false ; "engaged_then_stopped")]
fn only_a_running_engagement_keeps_an_empty_session(setup: fn(&mut App), kept: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    enable(&mut app);

    setup(&mut app);
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);

    assert_eq!(
        AppSession::load(id, &dir).is_ok(),
        kept,
        "{EMPTY_SESSION_KEPT}"
    );
    let logged: Vec<u32> = SessionDatabase::open(&dir)
        .unwrap()
        .load_autopilot_engagements(id)
        .unwrap()
        .iter()
        .map(|row| row.engagement)
        .collect();
    assert_eq!(
        logged,
        Vec::from_iter(kept.then_some(AUTOPILOT_ENGAGEMENT)),
        "{ENGAGEMENT_LOGGED}"
    );
}

#[test]
fn a_new_session_starts_disengaged() {
    let mut app = engaged_app();

    app.reset_session();

    assert!(app.state.autopilot.stored().is_none());
    assert!(
        app.permissions
            .autopilot()
            .is_some_and(|attached| attached.stored().is_none()),
        "{SHARED_HANDLE}"
    );
}

fn queue_input(app: &mut App) {
    app.queue_and_notify(queued_msg(GOAL));
}

fn stop_autopilot(app: &mut App) {
    command(app, AUTOPILOT_OFF);
}

/// The implement turn is autopilot's, so its text is an observation. The app hands it to
/// the session once the run that chose it is done, and leaves plan mode as it starts.
#[test]
fn autopilot_hands_the_plan_it_chose_to_the_session_once_the_run_ends() {
    let mut app = plan_app();
    enable(&mut app);
    app.engage_autopilot(false);
    let handoff = handing_implement(&mut app);
    let chosen_by = app.run_id;

    app.update(agent_msg(AgentEvent::Autopilot(
        AutopilotEvent::ImplementPlan { seq: SEQ },
    )));
    let actions = app.update(done_event());
    let opening = handed_opening(&handoff, chosen_by).expect(IMPLEMENT_UNDECIDED);
    let planning_until_it_starts = app.state.mode;
    app.begin_session_run(chosen_by + 1, StartedBy::Autopilot);

    assert!(actions.is_empty(), "{IMPLEMENT_UNDECIDED}");
    assert_eq!(
        opening.autopilot_event,
        Some(AutopilotOrigin {
            seq: SEQ,
            kind: AutopilotMessageKind::Implement,
        })
    );
    assert!(
        opening
            .user_text()
            .is_some_and(|text| text.contains(HANDOFF_PLAN_CONTENT))
    );
    assert_eq!(planning_until_it_starts, Mode::Plan);
    assert_eq!(app.state.mode, Mode::Build);
    assert!(has_plan_row(&mut app, HANDOFF_PLAN_CONTENT));
}

/// A stop, or input the user queued while the run went on, leaves the
/// plan to the user.
#[test_case(stop_autopilot, false ; "stopped_first")]
#[test_case(queue_input, true ; "input_queued")]
fn the_user_gets_the_plan_back(before_the_end: fn(&mut App), left_to_you: bool) {
    let mut app = plan_app();
    enable(&mut app);
    app.engage_autopilot(false);
    let handoff = handing_implement(&mut app);
    let chosen_by = app.run_id;
    app.update(agent_msg(AgentEvent::Autopilot(
        AutopilotEvent::ImplementPlan { seq: SEQ },
    )));

    before_the_end(&mut app);
    app.update(done_event());

    assert!(handed_opening(&handoff, chosen_by).is_none());
    assert!(app.state.plan.is_ready());
    assert_eq!(
        app.status_bar.flash_text() == Some(PLAN_LEFT_TO_YOU),
        left_to_you
    );
}

/// A tab with no handoff, as one whose session another host runs, leaves the plan to the
/// host's own controllers: it captures nothing and starts nothing.
#[test]
fn a_tab_with_no_handoff_leaves_the_plan_to_its_host() {
    let mut app = plan_app();
    enable(&mut app);
    app.engage_autopilot(false);
    app.update(agent_msg(AgentEvent::Autopilot(
        AutopilotEvent::ImplementPlan { seq: SEQ },
    )));

    let actions = app.update(done_event());

    assert!(actions.is_empty(), "{LEFT_TO_THE_HOST}");
    assert!(app.implementing.is_none(), "{LEFT_TO_THE_HOST}");
    assert!(app.state.plan.is_ready(), "{LEFT_TO_THE_HOST}");
}

fn noted_request(note: Option<AutopilotNote>) -> Box<PermissionRequest> {
    let mut request = PermissionRequest::from_legacy(
        PERMISSION_ID.into(),
        ToolKey::native(PERMISSION_TOOL),
        vec![PERMISSION_COMMAND.into()],
        serde_json::json!({ "command": PERMISSION_COMMAND }),
        Path::new(PERMISSION_DIR),
        true,
    );
    request.presentation.autopilot = note;
    Box::new(request)
}

fn escalation() -> AutopilotNote {
    AutopilotNote::Escalated {
        reason: ESCALATION_REASON.into(),
    }
}

fn autopilot_event(app: &mut App, event: AutopilotEvent) {
    app.update(agent_msg(AgentEvent::Autopilot(event)));
}

fn decide(app: &mut App, kind: DecisionKind, action: ActionName) {
    let decided = AutopilotDecision {
        kind,
        action,
        reason: ESCALATION_REASON.into(),
        ..decision(app)
    };
    autopilot_event(app, AutopilotEvent::Decided(Box::new(decided)));
}

fn deciding(app: &mut App, kind: DecisionKind) {
    autopilot_event(
        app,
        AutopilotEvent::Deciding {
            seq: SEQ,
            kind,
            subject: DECISION_SUBJECT.into(),
        },
    );
}

fn running_app() -> App {
    let mut app = engaged_app();
    start_a_run(&mut app);
    app
}

fn deciding_permission(app: &mut App) {
    app.update(agent_msg(AgentEvent::PermissionRequest(noted_request(
        Some(AutopilotNote::Deciding),
    ))));
}

fn escalated_permission(app: &mut App) {
    app.update(agent_msg(AgentEvent::PermissionRequest(noted_request(
        Some(escalation()),
    ))));
}

fn deciding_question(app: &mut App) {
    open_question(app);
    deciding(app, DecisionKind::Question);
}

fn escalated_question(app: &mut App) {
    deciding_question(app);
    decide(app, DecisionKind::Question, ActionName::Escalate);
}

fn deciding_plan(app: &mut App) {
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(PathBuf::from(PLAN_FILE));
    app.plan_form.on_plan_ready();
    deciding(app, DecisionKind::Plan);
}

fn escalated_plan(app: &mut App) {
    deciding_plan(app);
    decide(app, DecisionKind::Plan, ActionName::Escalate);
}

#[test]
fn a_retry_drops_the_streamed_text_and_waits_in_the_retry_chip() {
    let mut app = running_app();
    let (control, cmd_rx) = RunController::channel();
    app.run_control = Some(Arc::new(control));
    app.update(agent_msg(AgentEvent::TextDelta {
        text: PARTIAL_TEXT.into(),
    }));
    app.update(agent_msg(AgentEvent::ThinkingDelta {
        text: PARTIAL_THINKING.into(),
    }));

    autopilot_event(
        &mut app,
        AutopilotEvent::Retrying {
            attempt: RETRY_ATTEMPT,
            limit: RETRY_LIMIT,
            delay_ms: RETRY_DELAY_MS,
            error: RETRY_ERROR.into(),
        },
    );

    let chat = &app.chats[0];
    assert!(chat.retry().is_some());
    assert!(chat.streaming_text_is_empty());
    assert!(chat.streaming_thinking_is_empty());
    assert!(last_autopilot_row(&app).is_some_and(|row| row.ends_with(RETRY_ERROR)));
    assert!(click_status(&mut app, StatusBarHitTarget::Retry).is_empty());
    assert!(matches!(
        cmd_rx.try_recv(),
        Ok(crate::agent::AgentCommand::RetryNow)
    ));
}

#[test]
fn the_chip_opens_the_panel_and_its_keys_stop_and_pick_the_model() {
    let mut app = engaged_app();

    assert!(click_status(&mut app, StatusBarHitTarget::Autopilot).is_empty());
    assert!(app.autopilot_panel.is_open());
    assert_eq!(app.autopilot_panel.tab(), PanelTab::Status);
    app.update(Msg::Key(key(KeyCode::Char(MODEL_KEY))));
    assert!(!app.autopilot_panel.is_open());
    assert!(app.model_picker.is_open());
    app.model_picker.close();

    command(&mut app, AUTOPILOT);
    app.update(Msg::Key(key(KeyCode::Char(STOP_KEY))));

    assert!(!app.autopilot_panel.is_open());
    assert_eq!(last_end(&app), stopped(AutopilotStopper::Command));
    assert!(last_autopilot_row(&app).is_some_and(|row| {
        row.starts_with(&format!(
            "{ENDED_ROW}: {}{REASON_SEPARATOR}",
            end_reason(&AutopilotEnd::Stopped {
                by: AutopilotStopper::Command
            })
        ))
    }));
}

/// The Log, read from the session's log and drawn wide.
fn open_log(app: &mut App) -> String {
    command(app, AUTOPILOT_LOG);
    app.autopilot_panel.finish_loading();
    rendered_wide(app, LOG_WIDTH)
}

#[test]
fn autopilot_log_in_a_session_never_engaged_says_there_is_none() {
    let mut app = autopilot_app();

    command(&mut app, AUTOPILOT_LOG);

    assert!(!app.autopilot_panel.is_open());
    assert_eq!(app.status_bar.flash_text(), Some(NO_ENTRIES));
}

#[test]
fn autopilot_log_reads_the_log_after_autopilot_stopped() {
    let mut app = running_app();
    log_decision(&mut app, DecisionKind::Permission, ActionName::Allow);
    command(&mut app, AUTOPILOT_OFF);

    let shown = open_log(&mut app);

    assert_eq!(app.autopilot_panel.tab(), PanelTab::Log);
    assert!(app.autopilot_panel.is_loaded());
    for part in [
        format!("{ENGAGEMENT_HEADER} {AUTOPILOT_ENGAGEMENT}"),
        DECISION_SUBJECT.to_owned(),
    ] {
        assert!(shown.contains(&part), "{part}\n{shown}");
    }
}

#[test]
fn the_log_takes_decisions_made_while_it_is_open() {
    let mut app = running_app();
    let before = open_log(&mut app);
    assert!(!before.contains(LIVE_SUBJECT), "{before}");

    let decided = AutopilotDecision {
        seq: LATER_SEQ,
        subject: LIVE_SUBJECT.into(),
        ..decision(&app)
    };
    let event = app.state.autopilot.record(decided);
    autopilot_event(&mut app, event);
    let shown = rendered_wide(&mut app, LOG_WIDTH);

    assert!(shown.contains(LIVE_SUBJECT), "{shown}");
}

#[test]
fn enter_closes_the_log_on_the_decisions_row() {
    let mut app = running_app();
    log_decision(&mut app, DecisionKind::Permission, ActionName::Allow);
    for line in 0..TRANSCRIPT_ROWS {
        app.main_chat()
            .push(DisplayMessage::new(DisplayRole::User, line.to_string()));
    }
    let before = rendered_wide(&mut app, LOG_WIDTH);
    assert!(!before.contains(DECISION_SUBJECT), "{before}");
    open_log(&mut app);

    app.update(Msg::Key(key(KeyCode::Enter)));
    let after = rendered_wide(&mut app, LOG_WIDTH);

    assert!(!app.autopilot_panel.is_open());
    assert!(!app.chats[0].auto_scroll());
    assert!(after.contains(DECISION_SUBJECT), "{after}");
}

#[test]
fn enter_on_a_row_the_transcript_lacks_keeps_the_log_up() {
    let mut app = engaged_app();
    let unshown = StoredAutopilotDecision {
        subject: UNSHOWN_SUBJECT.into(),
        ..decision(&app).into()
    };
    app.storage_writer.record_autopilot(
        app.state.session.id,
        AutopilotWrite::Decision(Box::new(unshown)),
    );
    let shown = open_log(&mut app);
    assert!(shown.contains(UNSHOWN_SUBJECT), "{shown}");

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.autopilot_panel.is_open());
    assert_eq!(app.status_bar.flash_text(), Some(ROW_NOT_LOADED));
}

/// The engagement's end is announced, for a user who looked away.
#[test]
fn an_end_raises_a_notice() {
    let mut app = engaged_app();

    command(&mut app, AUTOPILOT_OFF);

    let notice = app.take_autopilot_notice();
    assert_eq!(
        notice,
        Some(Notification::AutopilotEnded { reason: STOPPED })
    );
    assert!(!notice.unwrap().is_urgent());
}

/// A notice can reach the system's notification history, so an error's
/// message stays in the transcript row.
#[test]
fn an_error_end_keeps_its_message_out_of_the_notice() {
    let mut app = engaged_app();
    app.run_id = RUN_ID;
    let end = AutopilotEnd::Error {
        message: RETRY_ERROR.into(),
    };

    autopilot_event(
        &mut app,
        AutopilotEvent::Ended {
            reason: end,
            engagement: AUTOPILOT_ENGAGEMENT,
            spend: EngagementSpend::default(),
        },
    );

    let notice = app.take_autopilot_notice().unwrap();
    assert_eq!(notice, Notification::AutopilotEnded { reason: ERROR_END });
    assert!(!notice.message().contains(RETRY_ERROR));
    assert_eq!(
        last_autopilot_row(&app),
        Some(format!(
            "{ENDED_ROW}: {RETRY_ERROR}{REASON_SEPARATOR}{NOTHING_DONE}"
        ))
    );
}

/// The row carries what the engagement spent, and the notice still says
/// only why it ended.
#[test]
fn an_end_row_says_what_the_engagement_spent() {
    let mut app = engaged_app();
    app.run_id = RUN_ID;

    autopilot_event(
        &mut app,
        AutopilotEvent::Ended {
            reason: AutopilotEnd::GoalMet,
            engagement: AUTOPILOT_ENGAGEMENT,
            spend: EngagementSpend {
                continuations: SPENT_CONTINUATIONS,
                cost_usd: SPENT_COST,
                subscription_cost_usd: 0.0,
                elapsed_ms: SPENT_MS,
                retries: SPENT_RETRIES,
            },
        },
    );

    assert_eq!(
        last_autopilot_row(&app),
        Some(format!(
            "{ENDED_ROW}: {}{REASON_SEPARATOR}{SPEND_SUMMARY}",
            end_reason(&AutopilotEnd::GoalMet)
        ))
    );
    assert!(
        !app.take_autopilot_notice()
            .unwrap()
            .message()
            .contains(SPEND_SUMMARY)
    );
}

#[test]
fn there_is_no_chip_without_an_engagement() {
    let mut app = test_app();
    app.engage_autopilot(false);
    command(&mut app, AUTOPILOT_OFF);

    assert_eq!(app.autopilot_chip(), None);
}

#[test_case(false ; "engaged")]
#[test_case(true ; "escalated")]
fn the_chip_counts_continuations_and_says_when_autopilot_waits(escalated: bool) {
    let mut app = running_app();
    if escalated {
        escalated_permission(&mut app);
    }

    let chip = app.autopilot_chip().unwrap();

    assert_eq!(chip.used, 0);
    assert_eq!(chip.limit, AutopilotConfig::default().max_continuations);
    assert_eq!(chip.escalated, escalated);
    let state = if escalated {
        WAITING_STATE
    } else {
        ENGAGED_STATE
    };
    assert!(chip.summary.starts_with(state), "{}", chip.summary);
}

#[test_case(deciding_permission, None ; "permission_while_deciding")]
#[test_case(escalated_permission, Some((DecisionKind::Permission, BlockKind::Permission)) ; "permission_once_escalated")]
#[test_case(deciding_question, None ; "question_while_deciding")]
#[test_case(escalated_question, Some((DecisionKind::Question, BlockKind::Question)) ; "question_once_escalated")]
#[test_case(deciding_plan, None ; "plan_while_deciding")]
#[test_case(escalated_plan, Some((DecisionKind::Plan, BlockKind::Plan)) ; "plan_once_escalated")]
fn a_card_waits_on_the_user_only_once_autopilot_left_it(
    card: fn(&mut App),
    wait: Option<(DecisionKind, BlockKind)>,
) {
    let mut app = running_app();

    card(&mut app);

    let Some((kind, block)) = wait else {
        assert_eq!(app.attention(), None, "{NO_NOTICE_WHILE_DECIDING}");
        assert!(!app.awaiting_input(), "{NO_NOTICE_WHILE_DECIDING}");
        assert_eq!(app.lifecycle_blocker(), None, "{NO_NOTICE_WHILE_DECIDING}");
        assert_eq!(app.pane_status(), PaneStatus::new(PaneState::Working));
        return;
    };
    let notice = Notification::AutopilotNeedsYou { wait: kind };
    assert!(notice.is_urgent());
    assert!(!notice.message().contains(ESCALATION_REASON));
    assert_eq!(
        app.lifecycle_blocker().as_deref(),
        Some(notice.message().as_str())
    );
    assert_eq!(app.attention(), Some(notice));
    assert_eq!(app.pane_status().state, PaneState::Blocked(Some(block)));
}

/// A card autopilot is deciding leaves the modal the user is in alone and
/// lets it keep its keys. Once left to the user, it takes the screen.
#[test]
fn a_deciding_card_waits_behind_a_modal_until_it_is_left_to_the_user() {
    let mut app = running_app();
    app.tools_modal.open();

    deciding_permission(&mut app);
    assert!(app.tools_modal.is_open(), "{DECIDING_KEEPS_FOCUS}");
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.tools_modal.is_open(), "{DECIDING_KEEPS_FOCUS}");
    assert_eq!(
        app.permission_prompt.autopilot_note(),
        Some(&AutopilotNote::Deciding),
        "{DECIDING_KEEPS_FOCUS}"
    );

    app.tools_modal.open();
    app.update(agent_msg(AgentEvent::PermissionRequestUpdated(
        noted_request(Some(escalation())),
    )));

    assert!(!app.tools_modal.is_open());
}

#[test]
fn the_first_key_on_a_deciding_card_takes_it_and_answers_nothing() {
    let mut app = running_app();
    deciding_permission(&mut app);
    let _ = rendered(&mut app);

    app.update(Msg::Key(key(KeyCode::Char(ANY_KEY))));

    assert_eq!(app.permission_prompt.autopilot_note(), None, "{CLAIMED}");
    assert_eq!(
        app.permission_prompt.request_id(),
        Some(PERMISSION_ID),
        "{NOT_ANSWERED}"
    );
}

#[test]
fn a_card_autopilot_answered_goes_away() {
    let mut app = running_app();
    deciding_permission(&mut app);

    app.update(agent_msg(AgentEvent::PermissionRequestResolved {
        request_id: PERMISSION_ID.into(),
        source_request_id: PERMISSION_ID.into(),
        by: Some(Answerer::Autopilot),
    }));

    assert!(!app.permission_prompt.is_open());
}

#[test_case(key(KeyCode::Down), false ; "a_key")]
#[test_case(kb::ASK_BTW.to_key_event(), true ; "f2")]
fn the_first_key_takes_the_question_form_from_autopilot(pressed: KeyEvent, asks_btw: bool) {
    let mut app = running_app();
    btw_ready_like(&mut app, btw_ready_app());
    deciding_question(&mut app);
    let _ = rendered(&mut app);

    app.update(Msg::Key(pressed));
    decide(&mut app, DecisionKind::Question, ActionName::Answer);

    assert!(app.state.autopilot.question_claimed(""), "{CLAIMED}");
    assert_eq!(app.question_form.autopilot_note(), None, "{CLAIMED}");
    assert!(app.question_form.is_open(), "{CLAIMED}");
    assert_eq!(app.btw.is_open(), asks_btw, "{KEEPS_ITS_EFFECT}");
}

#[test]
fn the_delegates_answer_closes_the_question_form() {
    let mut app = running_app();
    deciding_question(&mut app);

    decide(&mut app, DecisionKind::Question, ActionName::Answer);

    assert!(!app.question_form.is_open());
}

/// A decision autopilot stood down from stops saying it is deciding, and
/// the form stays with the human who holds it.
#[test]
fn a_stood_down_decision_leaves_the_question_form_to_the_human() {
    let mut app = running_app();
    deciding_question(&mut app);

    autopilot_event(
        &mut app,
        AutopilotEvent::StoodDown(Box::new(taken_over(DecisionKind::Question))),
    );

    assert_eq!(app.question_form.autopilot_note(), None, "{STOOD_DOWN}");
    assert!(app.question_form.is_open(), "{STOOD_DOWN}");
    assert!(app.autopilot_deciding.is_empty(), "{STOOD_DOWN}");
}

fn taken_over(kind: DecisionKind) -> StoodDown {
    StoodDown {
        seq: SEQ,
        at_ms: 0,
        kind,
        subject: DECISION_SUBJECT.into(),
        item: None,
        agent: None,
        tool_use_id: None,
        history_len: 0,
        engagement: Some(AUTOPILOT_ENGAGEMENT),
        outcome: DecisionOutcome::TakenOver,
    }
}

#[test]
fn a_stood_down_decision_gets_a_row_and_an_action_less_log_entry() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    enable(&mut app);
    app.state.goal.set(GOAL).unwrap();
    app.engage_autopilot(false);
    app.run_id = RUN_ID;
    let stood_down = taken_over(DecisionKind::Permission);

    autopilot_event(
        &mut app,
        AutopilotEvent::StoodDown(Box::new(stood_down.clone())),
    );

    let rows = decision_rows(&app, SEQ);
    assert!(
        rows.iter().any(|row| row
            .lines()
            .next()
            .is_some_and(|title| title.ends_with(TAKEN_OVER_TAG))),
        "{LOGGED_WITHOUT_ACTION}: {rows:?}"
    );
    let id = app.state.session.id;
    drain_writer(app, writer);
    let logged = SessionDatabase::open(&dir)
        .unwrap()
        .load_autopilot_decisions(id)
        .unwrap();
    assert_eq!(
        logged,
        [StoredAutopilotDecision::from(stood_down)],
        "{LOGGED_WITHOUT_ACTION}"
    );
}

fn answered(answer: &str) -> DecisionOutcome {
    DecisionOutcome::Answered {
        answer: answer.into(),
    }
}

#[test_case(DecisionOutcome::HumanFirst { answer: HUMAN_ANSWER.into() }, HUMAN_FIRST_TAG.into() ; "human_first")]
#[test_case(DecisionOutcome::TakenOver, TAKEN_OVER_TAG.into() ; "taken_over")]
#[test_case(DecisionOutcome::Superseded, SUPERSEDED_TAG.into() ; "superseded")]
#[test_case(DecisionOutcome::Cancelled, CANCELLED_TAG.into() ; "cancelled")]
#[test_case(answered(HUMAN_ANSWER), format!("{ANSWERED_TAG}: {HUMAN_ANSWER}") ; "answered_after_escalation")]
#[test_case(DecisionOutcome::DeniedUnattended, DENIED_UNATTENDED_TAG.into() ; "denied_unattended")]
fn a_settled_decision_retitles_its_row(outcome: DecisionOutcome, tag: String) {
    let mut app = running_app();
    log_decision(&mut app, DecisionKind::Permission, ActionName::Escalate);

    let settled = app.state.autopilot.settle(SEQ, outcome);
    autopilot_event(&mut app, settled);

    let rows = decision_rows(&app, SEQ);
    let [row] = rows.as_slice() else {
        panic!("{RETITLED_ONCE}: {rows:?}");
    };
    assert!(
        row.lines()
            .next()
            .is_some_and(|title| title.ends_with(&format!("{REASON_SEPARATOR}{tag}"))),
        "{RETITLED_ONCE}: {row}"
    );
}

fn implement_it(app: &mut App) {
    assert!(!app.implement_plan(false).is_empty(), "{TURN_STARTED}");
}

fn revise_it(app: &mut App) {
    app.status = Status::Idle;
    let actions = app.submit_or_queue(queued_msg(PLAN_FEEDBACK));
    assert!(!actions.is_empty(), "{TURN_STARTED}");
}

#[test_case(implement_it, ActionName::Implement ; "implemented")]
#[test_case(revise_it, ActionName::Revise ; "revised")]
fn the_users_answer_to_an_escalated_plan_settles_it(answer: fn(&mut App), action: ActionName) {
    let mut app = plan_app();
    enable(&mut app);
    app.engage_autopilot(false);
    deciding(&mut app, DecisionKind::Plan);
    log_decision(&mut app, DecisionKind::Plan, ActionName::Escalate);

    answer(&mut app);

    let outcome = answered(action.name());
    let recent = app.state.autopilot.recent_decisions();
    assert_eq!(
        recent.last().and_then(|decision| decision.outcome.clone()),
        Some(outcome.clone()),
        "{SETTLED_BY_THE_USER}"
    );
    let tag = format!("{ANSWERED_TAG}: {}", action.name());
    assert!(
        decision_rows(&app, SEQ).iter().any(|row| row
            .lines()
            .next()
            .is_some_and(|title| title.ends_with(&tag))),
        "{SETTLED_BY_THE_USER}"
    );
    assert_eq!(app.autopilot_plan_escalation, None);
}

fn stored_decision(seq: u32, engagement: u32, history_len: usize) -> StoredAutopilotDecision {
    AutopilotDecision {
        seq,
        at_ms: 0,
        kind: DecisionKind::Permission,
        action: ActionName::Allow,
        subject: DECISION_SUBJECT.into(),
        reason: DECISION_REASON.into(),
        agent: None,
        tool_use_id: None,
        history_len,
        model: None,
        usage: None,
        cost: None,
        engagement: Some(engagement),
        item: None,
        payload: None,
        outcome: None,
    }
    .into()
}

fn stored_engagement(
    engagement: u32,
    engaged_history_len: usize,
    end: Option<(usize, AutopilotEnd)>,
) -> StoredAutopilotEngagement {
    let (ended_history_len, end) = end.unzip();
    StoredAutopilotEngagement {
        engagement,
        engaged_at_ms: 0,
        engaged_history_len,
        goal: None,
        owns_goal: false,
        ended_at_ms: end.as_ref().map(|_| 0),
        ended_history_len,
        end,
        continuations: SPENT_CONTINUATIONS,
        cost_usd: SPENT_COST,
        subscription_cost_usd: 0.0,
        elapsed_ms: SPENT_MS,
        retries: SPENT_RETRIES,
    }
}

/// A row by its text, a decision row by its title.
pub(super) fn transcript(app: &App) -> Vec<String> {
    let chat = &app.chats[0];
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .map(|message| message.text.lines().next().unwrap_or_default().to_owned())
        .collect()
}

/// Engagement 1 runs over the first prompt and ends where engagement 2
/// starts, which then runs over the second prompt, so rows share a
/// history length with others from both engagements.
#[test]
fn the_log_is_restored_in_history_order() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.state
        .session_mut()
        .replace_messages(crate::history_items(&[
            Message::user(FIRST_PROMPT.into()),
            Message::user(SECOND_PROMPT.into()),
        ]));
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let stopped = AutopilotEnd::Stopped {
        by: AutopilotStopper::Command,
    };
    let first = stored_engagement(AUTOPILOT_ENGAGEMENT, 0, Some((1, stopped.clone())));
    let second = stored_engagement(SECOND_ENGAGEMENT, 1, None);
    let made_in_first = stored_decision(SEQ, AUTOPILOT_ENGAGEMENT, 1);
    let made_in_second = stored_decision(LATER_SEQ, SECOND_ENGAGEMENT, 1);
    let stood_down = StoredAutopilotDecision::from(StoodDown {
        seq: STOOD_DOWN_SEQ,
        history_len: 2,
        engagement: Some(SECOND_ENGAGEMENT),
        ..taken_over(DecisionKind::Question)
    });
    let database = SessionDatabase::open(&dir).unwrap();
    for engagement in [&first, &second] {
        database.begin_autopilot_engagement(id, engagement).unwrap();
    }
    database.end_autopilot_engagement(id, &first).unwrap();
    for decision in [&made_in_first, &made_in_second, &stood_down] {
        database.insert_autopilot_decision(id, decision).unwrap();
    }
    drop(database);

    let mut restored = build_app(dir.clone(), Arc::new(test_writer(dir.clone())));
    restored
        .apply_loaded_session(AppSession::load(id, &dir).unwrap(), &test_model())
        .unwrap();

    let title = |decision: &StoredAutopilotDecision| {
        decision_body(decision)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let expected = vec![
        ENGAGED_ROW.to_owned(),
        FIRST_PROMPT.to_owned(),
        title(&made_in_first),
        ended_row(&stopped, &first),
        ENGAGED_ROW.to_owned(),
        title(&made_in_second),
        SECOND_PROMPT.to_owned(),
        title(&stood_down),
    ];
    assert_eq!(transcript(&restored), expected, "{LOG_PLACEMENT}");
}

/// A long session opens on its tail, so a decision made at its start has no
/// row until a jump to it builds the pages back to it.
#[test]
fn jumping_to_a_decision_before_the_tail_builds_back_to_it() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let mut messages = vec![Message::user(FIRST_PROMPT.into())];
    messages.extend(vec![Message::user(SECOND_PROMPT.into()); LATER_PROMPTS]);
    app.state
        .session_mut()
        .replace_messages(crate::history_items(&messages));
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let stopped = AutopilotEnd::Stopped {
        by: AutopilotStopper::Command,
    };
    let engagement = stored_engagement(AUTOPILOT_ENGAGEMENT, 0, Some((1, stopped)));
    let made = stored_decision(SEQ, AUTOPILOT_ENGAGEMENT, 1);
    let database = SessionDatabase::open(&dir).unwrap();
    database
        .begin_autopilot_engagement(id, &engagement)
        .unwrap();
    database.end_autopilot_engagement(id, &engagement).unwrap();
    database.insert_autopilot_decision(id, &made).unwrap();
    drop(database);
    let mut restored = build_app(dir.clone(), Arc::new(test_writer(dir.clone())));
    restored
        .apply_loaded_session(AppSession::load(id, &dir).unwrap(), &test_model())
        .unwrap();
    let title = decision_body(&made)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(!transcript(&restored).contains(&title), "{ROW_BUILT_EARLY}");

    restored.on_autopilot_panel(PanelAction::Jump(u64::from(SEQ)));

    assert_eq!(restored.status_bar.flash_text(), None, "{JUMP_UNBUILT}");
    assert!(transcript(&restored).contains(&title), "{JUMP_UNBUILT}");
    let shown = rendered_wide(&mut restored, LOG_WIDTH);
    let drawn_title = title.replace('`', "");
    assert!(shown.contains(&drawn_title), "{JUMP_UNBUILT}: {shown}");
}

/// A goal check made after a decision at the same history length draws
/// after it.
#[test]
fn goal_rows_restore_among_the_autopilot_rows() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.state
        .session_mut()
        .replace_messages(crate::history_items(&[
            Message::user(FIRST_PROMPT.into()),
            Message::user(SECOND_PROMPT.into()),
        ]));
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let decision = stored_decision(SEQ, AUTOPILOT_ENGAGEMENT, 1);
    let checked = goal_check(
        GOAL_CHECK_SEQ,
        Some(GoalVerdict::NotMet),
        GoalEvaluationOutcome::Applied,
        1,
        decision.at_ms + 1,
    );
    let database = SessionDatabase::open(&dir).unwrap();
    database.insert_autopilot_decision(id, &decision).unwrap();
    database.insert_goal_evaluation(id, &checked).unwrap();
    drop(database);

    let mut restored = build_app(dir.clone(), Arc::new(test_writer(dir.clone())));
    restored
        .apply_loaded_session(AppSession::load(id, &dir).unwrap(), &test_model())
        .unwrap();

    let title = decision_body(&decision)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(
        transcript(&restored),
        [
            FIRST_PROMPT.to_owned(),
            title,
            not_met_row(GOAL_EVALUATION, &checked.reason),
            SECOND_PROMPT.to_owned(),
        ],
        "{LOG_PLACEMENT}"
    );
}

#[test]
fn the_first_key_takes_the_plan_card_from_autopilot() {
    let mut app = running_app();
    deciding_plan(&mut app);

    app.update(Msg::Key(key(KeyCode::Down)));

    assert!(app.state.autopilot.plan_claimed(), "{CLAIMED}");
    assert_eq!(app.plan_form.autopilot_note(), None, "{CLAIMED}");
}

/// The plan card takes the first Esc to hide itself, which still counts
/// toward Esc Esc while autopilot runs.
#[test]
fn esc_esc_over_the_plan_card_stops_autopilot() {
    let mut app = running_app();
    deciding_plan(&mut app);

    app.update(Msg::Key(key(KeyCode::Esc)));
    app.update(Msg::Key(key(KeyCode::Esc)));

    assert_eq!(last_end(&app), stopped(AutopilotStopper::Interrupt));
}

/// A decision the run's end cut off is never made.
#[test]
fn a_run_end_clears_what_autopilot_was_deciding() {
    let mut app = running_app();
    deciding_plan(&mut app);

    app.update(done_event());

    assert_eq!(app.plan_form.autopilot_note(), None);
}

fn engaged_owning_its_goal(app: &mut App) {
    enable(app);
    command(app, AUTOPILOT_GOAL);
}

fn escalated_while_running(app: &mut App) {
    enable(app);
    app.engage_autopilot(false);
    start_a_run(app);
    escalated_permission(app);
}

fn view(owns_goal: bool, waiting: bool) -> Option<AutopilotView> {
    Some(AutopilotView { owns_goal, waiting })
}

#[test_case(enable, None ; "disengaged")]
#[test_case(|app| { enable(app); app.engage_autopilot(false); }, view(false, false) ; "engaged")]
#[test_case(engaged_owning_its_goal, view(true, false) ; "engaged_on_its_own_goal")]
#[test_case(escalated_while_running, view(false, true) ; "waiting_on_the_user")]
fn scripts_see_autopilot_only_while_it_is_engaged(
    setup: fn(&mut App),
    expected: Option<AutopilotView>,
) {
    let mut app = test_app();

    setup(&mut app);

    assert_eq!(
        app.hook_facts(false, None, STATUS_SINCE).autopilot,
        expected
    );
}

#[test_case(deciding_permission, None, SessionStatus::Working ; "permission_while_deciding")]
#[test_case(escalated_permission, Some(PERMISSION_TOOL), SessionStatus::NeedsInput ; "permission_once_escalated")]
#[test_case(deciding_question, None, SessionStatus::Working ; "question_while_deciding")]
#[test_case(escalated_question, None, SessionStatus::NeedsInput ; "question_once_escalated")]
fn hooks_see_a_card_wait_only_once_autopilot_left_it(
    card: fn(&mut App),
    tool: Option<&str>,
    status: SessionStatus,
) {
    let mut app = running_app();

    card(&mut app);

    let escalated = status == SessionStatus::NeedsInput;
    let expected = escalated.then(|| InputWait {
        input: InputKind::Autopilot,
        tool: tool.map(str::to_owned),
    });
    assert_eq!(app.input_wait(false), expected);
    assert_eq!(app.awaiting_input(), escalated);
    let facts = app.hook_facts(false, None, STATUS_SINCE);
    assert_eq!(facts.status, status);
    assert_eq!(facts.autopilot, view(false, escalated));
}

/// The run's end cuts a plan decision off, which leaves the card to the user as a plan; an
/// escalation stays autopilot's.
#[test_case(deciding_plan, InputKind::Plan ; "cut_off_while_deciding")]
#[test_case(escalated_plan, InputKind::Autopilot ; "escalated")]
fn a_plan_card_waits_once_the_run_ends(card: fn(&mut App), input: InputKind) {
    let mut app = running_app();
    card(&mut app);

    app.update(done_event());

    assert_eq!(app.input_wait(false), Some(InputWait { input, tool: None }));
    assert_eq!(
        app.hook_facts(false, None, STATUS_SINCE).status,
        SessionStatus::Idle
    );
}

fn escalated_permission_over_a_question(app: &mut App) {
    escalated_question(app);
    escalated_permission(app);
}

#[test_case(open_question, Some(InputKind::Question) ; "a_question")]
#[test_case(deciding_question, None ; "not_while_autopilot_decides")]
#[test_case(escalated_question, Some(InputKind::Autopilot) ; "once_autopilot_left_it")]
#[test_case(escalated_permission_over_a_question, None ; "not_a_prompt_waiting_ahead_of_it")]
fn working_through_a_question_renews_only_its_own_wait(
    card: fn(&mut App),
    renewed: Option<InputKind>,
) {
    let mut app = running_app();
    let linked = LinkedHooks::idle(&mut app);
    card(&mut app);

    app.observe_hooks(false, None, Vec::new());

    assert_eq!(app.question_wait().map(|wait| wait.input), renewed);
    linked.stop();
}

fn the_delegate_answers_a_permission(app: &mut App) {
    deciding_permission(app);
    app.update(agent_msg(AgentEvent::PermissionRequestResolved {
        request_id: PERMISSION_ID.into(),
        source_request_id: PERMISSION_ID.into(),
        by: Some(Answerer::Autopilot),
    }));
}

fn the_delegate_answers_a_question(app: &mut App) {
    deciding_question(app);
    decide(app, DecisionKind::Question, ActionName::Answer);
}

fn autopilot_implements_the_plan(app: &mut App) {
    let handoff = handing_implement(app);
    let chosen_by = app.run_id;
    autopilot_event(app, AutopilotEvent::ImplementPlan { seq: SEQ });
    app.update(done_event());
    assert!(
        handed_opening(&handoff, chosen_by).is_some(),
        "{TURN_STARTED}"
    );
    app.begin_session_run(chosen_by + 1, StartedBy::Autopilot);
}

#[test_case(the_delegate_answers_a_permission ; "a_permission_answer")]
#[test_case(the_delegate_answers_a_question ; "a_question_answer")]
#[test_case(autopilot_implements_the_plan ; "the_implement_turn")]
fn what_autopilot_does_for_the_user_is_no_human_input(act: fn(&mut App)) {
    let mut app = plan_app();
    enable(&mut app);
    app.engage_autopilot(false);
    let linked = LinkedHooks::idle(&mut app);
    app.pause_hooks();

    act(&mut app);

    let pause = linked.state().session.controls.pause.clone();
    assert_eq!(
        pause.map(|latch| latch.source),
        Some(PauseSource::User),
        "{NOT_HUMAN_INPUT}"
    );
    linked.stop();
}
