use super::*;
use caudra_agent::session::scheduler::{
    WAKES_SUPPRESSED_RUN_CANCELLED, WAKES_SUPPRESSED_RUN_MAX_TOKENS, WAKES_SUPPRESSED_RUN_MAX_TURNS,
};
use std::time::Instant;
use test_case::test_case;

/// Six content rows plus the header and the trailing edge.
const QUEUE_PANEL_MAX_HEIGHT: u16 = 8;

const REPLACEMENT_PROMPT: &str = "replace the running turn";

const HELD_PROMPT: &str = "queued before the reopen";

const EDITED_PROMPT: &str = "edited while held";

const RESTORE_HOLDS: &str = "a restore from the stored session must hold its queued prompts";

const SEND_NOW_QUEUES: &str = "Send now must queue a held prompt as one queued now";

const QUEUED_WITH_IMAGE: &str = "look at this";

const EDITED_GUIDANCE: &str = "check the cookies and the headers";

/// How a user's guidance waits on a task when the task ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnreadGuidance {
    Guide,
    Replace,
    Editing,
}

#[test]
fn mailbox_wake_starts_without_an_empty_user_bubble() {
    let mut app = test_app();
    let actions = app.start_mailbox_run(
        vec![Message::observation("failed".into())],
        StartedBy::Mailbox,
    );

    assert!(matches!(
        &actions[..],
        [Action::SendMessage(input)]
            if input.message.is_empty()
                && input.preamble.len() == 1
                && input.preamble[0].is_observation()
    ));
    assert_eq!(app.status, Status::Streaming);
    assert!(app.main_chat().segment_search_texts().is_empty());
}

#[test_case(false; "peer_admission_wake")]
#[test_case(true; "suppressed_peer_wake")]
fn empty_mailbox_wake_leaves_peer_claim_to_admission(suppressed: bool) {
    let mut app = test_app();
    app.automatic_wakes_suppressed = suppressed;
    let run_id = app.run_id;
    let actions = app.start_mailbox_run(Vec::new(), StartedBy::Mailbox);
    if suppressed {
        assert!(actions.is_empty());
        assert_eq!(app.run_id, run_id);
    } else {
        assert!(matches!(actions.as_slice(), [Action::SendMessage(input)]
            if input.message.is_empty()
                && input.preamble.is_empty()
                && input.images.is_empty()
                && !input.resume));
        assert_eq!(app.run_id, run_id + 1);
    }
    assert!(app.main_chat().segment_search_texts().is_empty());
    assert_eq!(app.automatic_wakes_suppressed, suppressed);
}

const RUNTIME_HOLD_ECHOED: &str =
    "the tab must honour the wakes its runtime holds, but never tell the runtime of them again";

#[test_case(WAKES_SUPPRESSED_RUN_MAX_TURNS; "turn_budget")]
#[test_case(WAKES_SUPPRESSED_RUN_MAX_TOKENS; "token_budget")]
#[test_case(WAKES_SUPPRESSED_RUN_CANCELLED; "cancelled")]
fn the_runtimes_hold_stops_a_mailbox_run_until_it_lets_go(reason: &str) {
    const REPORT: &str = "A later report must not restart an exhausted turn.";
    let report = || vec![Message::observation(REPORT.into())];
    let mut app = test_app();
    app.update(wakes_published(Some(reason)));
    assert!(
        app.start_mailbox_run(report(), StartedBy::Mailbox)
            .is_empty(),
        "{RUNTIME_HOLD_ECHOED}"
    );
    assert!(
        app.automatic_runs_ready(Instant::now()) && !app.automatic_wakes_suppressed,
        "{RUNTIME_HOLD_ECHOED}"
    );
    app.update(wakes_published(None));
    assert!(
        !app.start_mailbox_run(report(), StartedBy::Mailbox)
            .is_empty(),
        "{RUNTIME_HOLD_ECHOED}"
    );
}

/// The runtime tells a save that failed after a clean run on that run's id, before its
/// `Done`. The save is owed and retried, so the tab holds no wakes for it.
#[test]
fn a_save_that_failed_after_a_clean_run_holds_no_wakes() {
    const SAVE_FAILED: &str = "Failed to persist session: database is locked";
    let mut app = streaming_app();
    app.update(agent_msg(AgentEvent::Error {
        message: SAVE_FAILED.into(),
    }));
    app.update(agent_msg(AgentEvent::Done {
        usage: TokenUsage::default(),
        num_turns: 1,
        reason: DoneReason::EndTurn,
    }));
    assert!(!app.wakes_held(), "{RUNTIME_HOLD_ECHOED}");
    assert!(
        app.automatic_runs_ready(Instant::now()),
        "{RUNTIME_HOLD_ECHOED}"
    );
}

#[test]
fn submit_during_streaming_queues_message() {
    let mut app = test_app();
    app.update(Msg::Key(key(KeyCode::Char('a'))));
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(matches!(&actions[0], Action::SendMessage(_)));
    assert_eq!(app.status, Status::Streaming);

    app.update(Msg::Key(key(KeyCode::Char('b'))));
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(actions.is_empty());
    assert_eq!(app.queue.len(), 1);
    assert_eq!(
        app.queue.pending_prompts()[0].admission,
        caudra_agent::PromptAdmission::Queue
    );
}

#[test]
fn the_interrupt_chord_replaces_active_run_and_preserves_pending_queue() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    receiver.set_active_run(app.queue.generation());
    app.queue_and_notify(queued_msg("still needed"));
    app.input_box.set_input("replace now".into());

    let actions = press_chord(&mut app, chord::INTERRUPT_PROMPT);

    assert!(matches!(
        actions.as_slice(),
        [Action::CancelAgent { run_id: 1 }]
    ));
    assert_eq!(app.run_id, 2);
    assert_eq!(app.cancelling_run, Some(1));
    assert_eq!(
        app.queue
            .pending_prompts()
            .into_iter()
            .map(|prompt| prompt.admission)
            .collect::<Vec<_>>(),
        [
            caudra_agent::PromptAdmission::Queue,
            caudra_agent::PromptAdmission::Interrupt,
        ]
    );
    assert!(rendered(&mut app).contains("Replacing"));

    let replacement_id = app
        .queue
        .panel_entries()
        .into_iter()
        .find(|entry| entry.admission == Some(caudra_agent::PromptAdmission::Interrupt))
        .unwrap()
        .id;
    app.on_queue_item_consumed(replacement_id, "replace now".into(), Arc::default());

    assert_eq!(app.cancelling_run, None);
    assert_eq!(app.status, Status::Streaming);
}

/// A steer typed while a cancelled run drains waits for the next run, never reaching the
/// run the cancel stops.
#[test]
fn a_steer_typed_after_a_cancel_waits_for_the_next_run() {
    let mut app = test_app();
    let (shared, receiver) = shared_queue::queue();
    let generations = Arc::clone(shared.generations());
    app.queue.set_shared(shared);
    receiver.set_active_run(generations.run_started());
    app.queue
        .sender()
        .unwrap()
        .set_execution_mode(app.agent_mode());
    app.status = Status::Streaming;
    app.cancel_main_run();

    assert!(matches!(
        app.submit_prompt_with_admission(
            queued_msg(STEER_AFTER_CANCEL),
            caudra_agent::PromptAdmission::Steer
        ),
        SubmitOutcome::Queued(Some(_))
    ));

    assert!(receiver.claim_steers().is_empty());
    receiver.clear_active_run();
    assert_eq!(receiver.claim_idle(generations.current()).len(), 1);
}

const STEER_AFTER_CANCEL: &str = "and keep the tests";

#[test]
fn newest_pending_replacement_wins() {
    let mut app = test_app();
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    app.status = Status::Streaming;
    app.run_id = 1;
    receiver.set_active_run(app.queue.generation());
    assert!(matches!(
        app.submit_prompt_with_admission(
            queued_msg("first replacement"),
            caudra_agent::PromptAdmission::Interrupt,
        ),
        SubmitOutcome::Replacing { .. }
    ));

    let outcome = app.submit_prompt_with_admission(
        queued_msg("latest replacement"),
        caudra_agent::PromptAdmission::Interrupt,
    );

    assert!(
        matches!(outcome, SubmitOutcome::Replacing { effects: ref actions, .. } if actions.is_empty())
    );
    let replacements = app
        .queue
        .pending_prompts()
        .into_iter()
        .filter(|prompt| prompt.admission == caudra_agent::PromptAdmission::Interrupt)
        .collect::<Vec<_>>();
    assert_eq!(replacements.len(), 1);
    assert_eq!(replacements[0].text, "latest replacement");
    assert_eq!(app.cancelling_run, Some(1));
}

#[test]
fn replacement_claimed_before_ui_consumption_is_cancelled_by_newer_replacement() {
    let mut app = test_app();
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    app.status = Status::Streaming;
    app.run_id = 1;
    receiver.set_active_run(app.queue.generation());
    assert!(matches!(
        app.submit_prompt_with_admission(
            queued_msg("first replacement"),
            caudra_agent::PromptAdmission::Interrupt,
        ),
        SubmitOutcome::Replacing { .. }
    ));
    let claimed = receiver.claim_idle(0);
    assert_eq!(claimed.len(), 1);

    let outcome = app.submit_prompt_with_admission(
        queued_msg("newer replacement"),
        caudra_agent::PromptAdmission::Interrupt,
    );

    assert!(matches!(
        outcome,
        SubmitOutcome::Replacing { effects: ref actions, .. }
            if matches!(actions.as_slice(), [queue::SubmissionEffect::CancelRun { run_id: 2 }])
    ));
    assert_eq!(app.run_id, 3);
    assert_eq!(app.cancelling_run, Some(2));
    assert_eq!(
        app.queue.pending_prompts()[0].admission,
        caudra_agent::PromptAdmission::Interrupt
    );
}

#[test]
fn rejected_second_replacement_preserves_input() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.cancelling_run = Some(1);
    app.input_box.set_input("keep this replacement".into());

    let actions = press_chord(&mut app, chord::INTERRUPT_PROMPT);

    assert!(actions.is_empty());
    assert_eq!(app.input_box.buffer.value(), "keep this replacement");
    assert_eq!(app.status_bar.flash_text(), Some(queue::REPLACE_BUSY_ERR));
}

#[test]
fn replacement_without_an_active_run_starts_without_waiting_for_a_terminal_event() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    let SubmitOutcome::Replacing {
        effects: actions, ..
    } = app.submit_prompt_with_admission(
        queued_msg("replace queued startup work"),
        caudra_agent::PromptAdmission::Interrupt,
    )
    else {
        panic!("expected replacement");
    };

    assert!(matches!(
        actions.as_slice(),
        [queue::SubmissionEffect::CancelRun { run_id: 1 }]
    ));
    assert_eq!(app.cancelling_run, None);
    assert_eq!(app.run_id, 2);
}

#[test]
fn queue_item_consumed_pushes_deferred_user_message() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    assert_eq!(app.main_chat().message_count(), 1);

    app.queue_and_notify(queued_msg("queued"));
    assert_eq!(
        app.main_chat().message_count(),
        1,
        "queueing while streaming must not render the bubble yet",
    );

    app.update(agent_msg_with_run_id(
        AgentEvent::QueueItemConsumed {
            id: caudra_agent::QueueItemId::new(),
            message_id: None,
            text: "queued".into(),
            images: Vec::new(),
            replaced: false,
        },
        app.run_id,
    ));

    assert_eq!(app.main_chat().message_count(), 2);
    assert_eq!(app.main_chat().last_message_text(), "queued");
    assert_eq!(
        app.main_chat().last_message_role(),
        Some(&DisplayRole::User),
    );
}

#[test]
fn deleting_replacement_still_resumes_a_late_superseded_error() {
    let mut app = test_app();
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    app.status = Status::Streaming;
    app.run_id = 1;
    receiver.set_active_run(app.queue.generation());
    let outcome = app.submit_prompt_with_admission(
        queued_msg("replacement"),
        caudra_agent::PromptAdmission::Interrupt,
    );
    assert!(matches!(outcome, SubmitOutcome::Replacing { .. }));
    let replacement = app
        .queue
        .panel_entries()
        .into_iter()
        .find(|entry| entry.admission == Some(caudra_agent::PromptAdmission::Interrupt))
        .unwrap();
    assert!(app.delete_active_queue_item(replacement.id));
    assert_eq!(app.cancelling_run, Some(1));
    assert!(matches!(
        app.submit_prompt_with_admission(
            queued_msg("another replacement"),
            caudra_agent::PromptAdmission::Interrupt,
        ),
        SubmitOutcome::Rejected(queue::REPLACE_BUSY_ERR)
    ));
    app.queue_and_notify(queued_msg("new work"));
    receiver.pause();

    app.update(agent_msg_with_run_id(
        AgentEvent::Error {
            message: "cancel race".into(),
        },
        1,
    ));

    assert_eq!(receiver.claim_idle(0).len(), 1);
}

/// Restored queue items start runs without `start_run`, so the consumed
/// event is the only signal that the agent went busy: it must flip status
/// or the busy-guard and esc-to-cancel stay off during the whole run.
#[test]
fn queue_item_consumed_marks_agent_streaming() {
    let mut app = test_app();
    assert_eq!(app.status, Status::Idle);
    let run_id = app.run_id;
    start_queued_run(&mut app, run_id);

    app.update(agent_msg_with_run_id(
        AgentEvent::QueueItemConsumed {
            id: caudra_agent::QueueItemId::new(),
            message_id: None,
            text: "restored".into(),
            images: Vec::new(),
            replaced: false,
        },
        app.run_id,
    ));

    assert_eq!(app.status, Status::Streaming);
}

#[test_case(error_app as fn(&mut App) ; "error")]
#[test_case(cancel_app as fn(&mut App) ; "cancel")]
fn clears_queue(terminate: fn(&mut App)) {
    let mut app = app_with_queued_message();
    terminate(&mut app);
    assert!(app.queue.is_empty());
}

#[test_case("/compact" ; "slash_command")]
#[test_case("exit" ; "exit_keyword")]
#[test_case("!ls" ; "shell_prefix")]
fn submit_prompt_never_interprets_text(text: &str) {
    let mut app = test_app();
    match app.submit_prompt(queued_msg(text)) {
        SubmitOutcome::Started(actions) => {
            assert!(matches!(
                &actions[0],
                queue::SubmissionEffect::SendInput { .. }
            ))
        }
        _ => panic!("raw prompt must start the agent"),
    }
}

#[test]
fn submit_prompt_queues_while_streaming() {
    let mut app = test_app();
    app.status = Status::Streaming;
    assert!(matches!(
        app.submit_prompt(queued_msg("hi")),
        SubmitOutcome::Queued(_)
    ));
    assert_eq!(app.queue.len(), 1);
}

#[test_case(test_app as fn() -> App, "   ", EMPTY_PROMPT_ERR ; "blank_text")]
#[test_case(streaming_app_without_queue, "hi", queue::NO_QUEUE_ERR ; "streaming_without_shared_queue")]
fn submit_prompt_rejects(mk: fn() -> App, text: &str, expected: &str) {
    let mut app = mk();
    match app.submit_prompt(queued_msg(text)) {
        SubmitOutcome::Rejected(e) => assert_eq!(e, expected),
        _ => panic!("expected rejection"),
    }
}

#[test]
fn reset_session_clears_plan() {
    let mut app = test_app();
    app.state.token_usage.input = 500;
    app.chats[0].context_size = 1000;
    app.state.mode = Mode::Build;
    app.state.plan = PlanState::Ready(PathBuf::from("plan.md"));
    app.queue_and_notify(queued_msg("q"));
    app.queue.set_focus_at(0);
    app.help_modal.toggle();
    let (_tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    let actions = app.reset_session();
    assert!(matches!(&actions[0], Action::NewSession(_)));
    assert_eq!(app.status, Status::Idle);
    assert_eq!(app.state.token_usage.input, 0);
    assert_eq!(app.chats[0].context_size, 0);
    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(app.state.plan, PlanState::None);
    assert!(app.queue.is_empty());
    assert!(app.recoverable_queue.is_empty());
    assert_eq!(app.chats.len(), 1);
    assert_eq!(app.chats[0].name, "Main");
    assert_eq!(app.active_chat, 0);
    assert!(app.chat_index.is_empty());
    assert!(app.queue.focus().is_none());
    assert!(!app.help_modal.is_open());
    assert!(!app.extract.is_open());
}

#[test]
fn focused_running_subagent_composer_steers_at_the_child_queue() {
    const STEER: &str = "focus on the authentication failure";

    let (mut app, steer_tx, _steer_rx) = focused_task_composer();
    app.subagent_input_box.set_input(STEER.into());

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(actions.is_empty());
    let queued = steer_tx.entries();
    assert_eq!(queued[0].text, STEER);
    assert_eq!(app.chats[1].message_count(), 0, "wait for consumption ack");
    assert!(
        rendered(&mut app).contains(STEER),
        "pending steer must be visible in the task queue panel"
    );

    steer_tx.remove(queued[0].id);
    app.update(subagent_msg_with_info(
        AgentEvent::QueueItemConsumed {
            id: queued[0].id,
            message_id: None,
            text: STEER.into(),
            images: Vec::new(),
            replaced: false,
        },
        subagent_info(TASK_ID, RESEARCH_NAME),
    ));
    let last = app.chats[1]
        .message_at(app.chats[1].message_count() - 1)
        .expect("steer bubble missing");
    assert_eq!(last.role, DisplayRole::User);
    assert_eq!(last.text, STEER);
    assert!(app.active_queue_entries().is_empty());
}

/// A turn killed mid-run keeps whatever it wrote, so the error has to name the one command that
/// picks it back up. Nothing else in the UI does.
#[test]
fn an_error_after_a_turn_died_names_the_resume() {
    const FAILED_MARKER: &str = "[Run failed: inference engine is unavailable]";
    const PROVIDER_ERROR: &str = "provider failed";
    let mut app = test_app();
    app.run_id = 1;
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::history_items(&[
            Message::user(RESUME_PROMPT_TEXT.into()),
            Message::synthetic(FAILED_MARKER.into()),
        ]),
    ))));

    app.update(agent_msg(AgentEvent::Error {
        message: PROVIDER_ERROR.into(),
    }));

    let Status::Error { message, .. } = &app.status else {
        panic!("an error must leave the session in Status::Error");
    };
    assert!(message.contains(PROVIDER_ERROR), "got: {message}");
    assert!(message.contains(queue::CONTINUE_HINT), "got: {message}");
}

/// An error that landed before the turn wrote anything leaves no marker, and offering a resume
/// there would point at a command that refuses.
#[test]
fn an_error_with_nothing_to_resume_offers_no_hint() {
    const PROVIDER_ERROR: &str = "provider failed";
    let mut app = test_app();
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::Error {
        message: PROVIDER_ERROR.into(),
    }));

    let Status::Error { message, .. } = &app.status else {
        panic!("an error must leave the session in Status::Error");
    };
    assert!(!message.contains(queue::CONTINUE_HINT), "got: {message}");
}

/// The session goes on by itself and through the queue, so the tab keeps both.
#[test]
fn a_held_end_keeps_the_queue_and_offers_no_continue() {
    const FAILED_MARKER: &str = "[Run failed: a limit]";
    let mut app = test_app();
    app.run_id = 1;
    app.open_run(false);
    app.exit_on_done = true;
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::history_items(&[
            Message::user(RESUME_PROMPT_TEXT.into()),
            Message::synthetic(FAILED_MARKER.into()),
        ]),
    ))));
    app.queue_and_notify(queued_msg(REPLACEMENT_PROMPT));
    let notice = paused_notice();

    app.update(agent_msg(AgentEvent::Error {
        message: notice.clone(),
    }));

    assert_eq!(app.status, Status::Idle);
    assert_eq!(app.status_bar.flash_text(), Some(notice.as_str()));
    assert_eq!(app.queue.len(), 1);
    assert!(app.recoverable_queue.is_empty());
    let open_run = app.state.session.meta.open_run.as_ref();
    assert!(open_run.is_some_and(|run| run.shut_down_at.is_some()));
    assert!(matches!(app.exit_request, ExitRequest::Error));
}

#[test]
fn continue_command_is_refused_while_streaming() {
    let mut app = test_app();
    app.status = Status::Streaming;

    let actions = app.execute_command(cmd("/continue"), 0);

    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text(), Some(queue::CONTINUE_BUSY_ERR));
}

#[test]
fn continue_command_is_refused_with_nothing_to_resume() {
    let mut app = test_app();

    let actions = app.execute_command(cmd("/continue"), 0);

    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text(), Some(queue::CONTINUE_EMPTY_ERR));
}

#[test]
fn compact_during_streaming_queues_item() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    let actions = app.execute_command(cmd("/compact"), 0);
    assert!(actions.is_empty());
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.queue.panel_entries()[0].text, "/compact");
}

fn click_queue_delivery_toggle(app: &mut App) {
    let _ = rendered(app);
    let hit = app
        .queue_hits
        .iter()
        .find(|hit| hit.target == QueueHitTarget::ToggleTogether)
        .copied()
        .expect("queue delivery toggle was not rendered");
    let column = hit.area.x + hit.area.width.saturating_sub(1) / 2;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        hit.area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column,
        hit.area.y,
    ));
}

fn click_admission(app: &mut App, admission: caudra_agent::PromptAdmission) -> Vec<Action> {
    let hit = admission_hit(app, admission);
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ))
}

#[test_case(caudra_agent::PromptAdmission::Queue ; "next")]
#[test_case(caudra_agent::PromptAdmission::Steer ; "guide")]
fn clicking_streaming_admission_submits_with_selected_delivery(
    admission: caudra_agent::PromptAdmission,
) {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    app.input_box.set_input("follow up".into());

    assert!(click_admission(&mut app, admission).is_empty());

    assert_eq!(app.queue.pending_prompts().len(), 1);
    assert_eq!(app.queue.pending_prompts()[0].admission, admission);
    assert_eq!(app.queue.pending_prompts()[0].text, "follow up");
}

#[test]
fn clicking_replace_admission_cancels_active_run() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    receiver.set_active_run(app.queue.generation());
    app.input_box.set_input("replace by mouse".into());

    let actions = click_admission(&mut app, caudra_agent::PromptAdmission::Interrupt);

    assert!(matches!(actions.as_slice(), [Action::CancelAgent { .. }]));
    assert_eq!(
        app.queue.pending_prompts()[0].admission,
        caudra_agent::PromptAdmission::Interrupt
    );
}

#[test]
fn admission_requires_matching_press_and_release() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    app.input_box.set_input("keep me".into());
    let pressed = admission_hit(&mut app, caudra_agent::PromptAdmission::Queue);
    let released = admission_hit(&mut app, caudra_agent::PromptAdmission::Steer);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        pressed.area.x,
        pressed.area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        released.area.x,
        released.area.y,
    ));

    assert!(app.queue.pending_prompts().is_empty());
    assert_eq!(app.input_box.buffer.value(), "keep me");
}

#[test]
fn queue_edit_hides_streaming_admission_controls() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    app.queue_and_notify(queued_msg("queued"));
    let id = app.queue.panel_entries()[0].id;
    app.begin_queue_edit(id);

    let _ = rendered(&mut app);

    assert!(app.admission_hits.is_empty());
}

#[test_case(true  ; "non_empty")]
#[test_case(false ; "empty")]
fn queue_command_sets_focus(has_queue: bool) {
    let mut app = if has_queue {
        app_with_queued_message()
    } else {
        test_app()
    };
    app.execute_command(cmd("/queue"), 0);
    assert_eq!(app.queue.focus().is_some(), has_queue);
}

#[test]
fn queue_boundary_clamps() {
    let mut app = app_with_queued_message();
    app.queue_and_notify(queued_msg("second"));
    app.queue.set_focus_at(0);
    app.update(Msg::Key(key(KeyCode::Up)));
    assert_eq!(app.queue.focus(), Some(0), "up at top clamps");
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    )));
    assert_eq!(app.queue.focus(), Some(0), "modified down is ignored");
    assert_eq!(app.queue.panel_entries()[0].text, "queued");
    app.queue.set_focus_at(1);
    app.update(Msg::Key(key(KeyCode::Down)));
    assert_eq!(app.queue.focus(), Some(1), "down at bottom clamps");
}

#[test]
fn shift_arrows_reorder_main_lane_and_preserve_selection_and_delivery_order() {
    let mut app = test_app();
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    app.status = Status::Streaming;
    app.run_id = 1;
    assert!(app.queue_with_admission(
        queued_msg("first next"),
        caudra_agent::PromptAdmission::Queue,
    ));
    assert!(app.queue_with_admission(queued_msg("guide"), caudra_agent::PromptAdmission::Steer,));
    assert!(app.queue_with_admission(
        queued_msg("second next"),
        caudra_agent::PromptAdmission::Queue,
    ));
    let entries = app.queue.panel_entries();
    let first = entries
        .iter()
        .find(|entry| entry.text == "first next")
        .unwrap()
        .id;
    let guide = entries
        .iter()
        .find(|entry| entry.text == "guide")
        .unwrap()
        .id;
    let second = entries
        .iter()
        .find(|entry| entry.text == "second next")
        .unwrap()
        .id;
    app.queue.select(second);

    app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));

    assert_eq!(app.queue.focus(), Some(1));
    assert_eq!(
        app.queue
            .panel_entries()
            .iter()
            .map(|entry| entry.text.as_ref())
            .collect::<Vec<_>>(),
        ["guide", "second next", "first next"]
    );
    app.update(Msg::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)));
    assert_eq!(app.queue.focus(), Some(2));
    app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));
    assert_eq!(receiver.claim_idle(0)[0].0, guide);
    assert_eq!(receiver.claim_idle(0)[0].0, second);
    assert_eq!(receiver.claim_idle(0)[0].0, first);
}

#[test]
fn main_queue_movement_stops_at_lane_and_compact_boundaries() {
    let mut app = app_with_queued_message();
    app.queue_with_admission(
        queued_msg("guide before"),
        caudra_agent::PromptAdmission::Steer,
    );
    app.queue_compact();
    app.queue_and_notify(queued_msg("after compact"));
    app.queue_with_admission(
        queued_msg("guide after"),
        caudra_agent::PromptAdmission::Steer,
    );
    let entries = app.queue.panel_entries();
    let first_next = entries.iter().find(|entry| entry.text == "queued").unwrap();
    let second_next = entries
        .iter()
        .find(|entry| entry.text == "after compact")
        .unwrap();
    let guides = entries
        .iter()
        .filter(|entry| entry.admission == Some(caudra_agent::PromptAdmission::Steer))
        .collect::<Vec<_>>();

    assert!(guides.iter().all(|entry| !entry.can_move_up));
    assert!(guides.iter().all(|entry| !entry.can_move_down));
    assert!(!first_next.can_move_up);
    assert!(!first_next.can_move_down);
    assert!(!second_next.can_move_up);
    assert!(!second_next.can_move_down);
    app.queue.select(first_next.id);
    app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));
    assert_eq!(app.queue.panel_entries()[0].text, "guide before");
}

#[test]
fn reordered_item_stays_visible_in_long_main_queue() {
    let mut app = app_with_queued_message();
    for index in 1..6 {
        app.queue_and_notify(queued_msg(&format!("queued {index}")));
    }
    let id = app.queue.panel_entries()[5].id;
    app.queue.select(id);
    assert_eq!(app.queue.viewport(), 2);

    for _ in 0..5 {
        app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));
    }

    assert_eq!(app.queue.focus(), Some(0));
    assert_eq!(app.queue.viewport(), 0);
    assert_eq!(app.queue.panel_entries()[0].id, id);
}

#[test]
fn queue_enter_edits_selected_in_place() {
    let mut app = app_with_queued_message();
    app.queue_and_notify(queued_msg("second"));
    app.queue.set_focus_at(0);

    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.queue_editor_active());
    assert_eq!(app.input_box.buffer.value(), "queued");

    app.input_box.set_input("edited".into());
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.queue_editor_active());
    assert_eq!(app.queue.len(), 2);
    assert_eq!(app.queue.panel_entries()[0].text, "edited");
    assert_eq!(app.queue.panel_entries()[1].text, "second");
    assert_eq!(app.queue.focus(), Some(0));
}

#[test]
fn queue_delete_key_deletes_last_and_unfocuses() {
    let mut app = app_with_queued_message();
    app.queue.set_focus_at(0);

    app.update(Msg::Key(key(KeyCode::Char('d'))));
    assert!(app.queue.is_empty());
    assert!(app.queue.focus().is_none());
}

#[test]
fn queue_esc_unfocuses_without_removing() {
    let mut app = app_with_queued_message();
    app.queue.set_focus_at(0);

    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(app.queue.focus().is_none());
    assert_eq!(app.queue.len(), 1);
}

#[test]
fn ctrl_q_pops_front() {
    let mut app = app_with_queued_message();
    app.queue_and_notify(queued_msg("second"));
    app.update(Msg::Key(kb::POP_QUEUE.to_key_event()));
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.queue.panel_entries()[0].text, "second");
    assert!(app.queue.focus().is_none(), "unfocused stays unfocused");

    app.queue_and_notify(queued_msg("third"));
    app.queue.set_focus_at(1);
    app.update(Msg::Key(kb::POP_QUEUE.to_key_event()));
    assert_eq!(
        app.queue.focus(),
        Some(0),
        "focus adjusted when item removed"
    );
}

#[test]
fn queue_batch_key_toggles_one_shot_delivery() {
    let mut app = app_with_queued_message();
    app.queue.set_focus_at(0);

    app.update(Msg::Key(key(KeyCode::Char('b'))));
    assert_eq!(
        app.queue.delivery(),
        caudra_agent::QueueDelivery::TogetherNextTurn
    );
    assert!(rendered(&mut app).contains("Mode: Together"));

    app.update(Msg::Key(key(KeyCode::Char('b'))));
    assert_eq!(app.queue.delivery(), caudra_agent::QueueDelivery::Separate);
}

#[test]
fn focused_prompt_moves_between_up_next_and_guide() {
    let mut app = app_with_queued_message();
    let id = app.queue.panel_entries()[0].id;
    app.queue.select(id);

    app.update(Msg::Key(key(KeyCode::Char('g'))));

    assert_eq!(
        app.queue.panel_entries()[0].admission,
        Some(caudra_agent::PromptAdmission::Steer)
    );
    assert!(rendered(&mut app).contains("Guide"));
    assert_eq!(app.active_queue_delivery(), None);

    app.update(Msg::Key(key(KeyCode::Char('n'))));

    assert_eq!(
        app.queue.panel_entries()[0].admission,
        Some(caudra_agent::PromptAdmission::Queue)
    );
    assert!(rendered(&mut app).contains("Up next"));
}

#[test]
fn deleting_last_next_prompt_resets_hidden_together_mode() {
    let mut app = app_with_queued_message();
    app.queue_with_admission(queued_msg("guide"), caudra_agent::PromptAdmission::Steer);
    app.queue
        .set_delivery(caudra_agent::QueueDelivery::TogetherNextTurn);
    let queued = app
        .queue
        .panel_entries()
        .into_iter()
        .find(|entry| entry.admission == Some(caudra_agent::PromptAdmission::Queue))
        .unwrap();

    assert!(app.delete_active_queue_item(queued.id));

    assert_eq!(app.queue.delivery(), caudra_agent::QueueDelivery::Separate);
    assert_eq!(app.active_queue_delivery(), None);
}

#[test]
fn queue_title_mouse_toggle_switches_delivery_mode() {
    let mut app = app_with_queued_message();

    assert!(rendered(&mut app).contains("Mode: Separate"));
    click_queue_delivery_toggle(&mut app);
    assert_eq!(
        app.queue.delivery(),
        caudra_agent::QueueDelivery::TogetherNextTurn
    );
    assert!(rendered(&mut app).contains("Mode: Together"));
    click_queue_delivery_toggle(&mut app);
    assert_eq!(app.queue.delivery(), caudra_agent::QueueDelivery::Separate);
}

#[test]
fn mouse_selects_and_edits_queue_without_losing_composer_draft() {
    let mut app = app_with_queued_message();
    app.input_box.set_input("keep this draft".into());

    click_queue_action(&mut app, QueueAction::Select);
    assert_eq!(app.queue.focus(), Some(0));

    queue_menu_action(&mut app, QueueActionKind::Edit);
    assert!(app.queue_editor_active());
    assert_eq!(app.input_box.buffer.value(), "queued");

    app.input_box.set_input("edited with mouse".into());
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(app.queue.panel_entries()[0].text, "edited with mouse");
    assert_eq!(app.input_box.buffer.value(), "keep this draft");
}

#[test]
fn mouse_delete_is_explicit_and_atomic() {
    let mut app = app_with_queued_message();

    click_queue_action(&mut app, QueueAction::Select);
    assert_eq!(app.queue.len(), 1, "selection is not destructive");
    queue_menu_action(&mut app, QueueActionKind::Delete);

    assert!(app.queue.is_empty());
    assert!(app.queue.focus().is_none());
}

#[test]
fn menu_reorders_selected_queue_item() {
    let mut app = app_with_queued_message();
    app.queue_and_notify(queued_msg("second"));
    click_queue_action(&mut app, QueueAction::Select);

    queue_menu_action(&mut app, QueueActionKind::MoveDown);

    assert_eq!(
        app.queue
            .panel_entries()
            .iter()
            .map(|entry| entry.text.as_ref())
            .collect::<Vec<_>>(),
        ["second", "queued"]
    );
    assert_eq!(app.queue.focus(), Some(1));
}

#[test]
fn dot_opens_the_menu_for_the_focused_queue_item() {
    let mut app = app_with_queued_message();
    app.queue.set_focus_at(0);

    app.update(Msg::Key(key(KeyCode::Char('.'))));

    assert!(app.queue_actions.is_open(), "{QUEUE_MENU_MISSING}");
    assert_eq!(
        app.queue_actions.kinds(),
        [
            QueueActionKind::Edit,
            QueueActionKind::Guide,
            QueueActionKind::Replace,
            QueueActionKind::Delete,
        ]
    );
}

#[test_case(QueueActionKind::Guide, caudra_agent::PromptAdmission::Steer ; "queued_prompt_moves_to_guide")]
#[test_case(QueueActionKind::Next, caudra_agent::PromptAdmission::Queue ; "guidance_moves_to_up_next")]
fn menu_moves_a_prompt_between_lanes(
    kind: QueueActionKind,
    expected: caudra_agent::PromptAdmission,
) {
    let mut app = app_with_queued_message();
    if kind == QueueActionKind::Next {
        let id = app.queue.panel_entries()[0].id;
        app.set_queue_admission(id, caudra_agent::PromptAdmission::Steer);
    }
    click_queue_action(&mut app, QueueAction::Select);

    queue_menu_action(&mut app, kind);

    assert_eq!(app.queue.pending_prompts()[0].admission, expected);
}

#[test]
fn menu_replace_takes_the_prompt_out_of_the_queue_and_cancels_the_run() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    receiver.set_active_run(app.queue.generation());
    app.queue_and_notify(queued_msg(REPLACEMENT_PROMPT));
    click_queue_action(&mut app, QueueAction::Select);

    let actions = queue_menu_action(&mut app, QueueActionKind::Replace);

    assert!(matches!(
        actions.as_slice(),
        [Action::CancelAgent { run_id: 1 }]
    ));
    assert_eq!(app.run_id, 2);
    assert_eq!(
        app.queue
            .pending_prompts()
            .into_iter()
            .map(|prompt| (prompt.text, prompt.admission))
            .collect::<Vec<_>>(),
        [(
            REPLACEMENT_PROMPT.to_owned(),
            caudra_agent::PromptAdmission::Interrupt
        )]
    );
}

#[test]
fn rejected_menu_replace_returns_the_prompt_to_its_lane() {
    let mut app = app_with_queued_message();
    app.cancelling_run = Some(1);
    click_queue_action(&mut app, QueueAction::Select);

    let actions = queue_menu_action(&mut app, QueueActionKind::Replace);

    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text(), Some(queue::REPLACE_BUSY_ERR));
    assert_eq!(
        app.queue
            .pending_prompts()
            .into_iter()
            .map(|prompt| (prompt.text, prompt.admission))
            .collect::<Vec<_>>(),
        [("queued".to_owned(), caudra_agent::PromptAdmission::Queue)]
    );
}

#[test]
fn r_replaces_the_focused_queue_item() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    receiver.set_active_run(app.queue.generation());
    app.queue_and_notify(queued_msg(REPLACEMENT_PROMPT));
    app.queue.set_focus_at(0);

    let actions = app.update(Msg::Key(key(KeyCode::Char('r'))));

    assert!(matches!(
        actions.as_slice(),
        [Action::CancelAgent { run_id: 1 }]
    ));
    assert_eq!(
        app.queue.pending_prompts()[0].admission,
        caudra_agent::PromptAdmission::Interrupt
    );
}

#[test]
fn wheel_over_long_queue_scrolls_its_bounded_viewport() {
    let mut app = app_with_queued_message();
    for index in 1..6 {
        app.queue_and_notify(queued_msg(&format!("queued {index}")));
    }
    let hit = queue_select_hit(&mut app);

    app.update(Msg::Scroll {
        column: hit.area.x,
        row: hit.area.y,
        delta: -3,
    });

    assert_eq!(app.queue.viewport(), 2);
    assert_eq!(
        crate::components::queue_panel::height(&app.queue.panel_entries()),
        QUEUE_PANEL_MAX_HEIGHT
    );
}

#[test]
fn subagent_queue_edit_updates_the_real_interrupt_queue() {
    const STEER: &str = "inspect auth";
    let (mut app, steer_queue, _receiver) = focused_task_composer();
    app.subagent_input_box.set_input(STEER.into());
    app.update(Msg::Key(key(KeyCode::Enter)));

    app.focus_active_queue();
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.subagent_input_box
        .set_input("inspect session auth".into());
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(steer_queue.entries()[0].text, "inspect session auth");
    assert_eq!(
        task_queue_rows(&app),
        [(
            "inspect session auth".to_owned(),
            Some(caudra_agent::PromptAdmission::Steer)
        )]
    );

    app.update(Msg::Key(key(KeyCode::Char('d'))));
    assert!(steer_queue.entries().is_empty());
    assert!(app.active_queue_entries().is_empty());
}

#[test]
fn agent_guidance_waits_in_the_task_queue_until_consumed() {
    let (mut app, steer_queue, _receiver) = running_task_chat();
    let id = agent_guides(&mut app, false);
    assert_eq!(
        task_queue_rows(&app),
        [(
            AGENT_GUIDANCE.to_owned(),
            Some(caudra_agent::PromptAdmission::Steer)
        )]
    );
    steer_queue.remove(id);
    let mut info = subagent_info(TASK_ID, RESEARCH_NAME);
    info.steer_tx = Some(steer_queue);
    app.update(subagent_msg_with_info(
        AgentEvent::QueueItemConsumed {
            id,
            message_id: None,
            text: AGENT_GUIDANCE.into(),
            images: Vec::new(),
            replaced: false,
        },
        info,
    ));
    assert!(app.active_queue_entries().is_empty());
    assert_eq!(app.chats[1].last_message_text(), AGENT_GUIDANCE);
}

#[test]
fn guidance_the_task_already_read_is_not_listed() {
    let (mut app, _steer_queue, _receiver) = running_task_chat();
    app.update(agent_msg(AgentEvent::TaskGuidanceQueued {
        task_id: TASK_ID.into(),
        id: caudra_agent::QueueItemId::new(),
        text: AGENT_GUIDANCE.into(),
        interrupt: false,
        superseded: None,
        origin: caudra_agent::GuidanceOrigin::Agent,
    }));
    assert!(app.active_queue_entries().is_empty());
}

#[test]
fn a_settling_task_leaves_agent_guidance_queued_for_the_agent() {
    let (mut app, steer_queue, _receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    agent_guides(&mut app, false);

    close_subagent_transcript(&mut app, TASK_ID);

    assert_eq!(
        steer_queue
            .entries()
            .into_iter()
            .map(|entry| entry.from_agent && entry.text.ends_with(AGENT_GUIDANCE))
            .collect::<Vec<_>>(),
        [true]
    );
    assert_eq!(
        app.unsent_subagent_steers[TASK_ID]
            .iter()
            .map(|steer| steer.text.as_str())
            .collect::<Vec<_>>(),
        [TASK_GUIDANCE]
    );
}

fn unsent_steers(app: &App) -> Vec<(caudra_agent::QueueItemId, &str)> {
    app.unsent_subagent_steers
        .get(TASK_ID)
        .into_iter()
        .flatten()
        .map(|steer| (steer.id, steer.text.as_str()))
        .collect()
}

#[test_case(UnreadGuidance::Guide; "guide")]
#[test_case(UnreadGuidance::Replace; "replace")]
#[test_case(UnreadGuidance::Editing; "editing")]
fn withdrawn_guidance_moves_into_unsent_and_flashes(unread: UnreadGuidance) {
    let (mut app, steer_queue, _receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    if unread == UnreadGuidance::Replace {
        press_chord(&mut app, chord::INTERRUPT_PROMPT);
    } else {
        app.update(Msg::Key(key(KeyCode::Enter)));
    }
    if unread == UnreadGuidance::Editing {
        app.focus_active_queue();
        app.update(Msg::Key(key(KeyCode::Enter)));
    }
    let id = steer_queue.entries()[0].id;

    close_subagent_transcript(&mut app, TASK_ID);

    assert!(steer_queue.entries().is_empty());
    assert_eq!(unsent_steers(&app), [(id, TASK_GUIDANCE)]);
    assert_eq!(app.status_bar.flash_text(), Some(STEER_NOT_CONSUMED_MSG));
}

#[test]
fn saving_an_edit_after_the_task_ended_lands_in_unsent() {
    let (mut app, steer_queue, _receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    let id = steer_queue.entries()[0].id;
    app.focus_active_queue();
    app.update(Msg::Key(key(KeyCode::Enter)));
    close_subagent_transcript(&mut app, TASK_ID);

    app.subagent_input_box.set_input(EDITED_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(unsent_steers(&app), [(id, EDITED_GUIDANCE)]);
    assert_eq!(app.status_bar.flash_text(), Some(STEER_NOT_CONSUMED_MSG));
}

/// The task ended while the edit was open, and its withdrawal reaches the tab only after the
/// edit is saved: the edit lands in unsent and the withdrawn text never replaces it.
#[test]
fn saving_an_edit_before_the_withdrawal_arrives_keeps_the_edit() {
    let (mut app, steer_queue, _receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    let id = steer_queue.entries()[0].id;
    app.focus_active_queue();
    app.update(Msg::Key(key(KeyCode::Enter)));
    let registry = app.task_guidance.clone().expect(REGISTRY_HELD);
    let changes = registry.changes();
    registry.observe_as_session(&subagent_closed(TASK_ID));

    app.subagent_input_box.set_input(EDITED_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(unsent_steers(&app), [(id, EDITED_GUIDANCE)]);
    hear_guidance(&mut app, &changes);

    assert_eq!(unsent_steers(&app), [(id, EDITED_GUIDANCE)]);
    assert_eq!(app.status_bar.flash_text(), Some(STEER_NOT_CONSUMED_MSG));
}

const WEB_GUIDANCE: &str = "also check the headers";

/// A tab whose task holds the tab's own guidance, then a present web controller's, and the
/// change that ended the task without reading either.
fn ended_with_web_guidance() -> (App, QueueItemId, ControllerId, TaskGuidanceChange) {
    let (mut app, steer_queue, _receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    let own = steer_queue.entries()[0].id;
    let registry = app.task_guidance.clone().expect(REGISTRY_HELD);
    let web = ControllerId::generate();
    let _present = registry.present(web);
    let mut input = app.continuation_input();
    input.message = WEB_GUIDANCE.into();
    registry
        .guide(TASK_ID, input, false, Some(web))
        .expect(REGISTRY_HELD);
    let changes = registry.changes();

    registry.observe_as_session(&subagent_closed(TASK_ID));

    let ended = changes
        .try_iter()
        .find(|change| change.ended)
        .expect("the task's end is published");
    (app, own, web, ended)
}

#[test]
fn a_tab_keeps_only_guidance_it_owns_when_a_task_ends() {
    let (mut app, own, _, ended) = ended_with_web_guidance();

    app.hear_task_guidance(ended);

    assert_eq!(unsent_steers(&app), [(own, TASK_GUIDANCE)]);
}

#[test]
fn guidance_the_web_sent_in_a_tab_session_returns_to_the_web() {
    let (_, own, web, ended) = ended_with_web_guidance();

    let withdrawn: Vec<(&str, Option<ControllerId>)> = ended
        .withdrawn
        .iter()
        .map(|guidance| (guidance.text.as_str(), guidance.to))
        .collect();

    assert_eq!(
        withdrawn,
        [(TASK_GUIDANCE, None), (WEB_GUIDANCE, Some(web))]
    );
    assert_eq!(ended.withdrawn[0].id, own);
}

#[test]
fn the_task_panel_lists_what_the_registry_holds() {
    let (mut app, _steer_queue, _receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    agent_guides(&mut app, false);
    app.subagent_input_box.set_input(TASK_REPLACEMENT.into());
    press_chord(&mut app, chord::INTERRUPT_PROMPT);

    let rows = app
        .active_queue_entries()
        .into_iter()
        .map(|entry| (entry.text.into_owned(), entry.admission, entry.editable))
        .collect::<Vec<_>>();

    let interrupt = Some(caudra_agent::PromptAdmission::Interrupt);
    let steer = Some(caudra_agent::PromptAdmission::Steer);
    assert_eq!(
        rows,
        [
            (TASK_REPLACEMENT.to_owned(), interrupt, false),
            (TASK_GUIDANCE.to_owned(), steer, true),
            (AGENT_GUIDANCE.to_owned(), steer, false),
        ]
    );
}

#[test]
fn deleting_agent_guidance_is_refused_in_the_panel() {
    let (mut app, _steer_queue, _receiver) = running_task_chat();
    let id = agent_guides(&mut app, false);
    app.focus_active_queue();

    app.update(Msg::Key(key(KeyCode::Char('d'))));

    assert_eq!(
        task_steers(&app)
            .into_iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        [id]
    );
    assert_eq!(app.status_bar.flash_text(), Some(queue::AGENT_GUIDANCE_ERR));
}

#[test]
fn replace_key_on_task_guidance_promotes_it_in_place() {
    let (mut app, steer_queue, receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    let id = steer_queue.entries()[0].id;
    let turn = armed_turn(&receiver);
    app.focus_active_queue();

    app.update(Msg::Key(key(KeyCode::Char('r'))));

    assert!(turn.is_cancelled());
    assert_eq!(task_steers(&app)[0].id, id);
    assert_eq!(
        task_queue_rows(&app),
        [(
            TASK_GUIDANCE.to_owned(),
            Some(caudra_agent::PromptAdmission::Interrupt)
        )]
    );
    assert_eq!(
        receiver.take_replacement().map(|(claimed, _)| claimed),
        Some(id)
    );
}

#[test]
fn moving_task_guidance_reorders_the_registry_queue() {
    let (mut app, steer_queue, _receiver) = focused_task_composer();
    for text in ["first", "second"] {
        app.subagent_input_box.set_input(text.into());
        app.update(Msg::Key(key(KeyCode::Enter)));
    }
    app.focus_active_queue();
    app.move_active_queue_focus(1);

    app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));

    assert_eq!(app.active_queue_focus(), Some(0));
    assert_eq!(
        steer_queue
            .entries()
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["second", "first"]
    );
    assert_eq!(
        task_queue_rows(&app)
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>(),
        ["second", "first"]
    );
    let id = steer_queue.entries()[0].id;
    let claimed = steer_queue.remove(id).unwrap();
    assert_eq!(claimed.message, "second");
    let mut info = subagent_info(TASK_ID, RESEARCH_NAME);
    info.steer_tx = Some(steer_queue.clone());
    app.update(subagent_msg_with_info(
        AgentEvent::QueueItemConsumed {
            id,
            message_id: None,
            text: claimed.message,
            images: Vec::new(),
            replaced: false,
        },
        info,
    ));
    app.update(Msg::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)));
    assert_eq!(app.active_queue_focus(), Some(0));
    assert_eq!(
        task_queue_rows(&app)
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>(),
        ["first"]
    );
}

#[test]
fn finished_task_reorders_unsent_items() {
    let (mut app, _steer_queue, _receiver) = focused_task_composer();
    for text in ["first", "second"] {
        app.subagent_input_box.set_input(text.into());
        app.update(Msg::Key(key(KeyCode::Enter)));
    }
    close_subagent_transcript(&mut app, TASK_ID);
    app.focus_active_queue();
    app.move_active_queue_focus(1);

    app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));

    assert_eq!(app.active_queue_focus(), Some(0));
    assert_eq!(
        app.unsent_subagent_steers[TASK_ID]
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["second", "first"]
    );
    app.checkpoint();
    let stored = app.state.session.meta.unsent_subagent_messages.clone();
    let mut restored = test_app();
    restored.state.session_mut().meta.unsent_subagent_messages = stored;
    restored.restore_display();
    assert_eq!(
        restored.unsent_subagent_steers[TASK_ID]
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["second", "first"]
    );
}

#[test_case(cancel_app as fn(&mut App) ; "cancel")]
#[test_case(error_app as fn(&mut App)  ; "error")]
fn clears_queue_focus_on_terminate(terminate: fn(&mut App)) {
    let mut app = app_with_queued_message();
    app.queue.set_focus_at(0);
    terminate(&mut app);
    assert!(app.queue.focus().is_none());
}

#[test]
fn stale_done_does_not_drain_queue() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let _receiver = attach_processing_queue(&mut app);

    cancel_app(&mut app);
    app.queue_and_notify(queued_msg("next"));

    app.update(agent_msg_with_run_id(done(), 1));
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.cancelling_run, None);
}

#[test_case(
    |_: &mut App| {},
    &[KeybindContext::General, KeybindContext::Editing],
    &[KeybindContext::Streaming]
    ; "idle"
)]
#[test_case(
    |app: &mut App| { app.status = Status::Streaming; },
    &[KeybindContext::General, KeybindContext::Streaming, KeybindContext::Editing],
    &[]
    ; "streaming"
)]
#[test_case(
    |app: &mut App| { app.queue_and_notify(queued_msg("q")); },
    &[KeybindContext::General, KeybindContext::Streaming, KeybindContext::Editing],
    &[]
    ; "idle_with_queued_prompt"
)]
#[test_case(
    |app: &mut App| { app.state.mode = Mode::Plan; app.plan_form.on_plan_ready(); },
    &[KeybindContext::FormInput],
    &[KeybindContext::Editing]
    ; "plan_form"
)]
#[test_case(
    |app: &mut App| { app.status = Status::Streaming; app.run_id = 1; app.queue_and_notify(queued_msg("q")); app.queue.set_focus_at(0); },
    &[KeybindContext::QueueFocus],
    &[KeybindContext::Editing]
    ; "queue_focus"
)]
#[test_case(
    |app: &mut App| {
        crate::push_history_message(app.state.session_mut(), Message::user("test".into()));
        app.open_rewind_picker();
    },
    &[KeybindContext::RewindPicker],
    &[KeybindContext::Editing]
    ; "rewind_picker"
)]
fn active_contexts(setup: fn(&mut App), expected: &[KeybindContext], absent: &[KeybindContext]) {
    let mut app = test_app();
    setup(&mut app);
    let contexts = app.active_keybind_contexts();
    for ctx in expected {
        assert!(contexts.contains(ctx), "{ctx:?} should be present");
    }
    for ctx in absent {
        assert!(!contexts.contains(ctx), "{ctx:?} should be absent");
    }
}

#[test]
fn checkpoint_and_restore_preserve_together_delivery() {
    let mut app = app_with_queued_message();
    app.queue
        .set_delivery(caudra_agent::QueueDelivery::TogetherNextTurn);
    app.checkpoint();

    assert!(app.state.session.meta.queued_messages_together);
    let meta = app.state.session.meta.clone();
    let mut restored = test_app();
    restored.state.session_mut().meta = meta;
    restored.flush_restored_queue();

    assert_eq!(
        restored.queue.delivery(),
        caudra_agent::QueueDelivery::TogetherNextTurn
    );
    assert_eq!(restored.queue.panel_entries().len(), 1);
}

#[test]
fn restore_resumed_session_holds_complete_queued_prompts_and_round_trips() {
    let mut app = test_app();
    let stored_prompts = vec![
        StoredQueuedPrompt {
            mode: Some(StoredMode::Plan),
            text: "q1".into(),
            images: vec![StoredImage::Base64 {
                media_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
            }],
            paste_ranges: vec![StoredPasteRange { start: 0, end: 2 }],
        },
        stored_queued_prompt("q2"),
    ];
    app.state.session_mut().meta.queued_messages = stored_prompts.clone();
    app.state.session_mut().meta.queued_message_admissions =
        vec![StoredPromptAdmission::Steer, StoredPromptAdmission::Queue];

    app.restore_resumed_session();
    assert!(app.queue.pending_prompts().is_empty());
    assert_eq!(
        app.queue.held_prompts().collect::<Vec<_>>(),
        [
            shared_queue::PendingPrompt {
                mode: Some(StoredMode::Plan),
                text: "q1".into(),
                images: vec![ImageSource::new(ImageMediaType::Png, Arc::from("aW1hZ2U="))],
                paste_ranges: std::iter::once(0..2).collect(),
                admission: caudra_agent::PromptAdmission::Steer,
                controller: None,
            },
            shared_queue::PendingPrompt {
                mode: Some(StoredMode::Plan),
                text: "q2".into(),
                images: Vec::new(),
                paste_ranges: Vec::new(),
                admission: caudra_agent::PromptAdmission::Queue,
                controller: None,
            },
        ]
    );
    assert_eq!(app.status, Status::Idle);

    app.checkpoint();
    assert!(app.state.session.meta.queued_messages.is_empty());
    assert_eq!(app.state.session.meta.held_queued_messages, stored_prompts);

    app.restore_resumed_session();
    assert!(app.queue.pending_prompts().is_empty());
    assert_eq!(
        app.queue
            .held_prompts()
            .map(|prompt| prompt.text)
            .collect::<Vec<_>>(),
        ["q1", "q2"]
    );
}

#[derive(Clone, Copy)]
enum StoredRestore {
    Load,
    Startup,
    Rewind,
}

#[test_case(StoredRestore::Load ; "load")]
#[test_case(StoredRestore::Startup ; "startup")]
#[test_case(StoredRestore::Rewind ; "rewind")]
fn every_restore_from_the_stored_session_holds_queued_prompts(restore: StoredRestore) {
    let mut app = build_rewind_app();
    let queued = vec![stored_queued_prompt(HELD_PROMPT)];
    match restore {
        StoredRestore::Load => {
            let mut session = AppSession::new("test-model", &app.state.session.cwd);
            session.meta.queued_messages = queued;
            crate::push_history_message(&mut session, Message::user("hello".into()));
            let model = app.state.model.clone();
            app.apply_loaded_session(session, &model).unwrap();
            app.flush_restored_queue();
        }
        StoredRestore::Startup => {
            app.state.session_mut().meta.queued_messages = queued;
            app.restore_resumed_session();
        }
        StoredRestore::Rewind => {
            app.rewind_to(rewind_to_second_turn());
            assert!(!app.restored_actions().is_empty());
            app.state.session_mut().meta.queued_messages = queued;
            app.flush_restored_queue();
        }
    }

    assert!(app.queue.is_empty(), "{RESTORE_HOLDS}");
    assert!(app.queue.live_entries().is_empty(), "{RESTORE_HOLDS}");
    assert_eq!(
        app.queue
            .held_prompts()
            .map(|prompt| prompt.text)
            .collect::<Vec<_>>(),
        [HELD_PROMPT],
        "{RESTORE_HOLDS}"
    );
    assert_eq!(app.status, Status::Idle, "{RESTORE_HOLDS}");
    assert!(
        app.queue.panel_entries().iter().all(|entry| entry.held),
        "{RESTORE_HOLDS}"
    );
}

#[test]
fn a_live_respawn_keeps_held_prompts_held_and_sends_the_live_queue() {
    let mut app = held_app();
    app.state.session_mut().meta.queued_messages = vec![stored_queued_prompt(QUEUED_PROMPT)];

    app.flush_restored_queue();

    assert_eq!(
        app.queue
            .pending_prompts()
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        [QUEUED_PROMPT]
    );
    assert_eq!(app.queue.held_prompts().count(), 1);
}

fn held_app() -> App {
    let mut app = test_app();
    app.state.session_mut().meta.queued_messages = vec![stored_queued_prompt(HELD_PROMPT)];
    app.restore_resumed_session();
    assert_eq!(app.queue.held_prompts().count(), 1);
    app
}

#[test_case(false ; "idle")]
#[test_case(true ; "busy")]
fn send_now_queues_a_held_prompt_as_one_queued_now(busy: bool) {
    let mut app = held_app();
    if busy {
        app.status = Status::Streaming;
        app.run_id = 1;
    }

    let actions = queue_menu_action(&mut app, QueueActionKind::Send);

    assert_eq!(app.queue.held_prompts().count(), 0, "{SEND_NOW_QUEUES}");
    assert!(actions.is_empty(), "{SEND_NOW_QUEUES}");
    let queued: Vec<_> = app
        .queue
        .pending_prompts()
        .into_iter()
        .map(|prompt| prompt.text)
        .collect();
    assert_eq!(queued, [HELD_PROMPT], "{SEND_NOW_QUEUES}");
}

#[test]
fn deleting_a_held_prompt_drops_it_from_the_session() {
    let mut app = held_app();

    queue_menu_action(&mut app, QueueActionKind::Delete);
    app.checkpoint();

    assert_eq!(app.queue.held_prompts().count(), 0);
    assert!(app.queue.panel_entries().is_empty());
    assert!(app.state.session.meta.held_queued_messages.is_empty());
    assert!(app.state.session.meta.queued_messages.is_empty());
}

#[test]
fn editing_a_held_prompt_keeps_it_held() {
    let mut app = held_app();

    queue_menu_action(&mut app, QueueActionKind::Edit);
    assert!(app.queue_editor_active());
    assert_eq!(app.input_box.buffer.value(), HELD_PROMPT);
    app.input_box.set_input(EDITED_PROMPT.into());
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(actions.is_empty());
    assert!(app.queue.is_empty());
    assert_eq!(
        app.queue
            .held_prompts()
            .map(|prompt| prompt.text)
            .collect::<Vec<_>>(),
        [EDITED_PROMPT]
    );
}

#[test_case("/goal" ; "goal")]
#[test_case("/autopilot" ; "autopilot")]
fn a_goal_set_while_busy_owes_its_kickoff_after_the_turn_without_queueing(command: &str) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    let actions = app
        .run_cmdline(&format!("{command} {GOAL_CONDITION}"), 0)
        .unwrap();

    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::SendMessage(_))),
        "{GOAL_NOT_QUEUED}"
    );
    assert!(!app.mode_submission.is_open());
    assert!(app.queue.is_empty(), "{GOAL_NOT_QUEUED}");
    assert!(app.queue.panel_entries().is_empty(), "{GOAL_NOT_QUEUED}");
    assert!(app.state.goal.kickoff_pending(), "{GOAL_NOT_QUEUED}");
    assert_eq!(
        app.state.goal.active_condition().as_deref(),
        Some(GOAL_CONDITION)
    );
    assert!(
        (0..app.main_chat().message_count()).any(|index| app
            .main_chat()
            .message_at(index)
            .is_some_and(|message| message.text == crate::app::queue::GOAL_KICKOFF_NOTICE)),
        "{GOAL_NOT_QUEUED}"
    );

    end_turn(&mut app);
    assert!(app.state.goal.kickoff_pending(), "{GOAL_NOT_QUEUED}");
    assert!(app.goal_checkin_due(), "{GOAL_NOT_QUEUED}");
}

/// The turn is what earns the row, so the publication that fences conversation
/// grants against it can only attach here.
#[test]
fn the_first_run_creates_the_row_and_publishes_permissions() {
    let (_tmp, dir, writer, mut app) = pending_app();
    let actions = app.submit_prompt(queued_msg(FIRST_TURN_PROMPT));

    assert!(matches!(actions, SubmitOutcome::Started(_)));
    assert!(app.conversation_permissions.is_published());
    assert!(app.permissions.conversation_permission_snapshot().is_some());
    assert_eq!(saved_sessions(&app, &dir), 1);
    drain_writer(app, writer);
}

/// Without a published row a conversation grant has nothing to be fenced
/// against, so the turn is refused rather than run unprotected.
#[test]
fn a_failed_publication_rejects_the_run() {
    let (_tmp, dir, writer, mut app) = pending_app();
    // A directory where the database belongs fails the open whoever runs the
    // suite, which a read-only state dir does not.
    let database = dir.path().join(caudra_storage::sessions::SESSIONS_DB_FILE);
    fs::remove_file(&database).unwrap();
    fs::create_dir(&database).unwrap();

    let actions = app.submit_prompt(queued_msg(FIRST_TURN_PROMPT));

    assert!(
        matches!(actions, SubmitOutcome::RunRefused(error) if error.starts_with(queue::PERMISSION_PUBLISH_ERR))
    );
    assert!(!app.conversation_permissions.is_published());
    assert!(
        app.status_bar
            .flash_text()
            .is_some_and(|flash| flash.contains(queue::PERMISSION_PUBLISH_ERR))
    );
    assert_eq!(app.status, Status::Idle);
    drain_writer(app, writer);
}

#[test]
fn error_event_matching_run_id_saves_session_and_queued_messages() {
    let mut app = streaming_app_with_history();
    app.queue_and_notify(queued_msg("next"));
    app.queue
        .set_delivery(caudra_agent::QueueDelivery::TogetherNextTurn);

    app.update(agent_msg(AgentEvent::Error {
        message: "boom".into(),
    }));
    app.checkpoint();

    assert_eq!(app.state.session.messages().len(), 2);
    assert_eq!(
        app.state.session.meta.queued_messages,
        [stored_queued_prompt("next")]
    );
    assert!(app.state.session.meta.queued_messages_together);
    assert!(app.queue.is_empty());

    assert_eq!(
        app.state.session.meta.queued_messages,
        [stored_queued_prompt("next")]
    );

    type_and_submit(&mut app, "replacement");
    app.checkpoint();
    assert!(app.state.session.meta.queued_messages.is_empty());
    assert!(!app.state.session.meta.queued_messages_together);
}

#[test]
fn flush_restored_queue_drops_recovery_snapshot() {
    let mut app = streaming_app_with_history();
    app.queue_and_notify(queued_msg("next"));
    app.queue
        .set_delivery(caudra_agent::QueueDelivery::TogetherNextTurn);
    app.update(agent_msg(AgentEvent::Error {
        message: "boom".into(),
    }));
    app.checkpoint();
    assert_eq!(
        app.state.session.meta.queued_messages,
        [stored_queued_prompt("next")]
    );
    assert!(app.state.session.meta.queued_messages_together);

    app.flush_restored_queue();
    app.checkpoint();
    assert_eq!(
        app.state.session.meta.queued_messages,
        [stored_queued_prompt("next")]
    );
    assert!(app.state.session.meta.queued_messages_together);
    assert!(app.recoverable_queue.is_empty());

    app.queue.clear();
    app.checkpoint();
    assert!(app.state.session.meta.queued_messages.is_empty());
}

#[test]
fn shutdown_preparation_preserves_unclaimed_queue_for_the_final_checkpoint() {
    let mut app = app_with_queued_message();

    app.prepare_shutdown();
    app.disconnect_agent_queue();
    app.checkpoint_now();

    assert_eq!(
        app.state.session.meta.queued_messages,
        [stored_queued_prompt("queued")]
    );
}

#[test]
fn a_pasted_image_saves_in_a_queued_prompt_as_a_reference() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let (queue, _receiver) = shared_queue::queue();
    app.queue.set_shared(queue);
    app.status = Status::Streaming;
    app.run_id = 1;
    let _image = paste_image(&mut app);
    app.update(Msg::Paste(QUEUED_WITH_IMAGE.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.checkpoint_now();

    let id = app.state.session.id;
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    let [queued] = saved.meta.queued_messages.as_slice() else {
        panic!(
            "expected one queued prompt, got {:?}",
            saved.meta.queued_messages
        );
    };
    assert_eq!(queued.text, QUEUED_WITH_IMAGE);
    assert!(all_references(&queued.images), "{PASTED_IMAGE_INLINE}");
}

#[test]
fn stashing_is_refused_while_a_queued_prompt_is_being_edited() {
    let (_tmp, mut app) = stash_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.queue_and_notify(queued_msg("queued"));
    app.queue.set_focus_at(0);
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.queue_editor_active());

    app.execute_command(cmd("/stash"), 0);

    assert_eq!(app.input_box.buffer.value(), "queued");
    assert!(stash_entries(&app).is_empty());
}

#[test]
fn restoring_is_refused_while_a_queued_prompt_is_being_edited() {
    let (_tmp, mut app) = stash_app();
    app.update(Msg::Paste("stashed".into()));
    app.execute_command(cmd("/stash"), 0);

    app.status = Status::Streaming;
    app.run_id = 1;
    app.queue_and_notify(queued_msg("queued"));
    app.queue.set_focus_at(0);
    app.update(Msg::Key(key(KeyCode::Enter)));

    app.execute_command(cmd("/stash pop"), 0);

    assert_eq!(app.input_box.buffer.value(), "queued");
    assert_eq!(stash_entries(&app).len(), 1);
}
