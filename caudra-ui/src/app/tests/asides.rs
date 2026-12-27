use super::*;
use test_case::test_case;

use super::btw::{
    ANSWER_NOUN, DRAFT_SEPARATOR, FILLED_PREFIX, FILLED_SUFFIX, NO_SUGGESTION, NOTHING_FILLED,
    NOTHING_TO_SUMMARIZE,
};
use crate::components::command::ASIDE_SUMMARIZE;
use crate::components::counted;
use crate::components::side_transcript::BtwResult;
use caudra_agent::agent::aside::{SUGGEST_HEADER, SuggestedAnswer, Suggestion};
use caudra_agent::session::control::AsideAsk;

const QUESTION_BTW_INVOCATION: &str = "question-btw-invocation";

const QUESTION_BTW_BACK_CONTROL: usize = 0;

#[test_case(LedgerPurpose::Goal; "goal")]
#[test_case(LedgerPurpose::Compaction; "compaction")]
#[test_case(LedgerPurpose::Title; "title")]
#[test_case(LedgerPurpose::Btw; "btw")]
#[test_case(LedgerPurpose::Extract; "extract")]
#[test_case(LedgerPurpose::ToolJsonRepair; "repair")]
#[test_case(LedgerPurpose::Decision; "decision")]
#[test_case(LedgerPurpose::Memory; "memory")]
#[test_case(LedgerPurpose::Autopilot; "autopilot")]
#[test_case(LedgerPurpose::CacheWarm; "cache_warm")]
#[test_case(LedgerPurpose::Learning; "learning")]
#[test_case(LedgerPurpose::Embedding; "embedding")]
#[test_case(LedgerPurpose::Image; "image")]
#[test_case(LedgerPurpose::Browser; "browser")]
#[test_case(LedgerPurpose::Computer; "computer")]
fn activity_excludes_auxiliary_model_responses(purpose: LedgerPurpose) {
    let mut app = test_app();
    app.run_id = 1;
    for child in [false, true] {
        let event = turn_complete_from(
            TEST_PROVIDER,
            TokenUsage::default(),
            MAIN_MODEL,
            None,
            purpose,
            0,
        );
        app.update(if child {
            subagent_msg(event, ACTIVITY_TASK, None)
        } else {
            agent_msg(event)
        });
    }

    assert_eq!(
        app.state.session.meta.activity,
        Some(SessionActivity::new())
    );
}

#[test_case(false; "live")]
#[test_case(true; "restored")]
fn clicking_task_delivery_opens_chat_named_by_typed_origin(restored: bool) {
    const DELIVERY_TEXT: &str = "Task friendly-test-wren: success.\n\nUseful delivered result.";
    const INVOCATION: &str = "private-invocation";
    const EVENT: &str = "private-event";
    let mut app = app_with_subagent();
    let origin = TaskEventOrigin {
        task_id: TASK_ID.into(),
        invocation_id: INVOCATION.into(),
        event_id: EVENT.into(),
    };
    if restored {
        let history =
            crate::history_items(&[Message::task_observation(DELIVERY_TEXT.into(), origin)]);
        let (display, _) = crate::chat::history_to_display(
            &history,
            &HashMap::new(),
            &Default::default(),
            false,
            Path::new(crate::chat::TEST_ROOT),
        );
        app.chats[0].load_messages(display);
    } else {
        app.chats[0].handle_event(
            AgentEvent::Injected {
                text: DELIVERY_TEXT.into(),
                message_id: None,
                task_event: Some(origin),
                peer_event: None,
                hook_event: None,
                autopilot_event: None,
            },
            None,
        );
    }
    let area = Rect::new(0, 0, 60, 30);
    set_zone(&mut app, SelectionZone::Messages, area);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal
        .draw(|frame| app.chats[0].view(frame, area, false, false))
        .unwrap();
    let row = (0..area.height)
        .find(|&row| {
            let text: String = (0..area.width)
                .map(|column| terminal.backend().buffer()[(column, row)].symbol())
                .collect();
            text.contains("open chat")
        })
        .unwrap();
    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, row));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 5, row));
    assert_eq!(
        app.chats[app.active_chat].task_id().map(|id| id.as_ref()),
        Some(TASK_ID)
    );
}

#[test]
fn run_cmdline_splits_args_off_the_name() {
    let mut app = test_app();

    let actions = app.run_cmdline("/btw what is rust?", 0).unwrap();

    assert!(matches!(&actions[..], [Action::Btw(q)] if q == "what is rust?"));
}

#[test]
fn btw_with_question_returns_action() {
    let mut app = test_app();
    let actions = app.execute_command(
        ParsedCommand {
            name: "/btw".into(),
            args: "what is rust?".into(),
        },
        0,
    );
    assert!(matches!(&actions[..], [Action::Btw(q)] if q == "what is rust?"));
}

/// The run reports a request's spend once as spend and once with its turn;
/// only the first is billed.
#[test]
fn a_btw_answer_is_billed_once() {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();

    app.await_btw_run();
    let _ = app.tick();

    assert_eq!(app.state.token_usage.input, QUESTION_BTW_INPUT_TOKENS);
    let billed = &app.state.session.usage_by_model()[&btw_billed_model()];
    assert_eq!(billed.input, QUESTION_BTW_INPUT_TOKENS);
    assert_eq!(app.state.cost, billed.cost);
}

#[test]
fn btw_modal_key_routing_and_animation() {
    let mut app = btw_ready_app();
    app.start_btw(BTW_QUESTION.into());

    assert!(app.btw.is_running());
    assert_eq!(app.btw.cadence(), Cadence::SPINNER);

    let actions = app.update(Msg::Key(key(KeyCode::Char('x'))));
    assert!(actions.is_empty());
    assert!(app.btw.is_open());
    assert_eq!(
        app.input_box.buffer.value(),
        "",
        "a key typed at the modal never reaches the composer"
    );
    assert_eq!(btw_input(&app), "x");

    app.update(Msg::Key(kb::DELETE_WORD.to_key_event()));
    assert_eq!(btw_input(&app), "", "{BTW_CHORD_SWALLOWED}");
    assert!(app.btw.is_open(), "{BTW_CHORD_SWALLOWED}");

    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(actions.is_empty());
    let _ = app.tick();
    assert!(!app.btw.is_open());
    assert!(app.btw.is_running(), "{BTW_RUN_KEPT}");
    assert_eq!(
        app.btw.cadence(),
        Cadence::polling(super::btw::BACKGROUND_POLL)
    );
}

fn btw_billed_model() -> String {
    format!("{TEST_PROVIDER}/{}", test_model().id)
}

/// Takes the session's request prefix away from `app` and from the runtime that answers its side
/// questions, as before the session's first request.
fn unready_btw_prompt(app: &mut App) {
    app.btw_prompt = None;
    app.btw.harness.as_ref().unwrap().bind(None);
}

#[test_case(false; "main_while_task_focused")]
#[test_case(true; "task_while_main_focused")]
fn aside_control_targets_the_conversation_without_changing_focus(task: bool) {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Live, true);
    app.active_chat = usize::from(!task);
    app.sync_subagent_input_target();
    let AsideAdmission::Started { run_id, .. } = controlled_aside(
        &mut app,
        task.then(|| TASK_ID.into()),
        AsidePrompt::Question(BTW_QUESTION.into()),
    ) else {
        panic!("{BTW_NOT_SENT}")
    };
    assert_eq!(app.active_chat, usize::from(!task));
    assert_eq!(
        app.btw
            .thread()
            .unwrap()
            .base_texts()
            .contains(&TASK_BTW_REQUEST.to_owned()),
        task
    );
    assert!(stop_controlled_aside(&mut app, run_id));
}

/// Two remote sides follow up on one answered thread at once: the second is
/// refused, and the follow-up that runs stays in the first thread.
#[test]
fn following_up_at_once_runs_only_the_first_follow_up() {
    let (mut app, script) = btw_scripted_app();
    let received = attach_aside_client(&app);
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    let thread_id = app.btw.thread().unwrap().id;
    let follow_up = |app: &mut App, label: &str| {
        aside_asked_by(
            app,
            None,
            AsidePrompt::Question(BTW_FOLLOW_UP.into()),
            Some(Controller {
                id: ControllerId::generate(),
                label: label.into(),
            }),
        )
    };
    assert!(matches!(
        follow_up(&mut app, REMOTE_ASKER),
        AsideAdmission::Started { .. }
    ));
    assert!(matches!(
        follow_up(&mut app, OTHER_REMOTE_ASKER),
        AsideAdmission::Busy
    ));
    assert_eq!(btw_input(&app), "");
    let published = published_asides(&received);
    assert_eq!(
        started_by(&published),
        [None, Some(REMOTE_ASKER.to_owned())]
    );
    assert!(published.iter().all(|event| event.thread_id == thread_id));
}

/// One side stops the run the other asked: whoever asked, every client
/// hears it ended cancelled under its asker, and the asker's completion
/// says so.
#[test_case(true; "screen_stops_a_remote_question")]
#[test_case(false; "remote_stops_a_screen_question")]
fn a_stop_from_the_other_side_ends_the_run_for_everyone(remote_asks: bool) {
    let mut app = btw_ready_app();
    let received = attach_aside_client(&app);
    if remote_asks {
        let AsideAdmission::Started { completion, .. } = aside_asked_by(
            &mut app,
            None,
            AsidePrompt::Question(BTW_QUESTION.into()),
            Some(remote_controller()),
        ) else {
            panic!("{BTW_NOT_SENT}")
        };
        app.stop_btw_run();
        assert_eq!(completion.try_recv().unwrap().1, Ok(DoneReason::Cancelled));
    } else {
        app.start_btw(BTW_QUESTION.into());
        let run_id = published_asides(&received)[0].aside_id;
        assert!(stop_controlled_aside(&mut app, run_id));
    }
    let published = published_asides(&received);
    let ended = published.last().unwrap();
    assert_eq!(
        ended.change,
        AsideChange::Ended {
            end: AsideEnd::cancelled()
        }
    );
    assert_eq!(
        ended.controller.as_ref().map(|asker| asker.label.as_str()),
        remote_asks.then_some(REMOTE_ASKER)
    );
    assert!(!app.btw.is_running());
}

/// The marker shows where the thread's view of the conversation ends, and
/// leaves with the thread however the modal was dismissed.
#[test]
fn btw_marks_the_cutoff_and_clears_it_when_the_modal_closes() {
    let mut app = btw_ready_app();
    let before = app.main_chat().message_count();

    app.start_btw(BTW_QUESTION.into());

    assert!(app.btw.is_open());
    assert!(app.btw.thread().is_some());
    assert_eq!(app.main_chat().message_count(), before + 1);
    assert_eq!(
        notice_texts(&mut app),
        [super::btw::BTW_CUTOFF_MARKER],
        "the marker is the newest row"
    );

    app.main_chat().push(DisplayMessage::new(
        DisplayRole::Assistant,
        "the agent kept talking".into(),
    ));
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    assert!(app.btw.thread().is_none());
    assert!(notice_texts(&mut app).is_empty(), "the marker is gone");
    assert_eq!(
        app.main_chat().message_count(),
        before + 1,
        "only the marker left; the row appended after it stays"
    );
}

const COMPOSER_DRAFT: &str = "a message for the agent";

/// `F2` reads nothing until the first question goes, so the answer sees the
/// conversation as it stands then, and the composer keeps its own draft.
#[test]
fn f2_opens_an_empty_btw_that_captures_on_the_first_send() {
    let mut app = btw_ready_app();
    app.input_box.set_input(COMPOSER_DRAFT.into());

    press_ask_btw(&mut app);
    assert!(app.btw.is_open());
    assert!(!app.btw.is_clarifying());
    assert!(btw_questions(&app).is_empty());
    assert!(app.btw.thread().is_none());
    assert!(notice_texts(&mut app).is_empty(), "no cutoff before a send");

    app.update(Msg::Paste(BTW_QUESTION.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(app.btw.thread().unwrap().pending(), Some(BTW_QUESTION));
    assert!(app.btw.is_running());
    assert_eq!(btw_questions(&app), [BTW_QUESTION]);
    assert_eq!(notice_texts(&mut app), [super::btw::BTW_CUTOFF_MARKER]);
    assert_eq!(app.input_box.buffer.value(), COMPOSER_DRAFT);
}

#[test]
fn f2_before_the_prompt_is_captured_flashes_instead_of_opening() {
    let mut app = test_app();

    press_ask_btw(&mut app);

    assert!(!app.btw.is_open());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::btw::PROMPT_INITIALIZING)
    );
}

#[test_case(TaskSource::Live ; "open_task")]
#[test_case(TaskSource::Finished ; "finished_task")]
fn f2_in_a_task_chat_asks_about_that_task(source: TaskSource) {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, source, true);

    press_ask_btw(&mut app);
    app.update(Msg::Paste(BTW_QUESTION.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));

    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.base_texts(), [TASK_BTW_REQUEST]);
    assert_eq!(chat_notices(&app, 1), [super::btw::BTW_CUTOFF_MARKER]);
    assert!(chat_notices(&app, 0).is_empty(), "main keeps no marker");
}

fn follow_up_typed() -> App {
    btw_awaiting_follow_up().0
}

/// Esc keeps the thread and what was typed and not yet sent.
#[test_case(ask_draft_typed, ASK_DRAFT ; "first_question")]
#[test_case(follow_up_typed, BTW_FOLLOW_UP ; "follow_up")]
fn an_unsent_btw_question_comes_back_on_the_next_f2(setup: fn() -> App, unsent: &str) {
    let mut app = setup();
    let questions = btw_questions(&app);
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    assert!(!app.btw.is_open());
    assert!(app.btw.thread().is_none());

    press_ask_btw(&mut app);

    assert_eq!(btw_input(&app), unsent);
    assert_eq!(btw_questions(&app), questions, "{BTW_THREAD_KEPT}");
}

const BTW_THREAD_KEPT: &str = "a closed /btw thread must come back with what it showed";

const MAIN_MOVED_ON: &str = "the agent kept working";

fn btw_answered_and_closed() -> (App, BtwScript) {
    let (mut app, script) = btw_awaiting_follow_up();
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    assert!(app.btw.thread().is_none());
    assert!(
        notice_texts(&mut app).is_empty(),
        "a closed thread keeps no marker"
    );
    (app, script)
}

/// What the main agent would commit while a closed thread waits: one more
/// message, or a rewrite such as a compaction, which starts a new epoch.
fn advance_main_history(app: &mut App, new_epoch: bool) {
    let history = app.shared_history.as_ref().unwrap();
    let current = history.load_full();
    let mut messages = Vec::clone(&current.messages);
    messages.extend(crate::expand_message(
        &Message::user(MAIN_MOVED_ON.into()),
        messages.last().map(|item| item.id),
    ));
    let next = if new_epoch {
        HistorySnapshot::new(messages)
    } else {
        HistorySnapshot {
            epoch: current.epoch,
            messages: Arc::new(messages),
            rewrite_generation: current.rewrite_generation,
            archived: Arc::default(),
        }
    };
    history.store(Arc::new(next));
}

#[test_case(false ; "f2")]
#[test_case(true ; "slash_btw")]
fn a_closed_btw_thread_reopens_on_the_same_lineage(by_command: bool) {
    let (mut app, _script) = btw_answered_and_closed();

    if by_command {
        app.start_btw(BTW_FOLLOW_UP.into());
    } else {
        press_ask_btw(&mut app);
        assert_eq!(btw_questions(&app), [BTW_QUESTION], "{BTW_THREAD_KEPT}");
        app.update(Msg::Key(key(KeyCode::Enter)));
    }

    let thread = app.btw.thread().unwrap();
    assert_eq!((thread.exchange_count(), thread.quoted_count()), (1, 0));
    assert_eq!(thread.pending(), Some(BTW_FOLLOW_UP));
    assert!(app.btw.is_running());
    assert_eq!(btw_questions(&app), [BTW_QUESTION, BTW_FOLLOW_UP]);
    let draft = if by_command { BTW_FOLLOW_UP } else { "" };
    assert_eq!(
        btw_input(&app),
        draft,
        "a command's question leaves the kept draft alone"
    );
    assert_eq!(notice_texts(&mut app), [super::btw::BTW_CUTOFF_MARKER]);
}

#[test_case(false ; "appended")]
#[test_case(true ; "new_epoch")]
fn a_btw_thread_catches_up_with_a_conversation_that_moved_on(new_epoch: bool) {
    let (mut app, _script) = btw_answered_and_closed();
    advance_main_history(&mut app, new_epoch);

    press_ask_btw(&mut app);
    assert_eq!(btw_questions(&app), [BTW_QUESTION], "{BTW_THREAD_KEPT}");
    assert!(
        notice_texts(&mut app).is_empty(),
        "a thread behind its conversation has no cutoff to mark"
    );
    app.update(Msg::Key(key(KeyCode::Enter)));

    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.quoted_count(), 1);
    assert_eq!(thread.exchange_count(), 0);
    assert_eq!(thread.pending(), Some(BTW_FOLLOW_UP));
    assert!(thread.base_texts().iter().any(|text| text == MAIN_MOVED_ON));
    assert_eq!(notice_texts(&mut app), [super::btw::BTW_CUTOFF_MARKER]);
}

/// A `/btw` that reopens a kept thread but cannot catch it up leaves its
/// question in the window's composer rather than dropping it.
#[test]
fn a_btw_question_that_cannot_catch_up_stays_in_the_composer() {
    let (mut app, _script) = btw_answered_and_closed();
    advance_main_history(&mut app, false);
    unready_btw_prompt(&mut app);

    app.start_btw(BTW_SECOND_QUESTION.into());

    assert!(app.btw.is_open());
    assert_eq!(btw_input(&app), BTW_SECOND_QUESTION);
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::btw::PROMPT_INITIALIZING)
    );
}

/// A kept task thread whose conversation cannot be read for a moment is
/// still kept, and reopens once the conversation is back.
#[test]
fn a_kept_btw_thread_outlives_an_unreadable_conversation() {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let live = task_btw_source(&mut app, TaskSource::Live, true);
    ask_aside(&mut app, &format!("/btw {BTW_QUESTION}"));
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    drop(live);

    ask_aside(&mut app, &format!("/btw {BTW_FOLLOW_UP}"));
    assert!(!app.btw.is_open());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::btw::TASK_HISTORY_UNAVAILABLE)
    );

    let _live = task_btw_source(&mut app, TaskSource::Live, true);
    press_ask_btw(&mut app);
    assert_eq!(btw_questions(&app), [BTW_QUESTION], "{BTW_THREAD_KEPT}");
}

/// Interrupting an answer puts the question queued behind it back in the
/// composer, so it never goes out on its own later.
#[test]
fn interrupting_a_btw_answer_unqueues_the_question_behind_it() {
    let (mut app, _script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    for c in BTW_FOLLOW_UP.chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(btw_input(&app), "", "the question is held");

    app.update(Msg::Key(kb::QUIT.to_key_event()));
    let _ = app.tick();

    assert!(app.btw.is_open());
    assert!(!app.btw.is_running(), "{BTW_RUN_LEFT}");
    assert_eq!(btw_input(&app), BTW_FOLLOW_UP);
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 0);
}

#[test]
fn reopening_mid_answer_shows_the_question_still_running() {
    let mut app = btw_ready_app();
    app.start_btw(BTW_QUESTION.into());
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    press_ask_btw(&mut app);

    assert_eq!(btw_questions(&app), [BTW_QUESTION], "{BTW_THREAD_KEPT}");
    assert!(app.btw.is_running(), "{BTW_RUN_KEPT}");
    assert!(app.btw.window().is_some_and(SideTranscript::is_running));
    assert_eq!(app.btw.thread().unwrap().pending(), Some(BTW_QUESTION));
}

#[test]
fn interrupting_a_btw_answer_stops_its_run() {
    let (held, requests) = flume::unbounded();
    let mut app = btw_app_over(Arc::new(HeldProvider(held)));
    app.start_btw(BTW_QUESTION.into());
    let request = requests.recv_timeout(BTW_RUN_DEADLINE).expect(BTW_NOT_SENT);

    app.update(Msg::Key(kb::QUIT.to_key_event()));
    let _ = app.tick();

    assert!(!app.btw.is_running(), "{BTW_RUN_LEFT}");
    assert_eq!(
        request.recv_timeout(BTW_RUN_DEADLINE),
        Err(flume::RecvTimeoutError::Disconnected),
        "{BTW_RUN_LEFT}"
    );
    assert!(app.btw.is_open());
}

#[test_case(true, super::btw::BACKGROUND_ANSWERED ; "answered")]
#[test_case(false, super::btw::BACKGROUND_FAILED ; "failed")]
fn a_closed_btw_settles_into_its_thread_and_says_so(answers: bool, flash: &str) {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    match answers {
        true => script.responses.send(btw_reply(BTW_ANSWER)).unwrap(),
        false => drop(script),
    }
    app.await_btw_run();

    assert!(!app.btw.is_open() && !app.btw.is_running());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::btw::background_flash(flash).as_str())
    );
    press_ask_btw(&mut app);
    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.exchange_count(), usize::from(answers));
    assert!(thread.pending().is_none());
    assert_eq!(
        app.btw
            .window()
            .and_then(SideTranscript::text)
            .is_some_and(|text| text == BTW_ANSWER),
        answers
    );
}

#[test]
fn asking_again_while_a_closed_btw_still_answers_keeps_the_question_unsent() {
    let mut app = btw_ready_app();
    app.start_btw(BTW_QUESTION.into());
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    app.start_btw(BTW_FOLLOW_UP.into());

    assert!(app.btw.is_open() && app.btw.is_running(), "{BTW_RUN_KEPT}");
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::btw::STILL_ANSWERING)
    );
    assert_eq!(btw_input(&app), BTW_FOLLOW_UP);
    assert_eq!(app.btw.thread().unwrap().pending(), Some(BTW_QUESTION));
}

#[test]
fn ctrl_l_forgets_the_btw_thread_and_leaves_an_empty_ask() {
    let (mut app, _script) = btw_awaiting_follow_up();

    app.update(Msg::Key(kb::CLEAR_BTW.to_key_event()));

    assert!(app.btw.is_open() && btw_questions(&app).is_empty());
    assert!(app.btw.thread().is_none() && !app.btw.has_parked());
    assert!(notice_texts(&mut app).is_empty());
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    press_ask_btw(&mut app);
    assert!(btw_questions(&app).is_empty());
}

/// A revert forgets the side thread in the session's runtime as in the pane, so the next
/// question starts a thread of its own in both.
#[test]
fn after_a_revert_the_next_btw_starts_a_fresh_thread() {
    let mut app = build_rewind_app();
    let (provider, script) = gated_provider();
    ready_for_btw(&mut app, provider);
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    app.close_btw();
    let harness = Arc::clone(app.btw.harness.as_ref().unwrap());
    let (kept, _) = harness.thread(None, false).unwrap();

    app.rewind_to(rewind_to_second_turn());
    app.restored_actions();
    assert!(
        harness.thread(None, false).is_none(),
        "{BTW_REVERT_FORGETS}"
    );
    app.start_btw(BTW_FOLLOW_UP.into());

    assert_eq!(btw_questions(&app), [BTW_FOLLOW_UP], "{BTW_REVERT_FORGETS}");
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 0);
    let (fresh, _) = harness.thread(None, false).unwrap();
    assert_ne!(fresh, kept, "{BTW_REVERT_FORGETS}");
}

#[test_case(true ; "new_session")]
#[test_case(false ; "interrupt")]
fn only_a_session_change_forgets_a_closed_btw_thread(new_session: bool) {
    let (mut app, _script) = btw_awaiting_follow_up();

    if new_session {
        app.reset_session();
    } else {
        app.close_all_overlays();
    }
    press_ask_btw(&mut app);

    assert_eq!(btw_questions(&app).is_empty(), new_session);
}

#[test]
fn an_extract_neither_shows_nor_feeds_the_kept_btw_thread() {
    let (mut app, _script) = btw_awaiting_follow_up();
    app.close_btw();
    let (tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    assert!(!app.btw.is_open() && app.extract.is_open());
    for event in extract_answer(BTW_ANSWER, TokenUsage::default(), None) {
        tx.send(event).unwrap();
    }
    let _ = app.tick();
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    press_ask_btw(&mut app);

    assert_eq!(btw_questions(&app), [BTW_QUESTION], "{BTW_THREAD_KEPT}");
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 1);
}

#[test_case("", CATCHUP_HEADER.to_owned(), CATCHUP_PROMPT.to_owned() ; "no_focus")]
#[test_case(
    CATCHUP_FOCUS,
    format!("{CATCHUP_HEADER}: {CATCHUP_FOCUS}"),
    format!("{CATCHUP_PROMPT}{CATCHUP_FOCUS_PREFIX}{CATCHUP_FOCUS}")
    ; "with_focus"
)]
fn catchup_asks_the_canned_question_under_a_short_header(
    focus: &str,
    header: String,
    question: String,
) {
    let mut app = btw_ready_app();

    app.start_catchup(focus);

    assert!(app.btw.is_open());
    assert_eq!(btw_questions(&app), [header]);
    assert_eq!(app.btw.thread().unwrap().pending(), Some(question.as_str()));
    assert_eq!(notice_texts(&mut app), [super::btw::BTW_CUTOFF_MARKER]);
}

#[test]
fn catchup_on_an_empty_conversation_flashes_instead_of_asking() {
    let mut app = btw_ready_app();
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::history_items(&[]),
    ))));
    reinstall_asides(&mut app);

    app.start_catchup("");

    assert!(!app.btw.is_open());
    assert!(app.btw.thread().is_none());
    assert_eq!(app.status_bar.flash_text().unwrap(), NOTHING_TO_CATCH_UP);
}

/// Types `line` into the focused composer and starts the side question it
/// asks, as the event loop does.
fn ask_aside(app: &mut App, line: &str) {
    match &type_and_submit(app, line)[..] {
        [Action::Btw(question)] => app.start_btw(question.clone()),
        [Action::Catchup(focus)] => app.start_catchup(focus),
        actions => panic!("{line} asked no side question: {} actions", actions.len()),
    }
}

fn chat_notices(app: &App, index: usize) -> Vec<String> {
    let chat = &app.chats[index];
    (0..chat.message_count())
        .filter_map(|i| chat.message_at(i))
        .filter(|m| m.role == DisplayRole::Notice)
        .map(|m| m.text.clone())
        .collect()
}

const BTW_PATH_QUESTION: &str = "/etc/hosts is read when?";

const BTW_LONG_PASTE_FIRST_LINE: &str = "fn first() {}";

const BTW_PASTE_NOT_OPENED: &str = "the folded paste must open in the paste editor";

const BTW_IMAGE_LEFT_BEHIND: &str = "the picture attached in /btw must go out with the question";

#[test]
fn slash_new_in_btw_starts_a_new_side_conversation() {
    let (mut app, _script) = btw_awaiting_follow_up();
    while !btw_input(&app).is_empty() {
        app.update(Msg::Key(key(KeyCode::Backspace)));
    }

    type_into_btw(&mut app, ASIDE_NEW);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.btw.is_open());
    assert!(app.btw.thread().is_none() && btw_questions(&app).is_empty());
    assert_eq!(btw_input(&app), "");
}

#[test]
fn slash_catchup_in_btw_asks_for_a_summary_in_the_thread() {
    let (mut app, _script) = btw_awaiting_follow_up();
    while !btw_input(&app).is_empty() {
        app.update(Msg::Key(key(KeyCode::Backspace)));
    }

    type_into_btw(&mut app, ASIDE_CATCHUP);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.btw.is_running());
    assert_eq!(
        btw_questions(&app),
        [BTW_QUESTION, super::btw::CATCHUP_HEADER]
    );
    assert_eq!(
        app.btw.thread().unwrap().exchange_count(),
        1,
        "{BTW_THREAD_KEPT}"
    );
}

#[test]
fn a_custom_command_in_btw_asks_its_text_under_the_line_typed() {
    let mut app = btw_ready_app();
    with_custom_command(&mut app, BTW_CUSTOM_NAME, BTW_CUSTOM_TEXT);
    press_ask_btw(&mut app);
    let line = format!("/project:{BTW_CUSTOM_NAME}");

    type_into_btw(&mut app, &line);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.btw.is_running());
    assert_eq!(btw_questions(&app), [line]);
    assert_eq!(app.btw.thread().unwrap().pending(), Some(BTW_CUSTOM_TEXT));
}

#[test]
fn a_session_command_in_btw_says_it_does_not_run_there() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);

    type_into_btw(&mut app, BTW_SESSION_COMMAND);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.btw.is_running());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("{BTW_SESSION_COMMAND}{}", super::btw::NOT_IN_BTW).as_str())
    );
    assert_eq!(btw_input(&app), BTW_SESSION_COMMAND);
}

#[test]
fn the_paste_editor_saves_back_into_btw() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);
    app.update(Msg::Paste(BTW_LONG_PASTE.into()));
    for code in [KeyCode::Left, KeyCode::Left, KeyCode::Enter] {
        app.update(Msg::Key(key(code)));
    }
    assert!(app.paste_editor.is_open(), "{BTW_PASTE_NOT_OPENED}");

    app.update(Msg::Key(key(KeyCode::Home)));
    app.update(Msg::Key(key(KeyCode::Char('!'))));
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    )));

    assert!(!app.paste_editor.is_open());
    assert_eq!(btw_input(&app).trim_end(), format!("!{BTW_LONG_PASTE}"));
    assert!(app.input_box.is_empty(), "{BTW_REACHED_MAIN}");
}

#[test]
fn a_click_over_the_btw_paste_editor_stays_with_the_editor() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);
    app.update(Msg::Paste(BTW_LONG_PASTE.into()));
    for code in [KeyCode::Left, KeyCode::Left, KeyCode::Enter] {
        app.update(Msg::Key(key(code)));
    }
    let (row, column) = screen_hit(&mut app, BTW_LONG_PASTE_FIRST_LINE);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.paste_editor.is_open(), "{BTW_PASTE_NOT_OPENED}");
    assert!(app.btw.is_open());
}

#[test]
fn a_picture_pasted_into_btw_goes_out_with_the_question() {
    let (mut app, script) = btw_scripted_app();
    press_ask_btw(&mut app);
    let dir = private_tempdir();
    let path = dir.path().join(PASTED_IMAGE_FILE);
    fs::write(&path, crate::inline_image::tests::png_bytes(4, 4)).unwrap();

    app.update(Msg::Paste(path.display().to_string()));
    app.settle_btw_images();
    assert!(app.image_paste_rx.is_empty(), "{BTW_REACHED_MAIN}");
    assert!(
        app.input_box.pending_images().is_empty(),
        "{BTW_REACHED_MAIN}"
    );
    type_into_btw(&mut app, BTW_QUESTION);
    app.update(Msg::Key(key(KeyCode::Enter)));

    let request = script
        .requests
        .recv_timeout(BTW_RUN_DEADLINE)
        .expect(BTW_NOT_SENT);
    assert!(
        request
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .any(|block| matches!(block, ContentBlock::Image { .. })),
        "{BTW_IMAGE_LEFT_BEHIND}"
    );
}

#[test]
fn a_slash_line_naming_no_command_is_asked_as_written() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);

    type_into_btw(&mut app, BTW_PATH_QUESTION);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.btw.is_running());
    assert_eq!(app.btw.thread().unwrap().pending(), Some(BTW_PATH_QUESTION));
}

/// The header row under the window's intro, which says where it forks.
fn btw_fork_row(app: &App) -> String {
    let header = app
        .btw
        .window()
        .map(SideTranscript::header)
        .unwrap_or_default();
    assert_eq!(
        header.first().map(String::as_str),
        Some(super::btw::HEADER_INTRO)
    );
    header.get(1).cloned().unwrap_or_default()
}

#[test]
fn the_btw_header_follows_the_thread_from_fork_to_moved_on() {
    use super::btw::{FORKED_PREFIX, MAIN_SOURCE, MOVED_ON_SUFFIX, PENDING_PREFIX, PENDING_SUFFIX};
    let (mut app, script) = btw_scripted_app();

    press_ask_btw(&mut app);
    assert!(
        btw_fork_row(&app).starts_with(&format!("{PENDING_PREFIX}{MAIN_SOURCE}{PENDING_SUFFIX}")),
        "{}",
        btw_fork_row(&app)
    );

    app.update(Msg::Paste(BTW_QUESTION.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(btw_fork_row(&app).starts_with(&format!("{FORKED_PREFIX}{MAIN_SOURCE}")));
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();

    advance_main_history(&mut app, false);
    let _ = app.tick();
    assert!(
        btw_fork_row(&app).ends_with(&format!("{MAIN_SOURCE}{MOVED_ON_SUFFIX}")),
        "{}",
        btw_fork_row(&app)
    );
}

#[test]
fn a_task_btw_header_names_the_task() {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Live, true);

    ask_aside(&mut app, &format!("/btw {BTW_QUESTION}"));

    let task = format!(
        "{}{}{}",
        super::btw::FORKED_PREFIX,
        super::btw::TASK_SOURCE_PREFIX,
        app.chats[1].name
    );
    assert!(
        btw_fork_row(&app).starts_with(&task),
        "{}",
        btw_fork_row(&app)
    );
}

#[test]
fn a_btw_asked_in_another_chat_stops_the_closed_one() {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Live, true);
    ask_aside(&mut app, &format!("/btw {BTW_QUESTION}"));
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    app.active_chat = 0;
    app.sync_subagent_input_target();
    app.start_btw(BTW_FOLLOW_UP.into());
    assert!(app.btw.is_running());
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    app.active_chat = 1;
    app.sync_subagent_input_target();
    press_ask_btw(&mut app);

    let thread = app.btw.thread().unwrap();
    assert!(
        thread.pending().is_none(),
        "only one side question runs at a time"
    );
    assert_eq!(thread.exchange_count(), 0);
}

#[test_case(TaskSource::Live, true ; "open_task_continues_its_own_prefix")]
#[test_case(TaskSource::Live, false ; "open_task_without_a_prefix_borrows_mains")]
#[test_case(TaskSource::Finished, true ; "finished_task_reads_the_kept_transcript")]
#[test_case(TaskSource::Finished, false ; "restored_task_borrows_mains_prefix")]
fn btw_in_a_task_chat_reads_that_tasks_conversation(source: TaskSource, prefixed: bool) {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, source, prefixed);
    let main_key = CacheKey::session(&SessionRef::from(app.state.session.id));
    let task_key = CacheKey::task(None, TASK_ID);
    let (model, cache) = if prefixed {
        (TASK_BTW_MODEL.to_owned(), &task_key)
    } else {
        (test_model().spec(), &main_key)
    };

    ask_aside(&mut app, &format!("/btw {BTW_QUESTION}"));

    assert!(app.btw.is_open());
    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.base_texts(), [TASK_BTW_REQUEST]);
    assert_eq!(thread.route(), (model, Some(cache)));
    assert_eq!(chat_notices(&app, 1), [super::btw::BTW_CUTOFF_MARKER]);
    assert!(chat_notices(&app, 0).is_empty(), "main keeps no marker");

    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    assert!(app.btw.thread().is_none());
    assert!(
        chat_notices(&app, 1).is_empty(),
        "the task's marker is gone"
    );
}

#[test]
fn btw_over_a_task_with_no_transcript_flashes_instead_of_asking() {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Missing, true);

    ask_aside(&mut app, &format!("/btw {BTW_QUESTION}"));

    assert!(!app.btw.is_open());
    assert!(app.btw.thread().is_none());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::btw::TASK_HISTORY_UNAVAILABLE)
    );
}

#[test]
fn catchup_in_a_task_chat_summarizes_that_task() {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Live, false);

    ask_aside(&mut app, "/catchup");

    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.base_texts(), [TASK_BTW_REQUEST]);
    assert_eq!(thread.pending(), Some(CATCHUP_PROMPT));
}

const OTHER_REMOTE_ASKER: &str = "ACP 8";

const BTW_SECOND_QUESTION: &str = "and duckdb?";

const BTW_CHORD_SWALLOWED: &str = "an editing chord at /btw must edit the follow-up field";

const BTW_RUN_LEFT: &str = "leaving /btw must stop the run it was showing";

const BTW_TOOL_TURNS_KEPT: &str = "a follow-up must carry the tool turns of the answer before it";

const BTW_REVERT_FORGETS: &str = "a revert must forget the side thread in the runtime and the pane";

fn assert_btw_follow_up_in_flight(app: &App) {
    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.exchange_count(), 1);
    assert_eq!(thread.pending(), Some(BTW_FOLLOW_UP));
    assert!(app.btw.is_running(), "the follow-up is in flight");
    assert_eq!(btw_questions(app), [BTW_QUESTION, BTW_FOLLOW_UP]);
    assert_eq!(btw_input(app), "");
}

/// The tool names of the calls the `/btw` window shows.
fn btw_tool_calls(app: &App) -> Vec<String> {
    let chat = app.btw.window().unwrap().chat();
    (0..chat.message_count())
        .filter_map(|i| chat.message_at(i))
        .filter_map(|m| match &m.role {
            DisplayRole::Tool(tool) => Some(tool.name.to_string()),
            _ => None,
        })
        .collect()
}

fn has_btw_call(messages: &[Message]) -> bool {
    let blocks = || messages.iter().flat_map(|message| &message.content);
    blocks().any(|block| matches!(block, ContentBlock::ToolUse { id, .. } if id == BTW_CALL))
        && blocks().any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == BTW_CALL)
        })
}

const BTW_PERMISSION_ID: &str = "main-shell";

const BTW_PERMISSION_COMMAND: &str = "ls";

const BTW_PROMPT_HIDDEN: &str = "the approval must draw over the open /btw window";

const BTW_APPROVAL_LEFT: &str = "leaving /btw must take its approval off the prompt";

#[test]
fn a_btw_approval_draws_over_the_open_window() {
    let (mut app, _script, _) = btw_awaiting_approval();

    assert!(app.btw.is_open() && app.btw.is_running());
    assert_eq!(
        app.permission_prompt.requester(),
        Some(super::btw::PERMISSION_ORIGIN)
    );
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    assert!(
        buffer_text(terminal.backend().buffer()).contains(BTW_QUESTION),
        "{BTW_PROMPT_HIDDEN}"
    );
    let column = TEST_AREA.width / 2;
    assert!(
        (TEST_AREA.top()..TEST_AREA.bottom()).any(|row| {
            let at = Position::new(column, row);
            app.permission_prompt.contains(at) && app.btw.contains(at)
        }),
        "{BTW_PROMPT_HIDDEN}"
    );
}

#[test]
fn keys_reach_the_btw_approval_before_the_window() {
    let (mut app, _script, _) = btw_awaiting_approval();

    app.update(Msg::Key(key(KeyCode::Char('x'))));
    app.update(Msg::Paste(BTW_FOLLOW_UP.into()));

    assert_eq!(btw_input(&app), "", "the prompt holds the keyboard");
    assert!(app.btw.is_open() && app.permission_prompt.is_open());
}

#[test]
fn the_line_under_a_btw_answer_counts_every_request_it_made() {
    let (mut app, script, request_id) = btw_awaiting_approval();
    app.apply_permission_decision(PermissionDecision {
        request_id,
        answer: PermissionAnswer::AllowOnce,
    });
    app.finish_permission_jobs();
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();

    let chat = app.btw.window().unwrap().chat();
    let summary = (0..chat.message_count())
        .filter_map(|i| chat.message_at(i))
        .rfind(|message| message.role == DisplayRole::Notice)
        .map(|message| message.text.clone())
        .unwrap_or_default();
    let requests = crate::components::counted(2, crate::components::side_transcript::REQUEST_NOUN);
    assert!(summary.contains(&requests), "{summary}");
}

#[test_case(App::close_btw ; "close")]
#[test_case(App::close_all_overlays ; "close_all")]
fn leaving_btw_withdraws_its_approval(leave: fn(&mut App)) {
    let (mut app, _script, request_id) = btw_awaiting_approval();

    leave(&mut app);

    assert!(!app.btw.is_running(), "{BTW_RUN_LEFT}");
    assert!(!app.permission_prompt.is_open(), "{BTW_APPROVAL_LEFT}");
    assert!(app.task_interactions.permissions.is_empty());
    app.await_btw_approval_gone(&request_id);
    assert!(
        app.permissions.pending_request(&request_id).is_none(),
        "the cancelled call no longer waits on an answer"
    );
}

/// A stopped side question tells its clients once that its approval is gone, though its call
/// lets go of it again as it unwinds.
#[test]
fn a_stopped_btw_approval_is_resolved_once() {
    let (mut app, _script, request_id) = btw_awaiting_approval();
    let client = attach_aside_client(&app);

    app.close_btw();
    app.await_btw_approval_gone(&request_id);
    app.deliver_btw_harness();

    let resolved = client
        .drain()
        .filter(|envelope| {
            matches!(
                &envelope.event,
                AgentEvent::PermissionRequestResolved { request_id: gone, .. } if *gone == request_id
            )
        })
        .count();
    assert_eq!(resolved, 1);
}

#[test]
fn a_main_approval_draws_over_an_open_btw_and_keeps_it() {
    let mut app = btw_ready_app();
    app.run_id = 1;
    app.start_btw(BTW_QUESTION.into());

    app.update(agent_msg(permission_event(
        BTW_PERMISSION_ID,
        BTW_PERMISSION_COMMAND,
    )));

    assert!(app.btw.is_open() && app.btw.is_running());
    assert_eq!(app.permission_prompt.request_id(), Some(BTW_PERMISSION_ID));
    assert!(app.prompt_over_btw());
}

/// A side question reads with real tools, and its window draws each call as
/// the main transcript would, over the main request's own prefix.
#[test]
fn a_btw_answer_shows_the_tool_calls_it_made() {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_file_read()).unwrap();
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();

    app.await_btw_run();

    assert_eq!(btw_tool_calls(&app), [FILE_READ_TOOL_NAME]);
    assert_eq!(
        app.btw
            .window()
            .unwrap()
            .chat()
            .last_reply_source()
            .as_deref(),
        Some(BTW_ANSWER)
    );
    let requests: Vec<BtwRequest> = script.requests.try_iter().collect();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.system, BTW_SYSTEM);
        assert_eq!(request.tools, btw_tools());
    }
}

#[test]
fn a_btw_files_the_tools_it_used_with_the_session() {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_file_read()).unwrap();
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();

    app.await_btw_run();

    let used = app.state.session.tool_usage();
    let used: Vec<_> = used.iter().map(|row| (&*row.tool, row.calls)).collect();
    assert_eq!(used, [(FILE_READ_TOOL_NAME, 1)]);
}

#[test]
fn a_btw_follow_up_carries_the_tool_turns_before_it() {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_file_read()).unwrap();
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    assert!(
        has_btw_call(app.btw.thread().unwrap().messages()),
        "{BTW_TOOL_TURNS_KEPT}"
    );
    app.update(Msg::Paste(BTW_FOLLOW_UP.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();

    app.await_btw_run();

    let follow_up = script.requests.try_iter().last().unwrap();
    assert!(has_btw_call(&follow_up.messages), "{BTW_TOOL_TURNS_KEPT}");
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 2);
}

/// A side question needs no idle agent: it runs beside the turn, which it
/// neither waits for nor touches.
#[test]
fn a_btw_is_answered_while_the_main_turn_runs() {
    let (mut app, script) = btw_scripted_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    ask_aside(&mut app, &format!("/btw {BTW_QUESTION}"));
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();

    assert_eq!(app.btw.thread().unwrap().exchange_count(), 1);
    assert_eq!(app.status, Status::Streaming, "{EXPECT_RUN_LEFT_ALONE}");
    assert_eq!(app.run_id, 1, "{EXPECT_RUN_LEFT_ALONE}");
}

fn question_btw_scripted() -> (App, PendingAnswer, BtwScript) {
    let (app, script) = btw_scripted_app();
    let (app, answers) = question_btw_over(app);
    (app, answers, script)
}

#[test_case(false; "transcript")]
#[test_case(true; "workbench")]
fn question_btw_first_composer_owns_keys_and_paste_without_answering(workbench: bool) {
    let (mut app, answers) = question_btw_app();
    if workbench {
        app.execute_command(cmd("/workbench"), 0);
        assert!(app.workbench.is_open());
    }
    let before = rendered_question(&mut app);
    assert!(before.contains(QUESTION_ANSWER));
    let history = app.state.session.messages().to_vec();
    let run_id = app.run_id;

    assert_eq!(kb::ASK_BTW.code, KeyCode::F(2));
    assert!(app.update(Msg::Key(kb::ASK_BTW.to_key_event())).is_empty());
    assert!(app.btw.is_open());
    assert!(app.btw.is_clarifying());
    assert!(!app.btw.is_running());
    assert!(app.btw.thread().is_none());
    assert!(rendered(&mut app).contains(QUESTION_TEXT));
    assert!(app.update(Msg::Paste(BTW_QUESTION.into())).is_empty());
    assert!(app.update(Msg::Key(key(KeyCode::Char('!')))).is_empty());
    assert!(app.update(Msg::Key(key(KeyCode::Backspace))).is_empty());
    assert_eq!(btw_input(&app), BTW_QUESTION);
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));

    assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    assert!(!app.btw.is_open());
    assert!(app.btw.is_clarifying());
    assert!(app.btw.thread().is_none());
    assert!(app.update(Msg::Key(kb::ASK_BTW.to_key_event())).is_empty());
    assert_eq!(btw_input(&app), BTW_QUESTION);
    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    let thread = app.btw.thread().unwrap();
    let pending = thread.pending().unwrap();
    assert!(pending.contains(&app.question_form.clarification_context()));
    assert!(pending.ends_with(BTW_QUESTION));
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    let _ = app.tick();

    assert!(!app.btw.is_open());
    assert!(app.btw.is_clarifying());
    assert!(app.btw.thread().is_some());
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(app.status, Status::Streaming, "{EXPECT_RUN_LEFT_ALONE}");
    assert_eq!(app.run_id, run_id, "{EXPECT_RUN_LEFT_ALONE}");
    assert_eq!(app.state.session.messages(), history.as_slice());
    assert_eq!(app.input_box.buffer.value(), QUESTION_BTW_MAIN_DRAFT);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(app.workbench.is_open(), workbench);
}

#[test_case(false; "keyboard_back")]
#[test_case(true; "footer_back")]
fn question_btw_back_retains_answer_thread_and_unsent_draft(mouse: bool) {
    let (mut app, answers, script) = question_btw_scripted();
    let before = rendered_question(&mut app);
    question_btw_streaming(&mut app);
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 1);
    let questions = btw_questions(&app);
    app.update(Msg::Paste(BTW_FOLLOW_UP.into()));

    if mouse {
        rendered(&mut app);
        let back = app
            .btw
            .window()
            .unwrap()
            .footer_hit(QUESTION_BTW_BACK_CONTROL);
        assert!(!back.is_empty());
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            assert!(app.update(mouse_event(kind, back.x, back.y)).is_empty());
        }
    } else {
        assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    }
    let _ = app.tick();
    assert!(!app.btw.is_open());
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));

    app.update(Msg::Key(kb::ASK_BTW.to_key_event()));
    assert!(app.btw.is_open());
    assert_eq!(btw_questions(&app), questions);
    assert_eq!(btw_input(&app), BTW_FOLLOW_UP);
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 1);
    assert_eq!(notice_texts(&mut app), [super::btw::BTW_CUTOFF_MARKER]);
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 1);
    assert_eq!(app.btw.thread().unwrap().pending(), Some(BTW_FOLLOW_UP));
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(app.status, Status::Streaming);
}

#[test_case(KeyCode::Enter; "submit")]
#[test_case(KeyCode::Esc; "dismiss")]
#[test_case(KeyCode::Char('c'); "cancel")]
fn question_btw_is_discarded_when_the_form_finishes(code: KeyCode) {
    let (mut app, answers, script) = question_btw_scripted();
    question_btw_streaming(&mut app);
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    app.update(Msg::Paste(BTW_FOLLOW_UP.into()));
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(app.btw.is_clarifying());
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    if code == KeyCode::Esc {
        app.update(Msg::Key(key(KeyCode::Esc)));
        assert!(app.question_form.is_open());
    }
    let event = if code == KeyCode::Char('c') {
        kb::QUIT.to_key_event()
    } else {
        key(code)
    };
    let actions = app.update(Msg::Key(event));

    assert!(!app.question_form.is_open());
    assert!(!app.btw.is_open());
    assert!(!app.btw.is_clarifying());
    assert!(btw_input(&app).is_empty());
    assert!(app.btw.thread().is_none());
    assert!(notice_texts(&mut app).is_empty());
    match code {
        KeyCode::Enter => {
            assert!(actions.is_empty());
            let submitted: Vec<Vec<String>> =
                serde_json::from_str(&answers.try_recv().unwrap()).unwrap();
            assert_eq!(submitted, vec![vec![QUESTION_ANSWER.to_owned()]]);
        }
        KeyCode::Esc => {
            assert!(actions.is_empty());
            assert_eq!(answers.try_recv().unwrap(), QUESTION_DISMISSED_REPLY);
        }
        _ => assert!(matches!(
            actions.as_slice(),
            [Action::CancelAgent { run_id: 1 }]
        )),
    }
    assert!(answers.try_recv().is_err());
}

#[test_case(false; "visible_clarification")]
#[test_case(true; "retained_clarification")]
fn question_btw_is_discarded_when_an_agent_replaces_the_form(hidden: bool) {
    let (mut app, answers) = question_btw_app();
    question_btw_streaming(&mut app);
    app.update(Msg::Paste(BTW_FOLLOW_UP.into()));
    if hidden {
        app.update(Msg::Key(key(KeyCode::Esc)));
    }
    assert!(
        app.update(agent_msg(AgentEvent::Question(Box::new(QuestionEvent {
            questions: vec![AskedQuestion {
                question: QUESTION_BTW_REPLACEMENT.into(),
                header: QUESTION_HEADER.into(),
                options: vec![QuestionOption {
                    label: QUESTION_OPTION.into(),
                    description: String::new(),
                }],
                multiple: false,
                ..Default::default()
            }],
            ..QuestionEvent::default()
        }))))
        .is_empty()
    );

    assert!(app.question_form.is_open());
    assert!(rendered_question(&mut app).contains(QUESTION_BTW_REPLACEMENT));
    assert!(!app.btw.is_clarifying());
    assert!(!app.btw.is_open());
    assert!(btw_input(&app).is_empty());
    assert!(app.btw.thread().is_none());
    assert!(notice_texts(&mut app).is_empty());
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(app.status, Status::Streaming);
}

#[test_case(false; "subagent_question")]
#[test_case(true; "task_provenance_without_subagent")]
fn question_btw_reads_the_asking_tasks_conversation(task: bool) {
    let (mut app, answers) = question_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Live, true);
    if task {
        app.task_interactions.question = Some(Arc::new(TaskProvenance {
            session_id: app.state.session.id,
            task_id: TASK_ID.into(),
            invocation_id: QUESTION_BTW_INVOCATION.into(),
        }));
    } else {
        app.question_subagent = Some(TASK_ID.into());
    }
    let before = rendered_question(&mut app);

    question_btw_streaming(&mut app);

    let thread = app.btw.thread().unwrap();
    assert_eq!(thread.base_texts(), [TASK_BTW_REQUEST]);
    assert_eq!(
        thread.route(),
        (
            TASK_BTW_MODEL.to_owned(),
            Some(&CacheKey::task(None, TASK_ID))
        )
    );
    assert!(thread.pending().unwrap().ends_with(BTW_QUESTION));
    assert!(chat_notices(&app, 0).is_empty(), "main keeps no marker");
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(app.status, Status::Streaming);
}

#[test]
fn question_btw_missing_initialization_preserves_the_form() {
    let (mut app, answers) = question_btw_app();
    unready_btw_prompt(&mut app);
    let before = rendered_question(&mut app);
    assert!(app.update(Msg::Key(kb::ASK_BTW.to_key_event())).is_empty());

    assert!(!app.btw.is_open());
    assert!(app.btw.thread().is_none());
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(app.status, Status::Streaming);
}

#[test]
fn question_btw_owns_overlapping_wheel_and_mouse_and_outside_click_returns_to_the_form() {
    let (mut app, answers) = question_btw_app();
    app.question_form.open(
        vec![AskedQuestion {
            question: (0..PEER_MANAGER_QUESTION_LINES)
                .map(|index| format!("{index}: {QUESTION_TEXT}"))
                .collect::<Vec<_>>()
                .join("\n"),
            header: QUESTION_HEADER.into(),
            options: vec![QuestionOption {
                label: QUESTION_OPTION.into(),
                description: String::new(),
            }],
            multiple: false,
            ..Default::default()
        }],
        None,
    );
    app.update(Msg::Key(key(KeyCode::Down)));
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.update(Msg::Paste(QUESTION_ANSWER.into()));
    app.open_question_btw();
    app.update(Msg::Paste(BTW_QUESTION.into()));
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let (_, bottom, ..) = app.layout_geometry(TEST_AREA);
    let positions = || {
        (bottom.y..bottom.bottom()).flat_map(|row| {
            (bottom.x..bottom.right()).map(move |column| Position::new(column, row))
        })
    };
    let overlap = positions()
        .find(|position| app.btw.contains(*position) && app.question_form.contains(*position))
        .unwrap();
    let outside = positions()
        .find(|position| !app.btw.contains(*position) && app.question_form.contains(*position))
        .unwrap();
    let before = rendered_question(&mut app);
    assert!(before.contains(QUESTION_ANSWER));
    app.active_chat().enable_auto_scroll();

    for delta in [EDGE_SCROLL_LINES, -EDGE_SCROLL_LINES] {
        assert!(
            app.update(Msg::Scroll {
                column: overlap.x,
                row: overlap.y,
                delta,
            })
            .is_empty()
        );
        assert_eq!(rendered_question(&mut app), before);
        assert!(app.chats[0].auto_scroll());
    }
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(
            app.update(mouse_event(kind, overlap.x, overlap.y))
                .is_empty()
        );
    }
    assert!(app.btw.is_open());
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(
            app.update(mouse_event(kind, outside.x, outside.y))
                .is_empty()
        );
    }

    assert!(!app.btw.is_open());
    assert!(app.btw.is_clarifying());
    assert_eq!(rendered_question(&mut app), before);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(app.status, Status::Streaming);
    app.open_question_btw();
    assert_eq!(btw_input(&app), BTW_QUESTION);
}

#[test]
fn a_sweep_over_a_btw_answer_is_the_modals_to_copy() {
    let mut app = btw_ready_app();
    app.start_btw(BTW_QUESTION.into());
    let (column, row) = drawn_cell(&mut app, BTW_QUESTION);

    sweep_app(
        &mut app,
        (column, row),
        (column + BTW_QUESTION.width() as u16, row),
    );

    assert_selection_copied(&app);
    assert!(app.btw.is_open());
}

#[test_case(false; "escape")]
#[test_case(true; "ctrl_c")]
fn question_btw_completion_just_before_back_is_billed_once(interrupt: bool) {
    let (mut app, answers, script) = question_btw_scripted();
    question_btw_streaming(&mut app);
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_reply();

    app.update(Msg::Key(if interrupt {
        kb::QUIT.to_key_event()
    } else {
        key(KeyCode::Esc)
    }));
    let _ = app.tick();
    app.open_question_btw();
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    app.discard_question_btw();
    let _ = app.tick();

    assert_eq!(app.state.token_usage.input, QUESTION_BTW_INPUT_TOKENS);
    let billed = &app.state.session.usage_by_model()[&btw_billed_model()];
    assert_eq!(billed.input, QUESTION_BTW_INPUT_TOKENS);
    assert!(billed.cost.is_some());
    assert_eq!(app.state.cost, billed.cost);
    assert_eq!(app.chats[0].cost, billed.cost);
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
    assert!(app.question_form.is_open());
    assert_eq!(app.status, Status::Streaming);
}

#[test]
fn question_btw_completion_is_billed_to_the_retiring_session() {
    let (mut app, _, script) = question_btw_scripted();
    let old_session = app.state.session.id;
    question_btw_streaming(&mut app);
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_reply();
    let next = AppSession::new(&app.state.model.spec(), &app.state.session.cwd);
    app.apply_loaded_session(next, &test_model()).unwrap();
    let _ = app.tick();

    assert!(!app.question_form.is_open());
    assert!(!app.btw.is_clarifying());
    assert!(app.btw.thread().is_none());
    assert_eq!(app.state.token_usage.input, 0);
    assert_eq!(app.state.cost, None);
    let old = crate::load_app_session(old_session, &app.storage).unwrap();
    let billed = &old.usage_by_model()[&btw_billed_model()];
    assert_eq!(billed.input, QUESTION_BTW_INPUT_TOKENS);
    assert!(billed.cost.is_some());
}

/// A follow-up typed into the modal extends the same thread: the answered
/// question is filed, the new one is pending, and a fresh exchange opens.
#[test]
fn a_btw_follow_up_extends_the_thread_over_the_same_snapshot() {
    let (mut app, _script) = btw_awaiting_follow_up();

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_btw_follow_up_in_flight(&app);
}

/// Typing the next question while the answer is still coming used to be
/// silently ignored. It is held instead, and sent once the answer it follows
/// up has been filed, so the thread extends rather than restarting.
#[test]
fn a_btw_question_queued_mid_answer_is_sent_when_the_answer_lands() {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());

    for c in BTW_FOLLOW_UP.chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(btw_input(&app), "", "the question is held");
    assert_eq!(
        app.btw.thread().unwrap().exchange_count(),
        0,
        "nothing is filed while the first answer is still coming"
    );

    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();

    assert_btw_follow_up_in_flight(&app);
}

/// A click on the footer's send control takes the same route as Enter.
#[test]
fn a_btw_follow_up_is_sent_by_clicking_the_footer() {
    const SEND: usize = 0;
    let (mut app, _script) = btw_awaiting_follow_up();
    let _ = rendered(&mut app);
    let send = app.btw.window().unwrap().footer_hit(SEND);
    assert!(!send.is_empty());

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        send.x,
        send.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        send.x,
        send.y,
    ));

    assert_btw_follow_up_in_flight(&app);
}

#[test]
fn extract_command_returns_action() {
    let mut app = test_app();
    let actions = app.execute_command(
        ParsedCommand {
            name: "/extract".into(),
            args: String::new(),
        },
        0,
    );
    assert!(matches!(&actions[..], [Action::Extract]));
}

#[test]
fn extract_on_a_session_without_user_turns_flashes_instead_of_opening() {
    let mut app = test_app();
    let chat = crate::agent::ModelSlot {
        model: test_model(),
        provider: Arc::new(PendingProvider),
        home: None,
    };
    app.start_extract(caudra_providers::Timeouts::default(), &chat);
    assert!(!app.extract.is_open());
    assert_eq!(
        app.status_bar.flash_text().unwrap(),
        super::extract::NOTHING_TO_EXTRACT
    );
}

const EXTRACT_MODEL: &str = "extract-model";

const EXTRACT_SPEC: &str = "fast/extract-model";

const EXTRACT_LIST: &str = "- ship it on friday";

const EXTRACT_FAILED: &str = "the extractor is down";

const EXTRACT_COST: f64 = 0.05;

const EXTRACT_INPUT_TOKENS: u64 = 300;

const EXTRACT_OUTPUT_TOKENS: u64 = 60;

const EXTRACT_REQUESTS: u32 = 1;

const EXTRACT_STILL_RUNNING: &str = "the extraction must have stopped";

/// What an extraction that wrote `text` reports, in order.
fn extract_answer(text: &str, usage: TokenUsage, cost: Option<f64>) -> [AgentEvent; 3] {
    [
        AgentEvent::TextDelta { text: text.into() },
        AgentEvent::ModelUsage {
            usage,
            cost,
            billing: Billing::Api,
            provider: TEST_PROVIDER.into(),
            model: EXTRACT_MODEL.into(),
            purpose: LedgerPurpose::Extract,
            provider_account: Some(LEDGER_ACCOUNT.into()),
        },
        AgentEvent::Done {
            usage,
            num_turns: EXTRACT_REQUESTS,
            reason: DoneReason::EndTurn,
        },
    ]
}

fn extract_usage() -> TokenUsage {
    TokenUsage {
        input: EXTRACT_INPUT_TOKENS,
        output: EXTRACT_OUTPUT_TOKENS,
        ..Default::default()
    }
}

/// The text of every message the `/extract` window shows in `role`.
fn extract_texts(app: &App, role: DisplayRole) -> Vec<String> {
    let chat = app.extract.window().expect("the extract window").chat();
    (0..chat.message_count())
        .filter_map(|i| chat.message_at(i))
        .filter(|m| m.role == role)
        .map(|m| m.text.clone())
        .collect()
}

/// `y` hands the list to the clipboard and leaves the window open, so the
/// user can keep reading or copy again once more of it has streamed.
#[test]
fn extract_copy_keeps_the_window_open() {
    let mut app = test_app();
    let (tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    tx.send(AgentEvent::TextDelta {
        text: EXTRACT_LIST.into(),
    })
    .unwrap();
    assert_eq!(app.tick_extract(), Dirty::YES);
    assert_eq!(
        app.extract
            .window()
            .and_then(SideTranscript::text)
            .as_deref(),
        Some(EXTRACT_LIST),
        "what streamed so far is what a copy takes"
    );

    let actions = app.update(Msg::Key(key(KeyCode::Char('y'))));
    assert!(actions.is_empty());
    assert!(app.extract.is_open());
    assert!(
        app.status_bar.flash_text().is_some(),
        "the copy reports its outcome in the status bar"
    );
}

#[test]
fn extract_usage_settles_once_under_the_extract_purpose() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.chats[0].context_size = 1000;

    let (tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    for event in extract_answer(EXTRACT_LIST, extract_usage(), Some(EXTRACT_COST)) {
        tx.send(event).unwrap();
    }
    let _ = app.tick();
    let _ = app.tick();
    assert!(!app.extract.is_running(), "{EXTRACT_STILL_RUNNING}");
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    assert_eq!(app.state.token_usage.input, EXTRACT_INPUT_TOKENS);
    assert_eq!(app.state.cost, Some(EXTRACT_COST));
    assert_eq!(
        app.chats[0].context_size, 1000,
        "an extraction never enters history, so it must not move the context gauge"
    );
    drain_writer(app, writer);

    let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].purpose, LedgerPurpose::Extract.storage_name());
    assert_eq!(rows[0].provider_account, LEDGER_ACCOUNT);
    assert_eq!(rows[0].cost, EXTRACT_COST);
}

#[test]
fn the_extract_header_names_the_model_once_it_is_resolved() {
    let mut app = test_app();
    let (tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    let [waiting] = extract_texts(&app, DisplayRole::Notice).try_into().unwrap();
    assert!(!waiting.contains(EXTRACT_SPEC), "{waiting}");

    tx.send(AgentEvent::MessageStarted {
        id: MessageId::generate(),
        model: EXTRACT_SPEC.into(),
        thinking: None,
    })
    .unwrap();
    let _ = app.tick();

    let [named] = extract_texts(&app, DisplayRole::Notice).try_into().unwrap();
    assert!(
        named.contains(&format!(" with {EXTRACT_SPEC}")),
        "the header replaces itself once the model is known: {named}"
    );
}

#[test_case(key(KeyCode::Esc) ; "esc")]
#[test_case(key(KeyCode::Enter) ; "enter")]
#[test_case(ctrl(KeyCode::Char('c')) ; "ctrl_c_when_done")]
fn closing_the_extract_window_drops_its_request(close: KeyEvent) {
    let mut app = test_app();
    let (tx, cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    if close.modifiers.contains(KeyModifiers::CONTROL) {
        for event in extract_answer(EXTRACT_LIST, extract_usage(), None) {
            tx.send(event).unwrap();
        }
        let _ = app.tick();
    }

    app.update(Msg::Key(close));

    assert!(!app.extract.is_open());
    assert!(cancel.is_cancelled());
    assert!(
        tx.send(AgentEvent::TextDelta {
            text: EXTRACT_LIST.into()
        })
        .is_err(),
        "a closed window reads nothing more"
    );
}

/// A spend that landed before the window closed is still billed.
#[test]
fn closing_the_extract_window_bills_what_already_arrived() {
    let mut app = test_app();
    let (tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    for event in extract_answer(EXTRACT_LIST, extract_usage(), Some(EXTRACT_COST)) {
        tx.send(event).unwrap();
    }

    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.extract.is_open());
    assert_eq!(app.state.token_usage.input, EXTRACT_INPUT_TOKENS);
    assert_eq!(app.state.cost, Some(EXTRACT_COST));
}

#[test]
fn ctrl_c_stops_the_extraction_and_keeps_what_streamed() {
    let mut app = test_app();
    let (tx, cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    tx.send(AgentEvent::TextDelta {
        text: EXTRACT_LIST.into(),
    })
    .unwrap();
    let _ = app.tick();

    app.update(Msg::Key(ctrl(KeyCode::Char('c'))));

    assert!(cancel.is_cancelled());
    assert!(app.extract.is_open());
    assert!(!app.extract.is_running(), "{EXTRACT_STILL_RUNNING}");
    assert_eq!(
        app.extract
            .window()
            .and_then(SideTranscript::text)
            .as_deref(),
        Some(EXTRACT_LIST)
    );
}

#[test]
fn a_failed_extraction_says_why_in_the_window() {
    let mut app = test_app();
    let (tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    tx.send(AgentEvent::Error {
        message: EXTRACT_FAILED.into(),
    })
    .unwrap();
    let _ = app.tick();

    assert_eq!(extract_texts(&app, DisplayRole::Error), [EXTRACT_FAILED]);
    assert!(!app.extract.is_running(), "{EXTRACT_STILL_RUNNING}");
    assert!(app.extract.is_open());
}

const BTW_NOT_ASKED: &str = "Ask on the plan form must open /btw";

const PLAN_FORM_LOST: &str = "the plan form must stay up under /btw and after it";

const PLAN_FORM_REACHED: &str = "input meant for /btw must never reach the plan form under it";

/// `Implement plan`, the option drawn lowest and so furthest from the modal.
const LAST_PLAN_OPTION: usize = 2;

#[test_case(false ; "key")]
#[test_case(true  ; "click")]
fn plan_form_asks_btw_and_lands_back_on_the_form(click: bool) {
    let mut app = btw_plan_app();
    if click {
        rendered(&mut app);
        let ask = app.plan_form.footer_hit(PLAN_ASK_HINT);
        assert!(!ask.is_empty(), "{BTW_NOT_ASKED}");
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            assert!(app.update(mouse_event(kind, ask.x, ask.y)).is_empty());
        }
    } else {
        assert!(app.update(Msg::Key(kb::ASK_BTW.to_key_event())).is_empty());
    }
    assert!(app.btw.is_open(), "{BTW_NOT_ASKED}");
    assert!(app.plan_form.is_visible(), "{PLAN_FORM_LOST}");

    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.btw.is_open());
    assert!(app.plan_form.is_visible(), "{PLAN_FORM_LOST}");
    assert!(app.plan_form_takes_input(), "{PLAN_FORM_LOST}");
}

#[test_case(KeyCode::Enter ; "enter")]
#[test_case(KeyCode::Char(' ') ; "space")]
#[test_case(KeyCode::Up ; "up")]
#[test_case(KeyCode::Down ; "down")]
fn keys_under_btw_never_reach_the_plan_form(code: KeyCode) {
    let mut app = btw_plan_app();
    app.update(Msg::Key(key(KeyCode::Down)));
    app.update(Msg::Key(kb::ASK_BTW.to_key_event()));
    let selected = app.plan_form.selected();
    let parallel = app.plan_form.parallel();

    let actions = app.update(Msg::Key(key(code)));

    assert!(
        !actions.iter().any(|action| matches!(
            action,
            Action::ClearAndImplement(_) | Action::SendMessage(_) | Action::RequestNewSession
        )),
        "{PLAN_FORM_REACHED}"
    );
    assert_eq!(app.plan_form.selected(), selected, "{PLAN_FORM_REACHED}");
    assert_eq!(app.plan_form.parallel(), parallel, "{PLAN_FORM_REACHED}");
    assert_eq!(app.state.mode, Mode::Plan, "{PLAN_FORM_REACHED}");
    assert!(app.plan_form.is_visible(), "{PLAN_FORM_LOST}");
}

#[test]
fn the_pointer_under_btw_never_reaches_the_plan_form() {
    let mut app = btw_plan_app();
    rendered(&mut app);
    let last = app
        .plan_form
        .row_area(LAST_PLAN_OPTION)
        .expect(PLAN_FORM_LOST);
    app.update(Msg::Key(kb::ASK_BTW.to_key_event()));
    rendered(&mut app);

    app.update(mouse_event(MouseEventKind::Moved, last.x, last.y));

    assert_eq!(app.plan_form.selected(), 0, "{PLAN_FORM_REACHED}");
}

const SUMMARY_MESSAGE: &str = "Use SQLite: it ships in the binary.";

const SUGGESTED_FIRST: &str =
    "```json\n{\"answers\": [{\"question\": 1, \"pick\": [\"First\"]}]}\n```";

const SUGGESTED_OWN_WORDS: &str =
    "```json\n{\"answers\": [{\"question\": 1, \"custom\": \"typed answer\"}]}\n```";

const NOT_JSON: &str = "First, I think.";

const SUMMARY_NOT_OFFERED: &str = "a finished summary must be offered to use";

const SENT_SOMETHING: &str = "using a summary must never send or submit anything";

/// Clears what `btw_awaiting_follow_up` typed, so a chord reaches the window.
fn btw_answered() -> (App, BtwScript) {
    let (mut app, script) = btw_awaiting_follow_up();
    while !btw_input(&app).is_empty() {
        app.update(Msg::Key(key(KeyCode::Backspace)));
    }
    (app, script)
}

fn offered(app: &App) -> Option<BtwResult> {
    app.btw.window()?.result().cloned()
}

/// Presses the summary chord and answers the run it starts with `replies`.
fn summarize_with(app: &mut App, script: &BtwScript, replies: &[&str]) {
    assert!(
        app.update(Msg::Key(kb::BTW_SUMMARIZE.to_key_event()))
            .is_empty()
    );
    assert!(app.btw.is_running());
    for reply in replies {
        script.responses.send(btw_reply(reply)).unwrap();
    }
    app.await_btw_run();
}

#[test]
fn summarize_for_chat_puts_the_message_in_the_composer_unsent() {
    let (mut app, script) = btw_answered();
    app.input_box.set_input(COMPOSER_DRAFT.into());

    summarize_with(&mut app, &script, &[SUMMARY_MESSAGE]);

    assert_eq!(
        btw_questions(&app).last(),
        Some(&AsideAsk::summary().header)
    );
    assert_eq!(
        offered(&app),
        Some(BtwResult::Message(SUMMARY_MESSAGE.into())),
        "{SUMMARY_NOT_OFFERED}"
    );
    let actions = app.update(Msg::Key(kb::BTW_USE.to_key_event()));
    assert!(actions.is_empty(), "{SENT_SOMETHING}");
    assert!(!app.btw.is_open());
    assert_eq!(
        app.input_box.buffer.value(),
        format!("{COMPOSER_DRAFT}{DRAFT_SEPARATOR}{SUMMARY_MESSAGE}")
    );
}

#[test]
fn slash_summarize_in_btw_asks_what_the_chord_would() {
    let (mut app, _script) = btw_answered();

    type_into_btw(&mut app, ASIDE_SUMMARIZE);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.btw.is_running());
    assert_eq!(
        btw_questions(&app).last(),
        Some(&AsideAsk::summary().header)
    );
}

#[test]
fn slash_summarize_before_an_answer_keeps_the_line() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);

    type_into_btw(&mut app, ASIDE_SUMMARIZE);
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.btw.is_running());
    assert_eq!(app.status_bar.flash_text().unwrap(), NOTHING_TO_SUMMARIZE);
    assert_eq!(btw_input(&app), ASIDE_SUMMARIZE);
}

/// A `/btw` the plan form opened, which answered one question.
fn plan_btw_answered() -> (App, BtwScript) {
    let mut app = plan_app();
    let (ready, script) = btw_scripted_app();
    btw_ready_like(&mut app, ready);
    press_ask_btw(&mut app);
    assert!(app.plan_form.is_visible());
    type_into_btw(&mut app, BTW_QUESTION);
    app.update(Msg::Key(key(KeyCode::Enter)));
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    (app, script)
}

#[test]
fn refine_plan_hides_the_plan_form_and_fills_the_composer() {
    let (mut app, script) = plan_btw_answered();

    summarize_with(&mut app, &script, &[SUMMARY_MESSAGE]);

    assert_eq!(
        btw_questions(&app).last(),
        Some(&AsideAsk::refine_plan().header)
    );
    assert_eq!(
        offered(&app),
        Some(BtwResult::Plan(SUMMARY_MESSAGE.into())),
        "{SUMMARY_NOT_OFFERED}"
    );
    let actions = app.update(Msg::Key(kb::BTW_USE.to_key_event()));
    assert!(actions.is_empty(), "{SENT_SOMETHING}");
    assert!(!app.btw.is_open());
    assert!(!app.plan_form.is_visible());
    assert_eq!(app.input_box.buffer.value(), SUMMARY_MESSAGE);
}

#[test]
fn the_plan_thread_reopened_from_the_chat_summarizes_for_chat() {
    let (mut app, script) = plan_btw_answered();
    app.update(Msg::Key(key(KeyCode::Esc)));
    app.plan_form.hide();
    press_ask_btw(&mut app);

    summarize_with(&mut app, &script, &[SUMMARY_MESSAGE]);

    assert_eq!(
        btw_questions(&app).last(),
        Some(&AsideAsk::summary().header)
    );
    assert_eq!(
        offered(&app),
        Some(BtwResult::Message(SUMMARY_MESSAGE.into()))
    );
}

#[test_case(&[SUGGESTED_FIRST] ; "a_reply_that_matches")]
#[test_case(&[NOT_JSON, SUGGESTED_FIRST] ; "a_repaired_reply")]
fn suggest_an_answer_fills_the_form_unsubmitted(replies: &[&str]) {
    let (mut app, answers, script) = question_btw_scripted();
    press_ask_btw(&mut app);
    assert!(app.btw.is_clarifying());

    summarize_with(&mut app, &script, replies);

    assert_eq!(
        btw_questions(&app).last().map(String::as_str),
        Some(SUGGEST_HEADER)
    );
    let expected = Suggestion {
        answers: vec![SuggestedAnswer {
            question: 1,
            pick: vec![QUESTION_OPTION.into()],
            custom: None,
            why: None,
        }],
    };
    assert_eq!(
        offered(&app),
        Some(BtwResult::Suggestion(expected)),
        "{SUMMARY_NOT_OFFERED}"
    );
    let actions = app.update(Msg::Key(kb::BTW_USE.to_key_event()));
    assert!(actions.is_empty(), "{SENT_SOMETHING}");
    assert!(!app.btw.is_open());
    assert!(app.question_form.is_open());
    assert_eq!(
        app.question_form.answers(),
        [vec![QUESTION_OPTION.to_owned()]]
    );
    assert_eq!(
        answers.try_recv(),
        Err(TryRecvError::Empty),
        "{SENT_SOMETHING}"
    );
    assert_eq!(
        app.status_bar.flash_text().unwrap(),
        format!("{FILLED_PREFIX}{}{FILLED_SUFFIX}", counted(1, ANSWER_NOUN))
    );
}

#[test]
fn a_suggestion_that_never_matches_offers_nothing_to_apply() {
    let (mut app, _answers, script) = question_btw_scripted();
    press_ask_btw(&mut app);

    summarize_with(&mut app, &script, &[NOT_JSON, NOT_JSON]);

    assert_eq!(offered(&app), None);
    assert_eq!(app.status_bar.flash_text().unwrap(), NO_SUGGESTION);
}

#[test]
fn a_suggestion_the_form_already_holds_says_nothing_changed() {
    let (mut app, _answers, script) = question_btw_scripted();
    press_ask_btw(&mut app);
    summarize_with(&mut app, &script, &[SUGGESTED_FIRST]);
    app.question_form.apply_suggestion(&match offered(&app) {
        Some(BtwResult::Suggestion(suggestion)) => suggestion,
        other => panic!("{SUMMARY_NOT_OFFERED}: {other:?}"),
    });

    app.update(Msg::Key(kb::BTW_USE.to_key_event()));

    assert_eq!(app.status_bar.flash_text().unwrap(), NOTHING_FILLED);
}

#[test_case(SUGGESTED_FIRST, QUESTION_OPTION ; "an_offered_pick")]
#[test_case(SUGGESTED_OWN_WORDS, QUESTION_ANSWER ; "words_of_its_own")]
fn enter_after_using_a_suggestion_sends_it(reply: &str, sent: &str) {
    let (mut app, answers, script) = question_btw_scripted();
    press_ask_btw(&mut app);
    summarize_with(&mut app, &script, &[reply]);
    app.update(Msg::Key(kb::BTW_USE.to_key_event()));

    app.update(Msg::Key(key(KeyCode::Enter)));

    let submitted: Vec<Vec<String>> = serde_json::from_str(&answers.try_recv().unwrap()).unwrap();
    assert_eq!(submitted, vec![vec![sent.to_owned()]]);
}

#[test]
fn pane_status_extract_is_working() {
    let mut app = test_app();
    let (_tx, _cancel) = app.open_extract(EXTRACT_TURNS, EXTRACT_ANSWERS);
    assert_eq!(app.status, Status::Idle);
    assert_eq!(
        app.pane_status().state,
        PaneState::Working,
        "{PROGRAM_STATUS_AUTOMATIC}"
    );
}
