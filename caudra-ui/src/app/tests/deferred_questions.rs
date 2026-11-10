use super::{PendingAnswer, pending_answer};
use caudra_agent::AgentEvent;
use caudra_agent::types::{
    AskedQuestion, QUESTION_DEFERRED_REPLY, QuestionDelivery, QuestionEvent, QuestionOption,
};
use crossterm::event::KeyCode;
use test_case::test_case;

use super::{App, Msg, Status, agent_msg, click_status, end_turn, press_chord, rendered, test_app};
use crate::app::questions::{NO_WAITING_QUESTION_MSG, QUESTION_CLOSED_MSG};
use crate::components::keybindings::{key as kb, leader};
use crate::components::status_bar::StatusBarHitTarget;
use crate::components::{Action, key};

const FIRST: &str = "question-first";
const SECOND: &str = "question-second";
const THIRD: &str = "question-third";
const BLOCKING_CALL: &str = "toolu_blocking";
const HEADER: &str = "Pick";
const OPTION: &str = "First";
const FIRST_OF_TWO: &str = "Deferred question 1 of 2";
const TWO_WAITING: &str = "[? 2]";
const RUN_LEFT_ALONE: &str = "putting a deferred question aside must not stop the run";
const HELD: &str = "a blocking ask must not take the place of a form the user started";
const GIVEN_BACK: &str = "a deferred form must dock again once the blocking ask is answered";
const DOCKS_AT_ONCE: &str = "a deferred question docks at once when the dock is free";
const NOTE: &str = "ask again after the deploy";

fn asked(call: &str, delivery: QuestionDelivery) -> QuestionEvent {
    QuestionEvent {
        questions: vec![AskedQuestion {
            question: HEADER.into(),
            header: HEADER.into(),
            options: vec![QuestionOption {
                label: OPTION.into(),
                description: String::new(),
            }],
            ..Default::default()
        }],
        call_id: Some(call.into()),
        delivery,
        ..QuestionEvent::default()
    }
}

fn deferred(task_id: &str, docked: bool) -> QuestionDelivery {
    QuestionDelivery::Deferred {
        task_id: task_id.into(),
        docked,
    }
}

fn defer(app: &mut App, task_id: &str) {
    app.receive_deferred_question(asked(task_id, deferred(task_id, true)));
}

/// The main agent's run, with its answers on the returned channel.
fn streaming() -> (App, PendingAnswer) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let answers = pending_answer(&mut app);
    (app, answers)
}

fn docked(app: &App) -> Option<&str> {
    app.question_form
        .deferred_task()
        .filter(|_| app.question_form.is_open())
}

fn ask_blocking(app: &mut App, answer: &PendingAnswer, delivery: QuestionDelivery) {
    let mut event = asked(BLOCKING_CALL, delivery);
    event.request_id = answer.request_id().to_owned();
    app.update(agent_msg(AgentEvent::Question(Box::new(event))));
}

#[test]
fn a_deferred_question_docks_at_once_and_the_next_queues_behind_it() {
    let (mut app, _answers) = streaming();

    defer(&mut app, FIRST);
    defer(&mut app, SECOND);

    assert_eq!(docked(&app), Some(FIRST), "{DOCKS_AT_ONCE}");
    assert_eq!(app.open_question_count(), 2);
    assert_eq!(
        app.waiting_question_count(),
        0,
        "the docked form counts them"
    );
    assert!(rendered(&mut app).contains(FIRST_OF_TWO));
}

#[test]
fn escape_puts_every_deferred_question_aside_without_stopping_the_run() {
    let (mut app, answers) = streaming();
    defer(&mut app, FIRST);
    defer(&mut app, SECOND);

    let actions = app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(actions.is_empty(), "{RUN_LEFT_ALONE}");
    assert_eq!(app.status, Status::Streaming, "{RUN_LEFT_ALONE}");
    assert!(
        answers.try_recv().is_err(),
        "nothing waits on a deferred form"
    );
    assert!(!app.question_form.is_open());
    assert_eq!(app.waiting_question_count(), 2);
    assert!(rendered(&mut app).contains(TWO_WAITING));
}

#[test]
fn a_question_arriving_after_the_rest_were_put_aside_still_docks() {
    let (mut app, _answers) = streaming();
    defer(&mut app, FIRST);
    app.update(Msg::Key(key(KeyCode::Esc)));

    defer(&mut app, SECOND);

    assert_eq!(docked(&app), Some(SECOND), "{DOCKS_AT_ONCE}");
}

#[test_case(true ; "by_the_leader_chord")]
#[test_case(false ; "by_the_status_chip")]
fn a_put_aside_question_reopens_oldest_first(chord: bool) {
    let (mut app, _answers) = streaming();
    defer(&mut app, FIRST);
    defer(&mut app, SECOND);
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = rendered(&mut app);

    match chord {
        true => press_chord(&mut app, leader::UNANSWERED_QUESTION),
        false => click_status(&mut app, StatusBarHitTarget::Questions),
    };

    assert_eq!(docked(&app), Some(FIRST));
    assert_eq!(app.waiting_question_count(), 0);
}

#[test]
fn reopening_with_nothing_waiting_says_so() {
    let (mut app, _answers) = streaming();

    press_chord(&mut app, leader::UNANSWERED_QUESTION);

    assert_eq!(app.status_bar.flash_text(), Some(NO_WAITING_QUESTION_MSG));
}

#[test]
fn f4_rotates_through_the_deferred_questions() {
    let (mut app, _answers) = streaming();
    defer(&mut app, FIRST);
    defer(&mut app, SECOND);

    app.update(Msg::Key(kb::QUESTION_LATER.to_key_event()));
    assert_eq!(docked(&app), Some(SECOND));

    app.update(Msg::Key(kb::QUESTION_LATER.to_key_event()));
    assert_eq!(docked(&app), Some(FIRST));
}

#[test]
fn a_blocking_ask_borrows_the_dock_from_an_untouched_deferred_form() {
    let (mut app, answers) = streaming();
    defer(&mut app, FIRST);

    ask_blocking(&mut app, &answers, QuestionDelivery::Blocking);
    assert_eq!(app.question_form.call_id(), Some(BLOCKING_CALL));
    assert!(app.awaiting_input());

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(answers.try_recv().is_ok());
    assert_eq!(docked(&app), Some(FIRST), "{GIVEN_BACK}");
}

#[test]
fn a_blocking_ask_waits_behind_a_deferred_form_the_user_started() {
    let (mut app, answers) = streaming();
    defer(&mut app, FIRST);
    app.update(Msg::Key(key(KeyCode::Down)));

    ask_blocking(&mut app, &answers, QuestionDelivery::Blocking);

    assert_eq!(docked(&app), Some(FIRST), "{HELD}");
    assert!(app.awaiting_input(), "the held ask still waits on the user");
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(app.question_form.call_id(), Some(BLOCKING_CALL));
    assert_eq!(app.waiting_question_count(), 1);
}

#[test]
fn f4_on_an_ask_the_agent_waits_on_answers_later_and_keeps_the_form() {
    let (mut app, answers) = streaming();
    ask_blocking(&mut app, &answers, QuestionDelivery::Deferrable);

    app.update(Msg::Key(kb::QUESTION_LATER.to_key_event()));

    assert_eq!(answers.try_recv().as_deref(), Ok(QUESTION_DEFERRED_REPLY));
    assert!(!app.question_form.is_open());
    app.receive_deferred_question(asked(BLOCKING_CALL, deferred(FIRST, false)));
    assert!(
        !app.question_form.is_open(),
        "the user put it off, so it waits off the dock"
    );
    assert_eq!(app.waiting_question_count(), 1);
    assert!(app.reopen_question(Some(FIRST)));
    assert_eq!(app.question_form.call_id(), Some(BLOCKING_CALL));
}

#[test]
fn the_note_stays_with_a_question_put_off_and_put_aside() {
    let (mut app, answers) = streaming();
    ask_blocking(&mut app, &answers, QuestionDelivery::Deferrable);
    app.update(Msg::Key(kb::QUESTION_NOTE.to_key_event()));
    app.update(Msg::Paste(NOTE.into()));
    app.update(Msg::Key(key(KeyCode::Esc)));

    app.update(Msg::Key(kb::QUESTION_LATER.to_key_event()));
    assert_eq!(
        answers.try_recv().as_deref(),
        Ok(QUESTION_DEFERRED_REPLY),
        "the receipt says nothing of the note"
    );
    app.receive_deferred_question(asked(BLOCKING_CALL, deferred(FIRST, true)));
    assert_eq!(docked(&app), Some(FIRST));
    assert_eq!(app.question_form.note_text(), NOTE);

    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.question_form.is_open(), "Esc only puts it aside");
    assert!(answers.try_recv().is_err(), "{RUN_LEFT_ALONE}");
    assert!(app.reopen_question(Some(FIRST)));
    assert_eq!(app.question_form.note_text(), NOTE);
}

#[test]
fn ctrl_c_on_a_deferred_form_cancels_the_run() {
    let (mut app, _answers) = streaming();
    defer(&mut app, FIRST);

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));

    assert!(matches!(
        actions.as_slice(),
        [Action::CancelAgent { run_id: 1 }]
    ));
}

#[test]
fn going_idle_docks_the_oldest_put_aside_question() {
    let (mut app, _answers) = streaming();
    defer(&mut app, FIRST);
    defer(&mut app, SECOND);
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.needs_input(), "the agent is still working without it");

    end_turn(&mut app);

    assert_eq!(app.status, Status::Idle);
    assert_eq!(docked(&app), Some(FIRST));
    assert!(app.needs_input(), "the idle agent may be waiting on it");
    assert!(
        !app.awaiting_input(),
        "no agent is parked on a deferred form"
    );
}

#[test]
fn a_question_closed_without_the_user_leaves_the_rest() {
    let (mut app, _answers) = streaming();
    defer(&mut app, FIRST);
    defer(&mut app, SECOND);
    defer(&mut app, THIRD);

    assert!(app.close_deferred_question(SECOND));
    assert!(app.close_deferred_question(FIRST));

    assert_eq!(docked(&app), Some(THIRD));
    assert_eq!(app.open_question_count(), 1);
    assert!(!app.close_deferred_question(FIRST), "it is already closed");
}

#[test]
fn an_answer_whose_question_closed_says_so_and_docks_the_next() {
    let (mut app, answers) = streaming();
    defer(&mut app, FIRST);
    defer(&mut app, SECOND);

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(app.status_bar.flash_text(), Some(QUESTION_CLOSED_MSG));
    assert!(
        answers.try_recv().is_err(),
        "a deferred answer never goes to the run"
    );
    assert_eq!(docked(&app), Some(SECOND));
}
