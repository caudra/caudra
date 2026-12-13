use std::sync::Arc;
use std::time::Duration;

use caudra_agent::{AgentEvent, GoalResult, GoalVerdict};
use caudra_providers::{Billing, Message, TokenUsage};
use caudra_storage::goal_log::{
    GoalEnd, GoalEvaluationOutcome, GoalLogWrite, StoredGoalEvaluation, StoredGoalRecord,
};
use caudra_storage::sessions::{SessionDatabase, StoredTokenUsage};
use crossterm::event::KeyCode;

use super::autopilot::transcript;
use super::{
    App, GOAL_CONDITION, GOAL_REASON, Msg, Status, agent_msg, build_app, drain_writer, key,
    rendered_wide, tempdir_app, test_app, test_model, test_writer,
};
use crate::AppSession;
use crate::components::audit_log::{PanelTab, ROW_NOT_LOADED};
use crate::components::goal_panel::{
    NO_GOAL_LOG, cleared_after_error_row, finished_row, not_met_row,
};
use crate::components::{DisplayMessage, DisplayRole, GoalTone, Overlay};
use crate::repaint::Dirty;

const GOAL_LOG: &str = "/goal log";
const OTHER_CONDITION: &str = "the docs build cleanly";
const EVALUATOR: &str = "test/evaluator";
const CLEAR_ERROR: &str = "provider unavailable";
const FIRST_PROMPT: &str = "fix the flaky test";
const SECOND_PROMPT: &str = "now the docs";
const GOAL: u32 = 1;
const OTHER_GOAL: u32 = 2;
pub(super) const EVALUATION: u32 = 1;
const CHECK_SEQ: u64 = 1;
const STALE_SEQ: u64 = 2;
const MET_SEQ: u64 = 3;
const EARLIER_MS: u64 = 1_000;
const LATER_MS: u64 = 2_000;
/// The run `agent_msg` sends under.
const RUN_ID: u64 = 1;
/// Wide enough that the Log shows its list and detail side by side.
const LOG_WIDTH: u16 = 160;
/// Enough rows after a check to scroll it out of a frame.
const TRANSCRIPT_ROWS: usize = 60;
const NOT_A_CONDITION: &str = "`/goal log` must never be taken as a condition";
const DRAINED: &str = "opening the log drains the goal's journal first";
const ROW_PLACEMENT: &str = "restored goal rows sit where the session drew them";

pub(super) fn check(
    seq: u64,
    verdict: Option<GoalVerdict>,
    outcome: GoalEvaluationOutcome,
    history_len: usize,
    at_ms: u64,
) -> StoredGoalEvaluation {
    StoredGoalEvaluation {
        seq,
        goal: GOAL,
        evaluation: EVALUATION,
        started_at_ms: at_ms,
        at_ms,
        history_len,
        verdict: verdict.map(|verdict| verdict.to_string()),
        reason: GOAL_REASON.into(),
        outcome,
        model: Some(EVALUATOR.into()),
        usage: None,
        cost: None,
    }
}

fn cleared_after_error(goal: u32, ended_history_len: usize) -> StoredGoalRecord {
    StoredGoalRecord {
        goal,
        condition: GOAL_CONDITION.into(),
        set_at_ms: EARLIER_MS,
        set_history_len: 0,
        ended_at_ms: Some(LATER_MS),
        ended_history_len: Some(ended_history_len),
        end: Some(GoalEnd::Error {
            message: CLEAR_ERROR.into(),
        }),
        evaluations: EVALUATION,
        elapsed_ms: 0,
        usage: StoredTokenUsage::default(),
        cost_usd: 0.0,
        subscription_cost_usd: 0.0,
    }
}

fn verdict(seq: u64, verdict: GoalVerdict) -> Msg {
    agent_msg(AgentEvent::GoalEvaluation {
        seq,
        goal: GOAL,
        started_at_ms: 0,
        at_ms: 0,
        verdict,
        reason: GOAL_REASON.into(),
        evaluation: EVALUATION,
        applied: true,
        outcome: GoalEvaluationOutcome::Applied,
        usage: TokenUsage::default(),
        cost: None,
        billing: Billing::Api,
        provider_account: None,
        model: EVALUATOR.into(),
    })
}

fn met() -> GoalResult {
    GoalResult {
        goal: GOAL,
        set_at_ms: 0,
        condition: Arc::from(GOAL_CONDITION),
        verdict: GoalVerdict::Met,
        reason: Arc::from(GOAL_REASON),
        evaluations: EVALUATION,
        duration: Duration::ZERO,
        usage: TokenUsage::default(),
        cost: None,
        subscription_cost: None,
    }
}

fn running_goal() -> App {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    app.status = Status::Streaming;
    app.run_id = RUN_ID;
    app
}

/// The Log, read from the session's log and drawn wide.
fn open_log(app: &mut App) -> String {
    app.run_cmdline(GOAL_LOG, 0).unwrap();
    app.goal_panel.finish_loading();
    rendered_wide(app, LOG_WIDTH)
}

fn last_role(app: &App) -> Option<DisplayRole> {
    let chat = &app.chats[0];
    chat.message_at(chat.message_count().checked_sub(1)?)
        .map(|message| message.role.clone())
}

fn record(app: &App, evaluation: StoredGoalEvaluation) {
    app.storage_writer.record_goal_log(
        app.state.session.id,
        GoalLogWrite::Evaluated(Box::new(evaluation)),
    );
}

#[test]
fn goal_log_before_any_goal_says_there_is_none() {
    let mut app = test_app();

    app.run_cmdline(GOAL_LOG, 0).unwrap();

    assert!(!app.goal_panel.is_open());
    assert!(app.state.goal.snapshot().is_none(), "{NOT_A_CONDITION}");
    assert_eq!(app.status_bar.flash_text(), Some(NO_GOAL_LOG));
}

#[test]
fn goal_log_opens_on_the_log_with_the_goal_listed() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();

    let shown = open_log(&mut app);

    assert_eq!(app.goal_panel.tab(), PanelTab::Log);
    assert!(!app.state.goal.has_unlogged(), "{DRAINED}");
    assert!(shown.contains(GOAL_CONDITION), "{shown}");
    assert_eq!(
        app.state.goal.active_condition().as_deref(),
        Some(GOAL_CONDITION),
        "{NOT_A_CONDITION}"
    );
}

#[test]
fn a_goal_set_while_the_log_is_open_lands_in_it() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    let before = open_log(&mut app);
    assert!(!before.contains(OTHER_CONDITION), "{before}");

    app.state.goal.set(OTHER_CONDITION).unwrap();
    assert_eq!(app.poll_goal_log(), Dirty::YES);
    let shown = rendered_wide(&mut app, LOG_WIDTH);

    assert!(shown.contains(OTHER_CONDITION), "{shown}");
}

#[test]
fn a_not_met_verdict_draws_a_row_under_its_check() {
    let mut app = running_goal();

    app.update(verdict(CHECK_SEQ, GoalVerdict::NotMet));

    assert_eq!(
        last_role(&app),
        Some(DisplayRole::GoalEvaluation(CHECK_SEQ, GoalTone::Notice))
    );
    assert_eq!(
        app.main_chat().last_message_text(),
        not_met_row(EVALUATION, GOAL_REASON)
    );
}

#[test]
fn a_goals_end_by_verdict_draws_its_row_under_the_deciding_check() {
    let mut app = running_goal();
    let (tone, text) = finished_row(GoalVerdict::Met, GOAL_REASON);

    app.update(verdict(MET_SEQ, GoalVerdict::Met));
    app.update(agent_msg(AgentEvent::GoalFinished {
        result: met(),
        autopilot_owned: false,
    }));

    assert_eq!(
        last_role(&app),
        Some(DisplayRole::GoalEvaluation(MET_SEQ, tone))
    );
    assert_eq!(app.main_chat().last_message_text(), text);
}

#[test]
fn enter_closes_the_log_on_the_checks_row() {
    let mut app = running_goal();
    app.update(verdict(CHECK_SEQ, GoalVerdict::NotMet));
    record(
        &app,
        check(
            CHECK_SEQ,
            Some(GoalVerdict::NotMet),
            GoalEvaluationOutcome::Applied,
            0,
            EARLIER_MS,
        ),
    );
    for line in 0..TRANSCRIPT_ROWS {
        app.main_chat()
            .push(DisplayMessage::new(DisplayRole::User, line.to_string()));
    }
    app.status = Status::Idle;
    open_log(&mut app);

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.goal_panel.is_open());
    assert!(!app.chats[0].auto_scroll());
}

#[test]
fn enter_on_a_check_that_drew_no_row_keeps_the_log_up() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    // Saves the session row first, as production does, or the writer may
    // drop the check below for referencing a session it has not written.
    app.flush_goal_log();
    record(
        &app,
        check(
            STALE_SEQ,
            Some(GoalVerdict::Met),
            GoalEvaluationOutcome::Stale,
            0,
            EARLIER_MS,
        ),
    );
    open_log(&mut app);

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.goal_panel.is_open());
    assert_eq!(app.status_bar.flash_text(), Some(ROW_NOT_LOADED));
}

/// Goal 1 is checked over the first prompt and cleared by an error, and
/// goal 2 is checked over the second, once too late and once met.
#[test]
fn the_goal_rows_are_restored_where_they_were_drawn() {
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
    let database = SessionDatabase::open(&dir).unwrap();
    database
        .begin_goal(id, &cleared_after_error(GOAL, 1))
        .unwrap();
    let later_goal = |seq, verdict, outcome, at_ms| StoredGoalEvaluation {
        goal: OTHER_GOAL,
        ..check(seq, verdict, outcome, 2, at_ms)
    };
    for evaluation in [
        check(
            CHECK_SEQ,
            Some(GoalVerdict::NotMet),
            GoalEvaluationOutcome::Applied,
            1,
            EARLIER_MS,
        ),
        later_goal(
            STALE_SEQ,
            Some(GoalVerdict::Met),
            GoalEvaluationOutcome::Stale,
            EARLIER_MS,
        ),
        later_goal(
            MET_SEQ,
            Some(GoalVerdict::Met),
            GoalEvaluationOutcome::Applied,
            LATER_MS,
        ),
    ] {
        database.insert_goal_evaluation(id, &evaluation).unwrap();
    }
    drop(database);

    let mut restored = build_app(dir.clone(), Arc::new(test_writer(dir.clone())));
    restored
        .apply_loaded_session(AppSession::load(id, &dir).unwrap(), &test_model())
        .unwrap();

    assert_eq!(
        transcript(&restored),
        [
            FIRST_PROMPT.to_owned(),
            not_met_row(EVALUATION, GOAL_REASON),
            cleared_after_error_row(GOAL_CONDITION, CLEAR_ERROR),
            SECOND_PROMPT.to_owned(),
            finished_row(GoalVerdict::Met, GOAL_REASON).1,
        ],
        "{ROW_PLACEMENT}"
    );
    assert!(
        restored.chats[0].goal_evaluation_row(CHECK_SEQ).is_some(),
        "{ROW_PLACEMENT}"
    );
}
