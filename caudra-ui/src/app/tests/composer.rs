use super::*;
use test_case::test_case;

const REJECTED_DRAFT_PREFIX: &str = "  review ";

const REJECTED_DRAFT_PASTE: &str = "pasted context\nsecond line";

const REJECTED_DRAFT_IMAGE: &str = "iVBORw0KGgo=";

const KEYBOARD_MULTILINE: &str = "one\ntwo\nthree\nfour";

const RELOCATION_DESTINATION: &str = "destination with spaces";

const RELOCATION_WRITE_VERSION: i64 = 7;

const RELOCATION_OTHER_OPEN_COUNT: usize = 2;

const RELOCATION_CONFIRM_TITLE: &str = "Confirm session relocation";

const RELOCATION_CONFIRM: &str = "Confirm relocation";

const RELOCATION_PROJECT_USAGE: &str = "Include historical project usage";

const MENTION_POPUP_CLOSED: &str = "typing @ over a matching path must open the popup";

const MENTION_UNRESOLVED: &str = "a completed path must resolve to a mention";

const MENTION_DROPPED_A_PASTE: &str =
    "completing a mention must splice a range, not replace the buffer";

const COMMIT_SHORT_ID: &str = "a1b2c3d";

const COMMIT_COMPLETION_PREFIX: &str = "landed in ";

const COMMIT_COMPLETION_SUFFIX: &str = " yesterday";

const COMMIT_UNRESOLVED: &str = "a completed hash must resolve to a commit";

const COMMIT_NOT_OPENED: &str = "clicking a commit must open the workbench on source control";

const COMMIT_WINDOW_STALE: &str = "a fresh read must replace the window, not be discarded";

const COMMIT_RELOAD_STALLED: &str = "the log read never landed";

const COMMIT_RELOAD_TIMEOUT: Duration = Duration::from_secs(10);

const RESUME_PARTIAL_TEXT: &str = "half an answer";

const TOOL_OUTPUT_LINE: &str = "hello from the subagent";

const FAST_CHIP: &str = "[fast]";

/// Wide enough that no chip has to abbreviate, so a footer assertion reads the
/// level rather than the ladder.
const FOOTER_WIDTH: u16 = 120;

const TASK_LEVEL_MISSING: &str = "a task footer must name the level that task runs at";

const TASK_FAST_MISSING: &str = "a task footer must report the task's own fast flag";

const MISSING_DIR: &str = "gone";

const WALK_TIMEOUT: Duration = Duration::from_secs(5);

const CONTEXTUAL_PROMPT: &str = "/contextual";

const TOOLSMITH_PROMPT: &str = "/toolsmith";

const BASELINE_EARLY: &str = "a swapped model must stay pending until a message carries it";

const BASELINE_UNSETTLED: &str = "a message must settle the model it carried";

#[test]
fn typing_and_submit() {
    let mut app = test_app();
    app.update(Msg::Key(key(KeyCode::Char('h'))));
    app.update(Msg::Key(key(KeyCode::Char('i'))));

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(matches!(&actions[0], Action::SendMessage(s) if s.message == "hi"));
    assert_eq!(app.status, Status::Streaming);
    // Regression check: the bubble has to be on screen the same frame we
    // submit, otherwise it briefly sits one row too high before snapping down.
    assert_eq!(
        app.main_chat().last_message_role(),
        Some(&DisplayRole::User),
    );
    assert_eq!(app.main_chat().last_message_text(), "hi");
}

#[test_case(with_text as fn(&mut App)  ; "clears_text")]
#[test_case(with_image as fn(&mut App) ; "clears_image")]
fn ctrl_c_clears_nonempty_input(setup: fn(&mut App)) {
    let mut app = test_app();
    setup(&mut app);
    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert!(actions.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.input_box.is_empty());
}

#[test]
fn ctrl_c_quits_when_input_empty() {
    let mut app = test_app();
    app.status = Status::Idle;
    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert_eq!(app.exit_request, ExitRequest::Success);
    assert!(matches!(actions.as_slice(), [Action::ManualExit]));
}

#[test]
fn ctrl_d_exits_on_second_press_within_timeout() {
    let mut app = test_app();

    let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));
    assert!(actions.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_some());
    assert_eq!(app.status_bar.flash_text(), Some(FLASH_EXIT));

    let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));
    assert_eq!(app.exit_request, ExitRequest::Success);
    assert!(matches!(actions.as_slice(), [Action::ManualExit]));
}

#[test]
fn expired_ctrl_d_press_rearms_exit() {
    let mut app = test_app();
    app.last_exit = Some(Instant::now().checked_sub(Duration::from_secs(10)).unwrap());

    let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));

    assert!(actions.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_some());
    assert_eq!(app.status_bar.flash_text(), Some(FLASH_EXIT));
}

#[test]
fn another_key_interrupts_ctrl_d_sequence() {
    let mut app = test_app();
    app.update(Msg::Key(kb::EXIT.to_key_event()));

    app.update(Msg::Key(key(KeyCode::Left)));
    assert!(app.last_exit.is_none());

    let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));
    assert!(actions.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_some());
}

#[test_case(with_text as fn(&mut App)  ; "text")]
#[test_case(with_image as fn(&mut App) ; "image")]
fn ctrl_d_does_not_arm_with_nonempty_input(setup: fn(&mut App)) {
    let mut app = test_app();
    setup(&mut app);

    let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));

    assert!(actions.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_none());
    assert!(!app.input_box.is_empty());
}

#[test]
fn ctrl_d_does_not_arm_while_streaming() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    for _ in 0..2 {
        assert!(app.update(Msg::Key(kb::EXIT.to_key_event())).is_empty());
    }

    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_none());
}

#[test_case(true, true; "exact_startup")]
#[test_case(false, true; "incomplete_startup")]
#[test_case(true, false; "exact_session_switch")]
#[test_case(false, false; "incomplete_session_switch")]
fn activity_survives_checkpoint_save_and_resume(complete: bool, startup: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(ACTIVITY_PROMPT.into()),
    );
    app.run_id = 1;
    app.state.session_mut().meta.turns = 97;
    app.state
        .session_mut()
        .meta
        .activity
        .as_mut()
        .unwrap()
        .complete = complete;
    let group_id = MessageId::generate();
    app.update(agent_msg(AgentEvent::UserExchangeAdmitted { group_id }));
    app.update(agent_msg(turn_complete(
        TokenUsage::default(),
        MAIN_MODEL,
        None,
    )));
    app.update(subagent_msg(
        turn_complete(TokenUsage::default(), MAIN_MODEL, None),
        ACTIVITY_TASK,
        None,
    ));
    let expected = app.state.session.meta.activity.clone();

    let (writer, mut app) = reopen(app, writer, &dir, startup);

    assert_eq!(app.state.session.meta.activity, expected);
    assert_eq!(app.state.session.meta.turns, 97);
    app.update(agent_msg(AgentEvent::UserExchangeAdmitted { group_id }));
    app.update(agent_msg(AgentEvent::UserExchangeAdmitted {
        group_id: MessageId::generate(),
    }));
    app.update(agent_msg(turn_complete(
        TokenUsage::default(),
        MAIN_MODEL,
        None,
    )));
    let activity = app.state.session.meta.activity.as_ref().unwrap();
    assert_eq!(activity.user_exchanges, 2);
    assert_eq!(activity.main_model_turns, 2);
    assert_eq!(activity.subagent_model_turns, 1);
    assert_eq!(activity.complete, complete);
    drain_writer(app, writer);
}

#[test]
fn altgr_chars_not_swallowed_by_ctrl_handler() {
    let mut app = test_app();
    let altgr_backslash = KeyEvent {
        code: KeyCode::Char('\\'),
        modifiers: KeyModifiers::CONTROL | KeyModifiers::ALT,
        kind: crossterm::event::KeyEventKind::Press,
        state: crossterm::event::KeyEventState::NONE,
    };
    app.update(Msg::Key(key(KeyCode::Char('h'))));
    app.update(Msg::Key(key(KeyCode::Char('i'))));
    app.update(Msg::Key(altgr_backslash));
    assert_eq!(app.input_box.buffer.value(), "hi\\");
}

#[test]
fn switching_tasks_closes_paste_editor() {
    let mut app = app_with_subagent();
    app.update(Msg::Paste("a\nb\nc".into()));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.paste_editor.is_open());

    app.active_chat = 1;
    app.update(Msg::Paste("new task text".into()));
    assert!(!app.paste_editor.is_open());
    assert_eq!(app.input_box.buffer.expanded_text(), "a\nb\nc ");
}

#[test]
fn hidden_paste_cannot_trigger_exit() {
    let mut app = test_app();
    app.update(Msg::Paste("exit\n\n".into()));

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(matches!(actions.as_slice(), [Action::SendMessage(_)]));
    assert_eq!(app.exit_request, ExitRequest::None);
}

#[test]
fn the_steer_chord_steers_the_active_run() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    app.input_box.set_input("guide this run".into());

    let actions = press_chord(&mut app, chord::STEER_PROMPT);

    assert!(actions.is_empty());
    assert_eq!(
        app.queue.pending_prompts(),
        [shared_queue::PendingPrompt {
            mode: Some(StoredMode::Plan),
            text: "guide this run".into(),
            images: Vec::new(),
            paste_ranges: Vec::new(),
            admission: caudra_agent::PromptAdmission::Steer,
            controller: None,
        }]
    );
    assert!(rendered(&mut app).contains("Guide"));
    assert!(!rendered(&mut app).contains("Mode:"));
}

#[test]
fn the_steer_chord_is_no_chord_when_nothing_runs() {
    let mut app = test_app();
    app.input_box.set_input(ADMISSION_WHILE_TASKS_RUN.into());

    let actions = press_chord(&mut app, chord::STEER_PROMPT);

    assert!(actions.is_empty());
    assert!(app.queue.is_empty());
    assert!(
        app.status_bar
            .flash_text()
            .is_some_and(|text| text.contains(FLASH_NO_CHORD))
    );
}

#[test_case(PromptAdmission::Queue; "queue")]
#[test_case(PromptAdmission::Steer; "guide")]
#[test_case(PromptAdmission::Interrupt; "replacement")]
fn rejected_submission_preserves_rich_draft(admission: PromptAdmission) {
    let mut app = streaming_app_without_queue();
    app.input_box.buffer.insert_text(REJECTED_DRAFT_PREFIX);
    app.input_box.buffer.insert_paste(REJECTED_DRAFT_PASTE);
    let image = ImageSource::new(ImageMediaType::Png, Arc::from(REJECTED_DRAFT_IMAGE));
    app.input_box.attach_image(image.clone());
    let draft = app.input_box.draft();
    let display = app.input_box.buffer.display_text();
    let submission = app.input_box.take_submission().unwrap();

    assert!(
        app.handle_submit_with_admission(submission, admission)
            .is_empty()
    );

    assert_eq!(app.status_bar.flash_text(), Some(queue::NO_QUEUE_ERR));
    assert_eq!(app.input_box.draft(), draft);
    assert_eq!(app.input_box.buffer.display_text(), display);
    assert_eq!(app.input_box.pending_images(), [image]);
}

const WRITTEN_PROMPT: &str = "Fix the login bug ";

const DRAFT_LOST: &str = "Tab completion must keep the prompt written after the command";

const COMPLETION_NOT_UNDONE: &str = "one Ctrl+Z must take a completion back";

const CLEAR_NOT_UNDONE: &str = "Ctrl+Z must bring back a draft Ctrl+C cleared";

#[test]
fn tab_completion_keeps_the_prompt_after_the_command() {
    let mut app = test_app();
    app.input_box.set_input(WRITTEN_PROMPT.into());
    app.input_box.move_to_end();
    app.input_box.handle_paste("a\nb\nc");
    app.input_box.buffer.set_cursor(0, 0);
    for character in "/goal".chars() {
        app.update(Msg::Key(key(KeyCode::Char(character))));
    }
    assert!(app.command_palette.is_active());

    app.update(Msg::Key(key(KeyCode::Tab)));
    assert_eq!(
        app.input_box.buffer.value(),
        format!("/goal {WRITTEN_PROMPT}a\nb\nc "),
        "{DRAFT_LOST}"
    );
    assert!(app.input_box.has_pastes(), "{DRAFT_LOST}");
    assert_eq!(app.input_box.buffer.cursor_offset(), "/goal ".len());

    app.update(Msg::Key(ctrl(KeyCode::Char('z'))));
    assert_eq!(
        app.input_box.buffer.value(),
        format!("/goal{WRITTEN_PROMPT}a\nb\nc "),
        "{COMPLETION_NOT_UNDONE}"
    );
    assert!(app.input_box.has_pastes(), "{COMPLETION_NOT_UNDONE}");
}

#[test]
fn ctrl_c_clears_a_draft_undoably() {
    let mut app = test_app();
    app.input_box.set_input(WRITTEN_PROMPT.into());
    app.input_box.move_to_end();

    app.update(Msg::Key(ctrl(KeyCode::Char('c'))));
    assert!(app.input_box.is_empty());
    app.update(Msg::Key(ctrl(KeyCode::Char('z'))));

    assert_eq!(
        app.input_box.buffer.value(),
        WRITTEN_PROMPT,
        "{CLEAR_NOT_UNDONE}"
    );
}

#[test]
fn enter_executes_new_command() {
    let mut app = test_app();
    type_slash(&mut app);
    app.update(Msg::Key(key(KeyCode::Char('n'))));
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(matches!(&actions[0], Action::RequestNewSession));
    assert!(!app.command_palette.is_active());
}

#[test]
fn palette_tab_cycles_until_enter_keeps_the_row() {
    let mut app = test_app();
    type_slash(&mut app);
    app.update(Msg::Key(key(KeyCode::Char('s'))));
    let thinking = app.state.thinking.clone();
    app.update(Msg::Key(key(KeyCode::Tab)));
    let first = app.input_box.buffer.value();
    app.update(Msg::Key(key(KeyCode::Tab)));
    assert_ne!(app.input_box.buffer.value(), first);

    app.update(Msg::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    assert_eq!(
        (app.input_box.buffer.value(), &app.state.thinking),
        (first.clone(), &thinking)
    );

    app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(app.input_box.buffer.value(), first);
    assert!(!app.command_palette.is_cycling());
}

const THINKING_OFF: &str = "off";

const THINKING_MOVED: &str = "opening the picker must not change the setting on its own";

#[test_case("src/main.rs", "@src/main.rs"; "plain_path")]
#[test_case("docs/my notes.md", "@\"docs/my notes.md\""; "path_with_spaces")]
fn file_picker_inserts_a_mention(path: &str, expected: &str) {
    let mut app = test_app();

    app.handle_file_picker_action(FilePickerModalAction::Select(path.into()));

    assert_eq!(app.input_box.buffer.value(), expected);
}

#[test]
fn pasted_image_steers_the_focused_task() {
    const STEER: &str = "look at this";
    let (mut app, steer_tx, _steer_rx) = focused_task_composer();
    app.subagent_input_box
        .attach_image(ImageSource::new(ImageMediaType::Png, Arc::from("aGVsbG8=")));
    app.subagent_input_box.set_input(STEER.into());

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(steer_tx.entries()[0].text, STEER);
    assert!(app.subagent_input_box.is_empty());
}

#[test]
fn compact_command_sets_streaming() {
    let mut app = test_app();
    let actions = app.execute_command(cmd("/compact"), 0);
    assert!(matches!(&actions[0], Action::Compact));
    assert_eq!(app.status, Status::Streaming);
}

/// A resume must reach the agent carrying nothing but its flag: no bubble,
/// no text, so the model sees only the history it was already working from.
#[test]
fn continue_command_starts_a_run_with_no_message() {
    let mut app = test_app();
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::history_items(&[
            Message::user(RESUME_PROMPT_TEXT.into()),
            assistant_message(RESUME_PARTIAL_TEXT),
        ]),
    ))));
    let before = app.main_chat().message_count();

    let actions = app.execute_command(cmd("/continue"), 0);

    let [Action::SendMessage(input)] = actions.as_slice() else {
        panic!("continue must start a run");
    };
    assert!(input.message.is_empty());
    assert!(input.resume);
    assert_eq!(app.main_chat().message_count(), before);
}

#[test]
fn cancel_clears_pending_input() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.pending_input = PendingInput::AuthRetry {
        waiters: HashMap::from([(None, AUTH_REQUEST.into())]),
    };
    cancel_app(&mut app);
    assert_eq!(app.pending_input, PendingInput::None);
}

const TRANSCRIPT_STILL: &str = "the draft claimed the key, so the transcript stayed put";

const DRAFT_OVERFLOWS: &str = "the draft has to outgrow the composer for the page keys to matter";

const DRAFT_PAGED: &str = "the page key moved the draft";

/// Taller than any composer the test terminal can give a draft.
const TALL_DRAFT_LINES: usize = 20;

const QUESTION_COMPOSER_DRAFT: &str = "half a thought";

#[test_case("" ; "into_an_empty_composer")]
#[test_case(QUESTION_COMPOSER_DRAFT ; "after_the_draft")]
fn ctrl_c_moves_the_note_to_the_composer(draft: &str) {
    let (mut app, replies) = noted_question_app();
    app.input_box.set_input(draft.into());

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));

    assert!(matches!(
        actions.as_slice(),
        [Action::CancelAgent { run_id: 1 }]
    ));
    assert!(replies.try_recv().is_err(), "a cancel sends nothing back");
    let expected = match draft.is_empty() {
        true => QUESTION_NOTE_TEXT.to_owned(),
        false => format!("{draft}{NOTE_DRAFT_SEPARATOR}{QUESTION_NOTE_TEXT}"),
    };
    assert_eq!(app.input_box.buffer.value(), expected);
}

/// The round trip the whole design rests on: one page press hands the keys
/// over, and one keystroke of typing hands them back.
#[test]
fn paging_hands_the_navigation_keys_over_and_typing_takes_them_back() {
    let mut app = main_chat_app();
    fill_transcript(&mut app);
    for c in "abc".chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
    app.active_chat().enable_auto_scroll();

    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    assert_eq!(app.key_focus, KeyFocus::Transcript, "{FOCUS_TAKEN}");
    assert!(!app.chats[0].auto_scroll());

    app.update(Msg::Key(kb::DOC_TOP.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), 0);
    assert_eq!(
        app.input_box.buffer.value(),
        "abc",
        "the draft is untouched"
    );

    app.update(Msg::Key(key(KeyCode::Char('!'))));
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");
    app.update(Msg::Key(key(KeyCode::Home)));
    app.update(Msg::Key(key(KeyCode::Char('?'))));
    assert_eq!(app.input_box.buffer.value(), "?abc!");
}

/// A draft taller than the composer keeps the page keys for itself, so the
/// only text you cannot see is never the text you cannot reach.
#[test]
fn a_draft_that_overflows_pages_itself_and_keeps_the_focus() {
    let mut app = main_chat_app();
    fill_transcript(&mut app);
    for _ in 0..TALL_DRAFT_LINES {
        app.update(Msg::Key(key(KeyCode::Char('x'))));
        app.update(Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)));
    }
    let _ = rendered(&mut app);
    app.active_chat().enable_auto_scroll();
    let before = app.active_chat().scroll_top();
    let draft_scroll = app.input_box.scroll_y();
    assert!(draft_scroll > 0, "{DRAFT_OVERFLOWS}");

    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");
    assert_eq!(app.active_chat().scroll_top(), before, "{TRANSCRIPT_STILL}");
    assert!(app.input_box.scroll_y() < draft_scroll, "{DRAFT_PAGED}");
}

/// Esc backs out of reading without arming the rewind it would otherwise flash.
#[test]
fn esc_returns_the_navigation_keys_to_the_composer() {
    let mut app = main_chat_app();
    fill_transcript(&mut app);
    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    assert_eq!(app.key_focus, KeyFocus::Transcript, "{FOCUS_TAKEN}");

    app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");
    assert!(app.last_esc.is_none(), "the rewind must stay unarmed");
}

/// A server named `pstack` keeps its prompts reachable beside the bundled `/pstack:` commands.
#[test]
fn an_mcp_prompt_wins_over_a_builtin_command_of_the_same_name() {
    let (_temp, _, _, mut app) = tempdir_app();
    let builtin = caudra_agent::pstack::commands(true);
    let shadowed = builtin[0].display_name();
    app.command_palette = CommandPalette::new(
        Arc::from(builtin),
        McpSnapshotReader::from_snapshot(McpSnapshot {
            infos: Vec::new(),
            prompts: vec![McpPromptInfo {
                display_name: shadowed.trim_start_matches('/').into(),
                qualified_name: MCP_PROMPT_QUALIFIED_NAME.into(),
                description: MCP_PROMPT_DESCRIPTION.into(),
                completions: false,
                arguments: Vec::new(),
            }],
            resources: Vec::new(),
            pids: Vec::new(),
            generation: 0,
        }),
        LuaCommandReader::empty(),
        FeatureFlags::all(),
    );

    let actions = app.execute_command(cmd(&shadowed), 0);

    assert!(sent_input(&actions).prompt.is_some());
}

#[test]
fn double_esc_cancels_flushes_and_fails_tools() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let _receiver = attach_processing_queue(&mut app);
    app.update(agent_msg(AgentEvent::TextDelta {
        text: "partial".into(),
    }));
    app.update(agent_msg(AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: "t1".into(),
        effect: ToolEffect::Unknown,
        tool: "bash".into(),
        summary: "running".into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
        early: false,
    }))));

    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(actions.is_empty());

    app.last_esc = Some(Instant::now());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(matches!(&actions[0], Action::CancelAgent { .. }));
    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.cancelling_run, Some(1));
    assert_eq!(app.chats[0].in_progress_count(), 0);
}

#[test]
fn double_esc_idle_opens_rewind_picker() {
    let mut app = test_app();
    type_and_submit(&mut app, "hello");
    app.status = Status::Idle;
    app.run_id = 1;
    crate::push_history_message(app.state.session_mut(), Message::user("hello".into()));

    app.last_esc = Some(Instant::now());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(app.rewind_picker.is_open());
}

#[test]
fn double_esc_idle_no_user_turns_flashes_error() {
    let mut app = test_app();
    app.last_esc = Some(Instant::now());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.rewind_picker.is_open());
}

#[test]
fn ctrl_c_while_streaming_cancels_instead_of_quitting() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let _receiver = attach_processing_queue(&mut app);

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert!(matches!(&actions[0], Action::CancelAgent { .. }));
    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.cancelling_run, Some(1));
    assert_ne!(app.exit_request, ExitRequest::Success);
}

/// Tool output streams into a subagent's chat while the parent chat is the one
/// on screen. Draining only the active chat would lose it, and the task picker
/// and a later switch would show nothing.
#[test]
fn tick_drains_live_bufs_of_background_chats() {
    let mut app = test_app();
    app.run_id = 1;
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(subagent_msg(tool_start(SUB_TOOL_ID, "bash"), TASK_ID, None));
    let buf = Arc::new(caudra_agent::SharedBuf::new());
    app.update(subagent_msg(
        AgentEvent::LiveToolBuf {
            id: SUB_TOOL_ID.into(),
            body: Arc::clone(&buf),
        },
        TASK_ID,
        None,
    ));
    assert_eq!(app.active_chat, 0, "the subagent's chat is the hidden one");

    assert_owes_one_frame(&mut app, || {
        buf.append(caudra_agent::SnapshotLine::plain(TOOL_OUTPUT_LINE.into()));
    });
}

const UPDATE_PROMPT_COMMAND: &str = "/update";

#[test_case(true; "with_a_banner")]
#[test_case(false; "without_one")]
fn the_update_command_asks_only_with_a_release(announce: bool) {
    let mut app = if announce {
        announced(app_without_splash).0
    } else {
        app_without_splash()
    };
    let asked = app
        .execute_command(cmd(UPDATE_PROMPT_COMMAND), 0)
        .iter()
        .any(|action| matches!(action, Action::OpenUpdatePrompt));
    assert_eq!(asked, announce, "{UPDATE_NOT_ASKED}");
    if !announce {
        assert_eq!(app.status_bar.flash_text(), Some(NO_UPDATE_AVAILABLE_MSG));
    }
}

const WRONG_HINT: &str = "another hint took the composer's top row";

/// The hint only reaches the composer's top row once nothing louder wants it,
/// so every chord-hint test renders first and aims at where the frame put it.
fn chord_hint(app: &mut App, target: ChordHint) -> Rect {
    app.status = Status::Idle;
    let _ = rendered(app);
    let hit = app.chord_hint_hit.expect(HINT_MISSING);
    assert_eq!(hit.target, target, "{WRONG_HINT}");
    assert!(hit.area.width > 0, "{HINT_MISSING}");
    hit.area
}

#[test]
fn clicking_the_task_hint_opens_the_task_picker() {
    let mut app = app_with_finished_subagent();
    let hit = chord_hint(&mut app, ChordHint::Tasks);

    assert!(click_at(&mut app, hit).is_empty());

    assert!(app.task_picker.is_open());
}

#[test]
fn releasing_off_the_task_hint_leaves_the_picker_shut() {
    let mut app = app_with_finished_subagent();
    let hit = chord_hint(&mut app, ChordHint::Tasks);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.x,
        hit.y,
    ));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 0, 0));

    assert!(!app.task_picker.is_open());
}

#[test]
fn clicking_the_todo_hint_opens_the_panel() {
    let mut app = app_with_todos();
    let hit = chord_hint(&mut app, ChordHint::PlanOrTodo);

    assert!(click_at(&mut app, hit).is_empty());

    assert!(app.todo_panel.is_visible());
}

#[test]
fn releasing_off_the_todo_hint_leaves_the_panel_closed() {
    let mut app = app_with_todos();
    let hit = chord_hint(&mut app, ChordHint::PlanOrTodo);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.x,
        hit.y,
    ));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 0, 0));

    assert!(!app.todo_panel.is_visible());
}

/// A dismissed plan is reachable from the same row the todo count uses, and a
/// click on it means what the chord means.
#[test]
fn clicking_the_plan_hint_reopens_the_dismissed_form() {
    let mut app = plan_app();
    app.plan_form.hide();
    let hit = chord_hint(&mut app, ChordHint::PlanOrTodo);

    assert!(click_at(&mut app, hit).is_empty());

    assert!(app.plan_form.is_visible());
}

#[test_case(ChordHint::Tasks, app_with_finished_subagent ; "tasks")]
#[test_case(ChordHint::PlanOrTodo, app_with_todos ; "todos")]
fn chord_hint_hover_excludes_the_padding_around_it(target: ChordHint, build: fn() -> App) {
    let mut app = build();
    let hit = chord_hint(&mut app, target);

    app.update(mouse_event(MouseEventKind::Moved, hit.x, hit.y));
    assert_eq!(app.chord_hint_hover, Some(target));

    app.update(mouse_event(
        MouseEventKind::Moved,
        hit.x.saturating_sub(1),
        hit.y,
    ));
    assert_eq!(app.chord_hint_hover, None);

    app.update(mouse_event(MouseEventKind::Moved, hit.right(), hit.y));
    assert_eq!(app.chord_hint_hover, None);
}

/// Streaming hands the same row to the admission controls, so the stale hit
/// has to go with the hint that no longer renders.
#[test]
fn the_chord_hint_stops_taking_clicks_once_streaming_takes_the_row() {
    let mut app = app_with_finished_subagent();
    let _ = chord_hint(&mut app, ChordHint::Tasks);

    app.status = Status::Streaming;
    let _ = rendered(&mut app);

    assert!(app.chord_hint_hit.is_none());
}

/// The row holds one control at a time, so a press taken against one hint can
/// never press the chord of whichever hint replaced it before the release.
#[test]
fn a_press_never_fires_the_hint_that_replaced_the_one_it_landed_on() {
    const FIRED_ANYWAY: &str = "a press outlived the hint it was taken against";
    let mut app = app_with_finished_subagent();
    let pressed = chord_hint(&mut app, ChordHint::Tasks);
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        pressed.x,
        pressed.y,
    ));

    app.todo_panel.set_items(vec![TodoItem {
        content: "take the row".into(),
        status: TodoStatus::Pending,
        priority: TodoPriority::default(),
    }]);
    let hit = chord_hint(&mut app, ChordHint::PlanOrTodo);
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.x,
        hit.y,
    ));

    assert!(!app.task_picker.is_open(), "{FIRED_ANYWAY}");
    assert!(!app.todo_panel.is_visible(), "{FIRED_ANYWAY}");
}

/// A task resolves its level against its own model, and a profile can override
/// it, so a task footer names what that task carries rather than what the
/// session asked for.
#[test]
fn a_subagent_footer_names_the_level_its_own_task_runs_at() {
    let mut app = task_app_at_level();
    let main = thinking_chip(&mut app);
    assert!(main.contains(THINKING_OFF), "{main}");
    assert!(!rendered_wide(&mut app, FOOTER_WIDTH).contains(FAST_CHIP));

    app.focus_task(TASK_ID).unwrap();
    let footer = rendered_wide(&mut app, FOOTER_WIDTH);

    assert!(
        footer.contains(&format!("[{TASK_THINKING}]")),
        "{TASK_LEVEL_MISSING}: {footer}"
    );
    assert!(footer.contains(FAST_CHIP), "{TASK_FAST_MISSING}: {footer}");
}

#[test]
fn clicking_status_thinking_opens_the_picker_on_the_visible_off_state() {
    let mut app = test_app();
    let chip = thinking_chip(&mut app);
    assert!(chip.contains(THINKING_OFF), "{chip}");

    assert!(click_status(&mut app, StatusBarHitTarget::Thinking).is_empty());

    assert!(app.thinking_picker.is_open(), "{THINKING_PICKER_SHUT}");
    assert_eq!(app.thinking_picker.selected_label(), Some(THINKING_OFF));
    assert_eq!(app.state.thinking, ThinkingConfig::Off, "{THINKING_MOVED}");
}

#[test]
fn bash_status_has_no_mode_toggle() {
    let mut app = test_app();
    app.input_box.set_input("! ls".into());
    let _ = rendered(&mut app);

    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::Mode)
    );
}

#[test]
fn cached_mode_hit_revalidates_bash_state() {
    let mut app = test_app();
    let hit = status_hit(&mut app, StatusBarHitTarget::Mode);
    app.input_box.set_input("! ls".into());

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ));

    assert_eq!(app.state.mode, Mode::Plan);
}

/// When the picker gives up on a directory it cannot list, the flash is the
/// only trace the user gets. Forwarding it moved from `view` into `tick`, and
/// dropping that hop closes the picker with no explanation at all. The loop
/// ends the moment the walker thread answers; the deadline only turns a
/// missing hop into a failure instead of a hang.
#[test]
fn tick_forwards_the_file_picker_flash_to_the_status_bar() {
    let tmp = TempDir::new().unwrap();
    let mut app = test_app();
    app.file_picker
        .open(&tmp.path().join(MISSING_DIR).to_string_lossy());

    let deadline = Instant::now() + WALK_TIMEOUT;
    while app.status_bar.flash_text().is_none() {
        assert!(Instant::now() < deadline, "the picker never flashed");
        let _ = app.tick();
        std::thread::yield_now();
    }

    assert_eq!(app.status_bar.flash_text(), Some(UNREADABLE_DIR_MSG));
    assert!(!app.file_picker.is_open());
}

#[test]
fn context_command_is_discoverable_with_an_argument() {
    let mut app = test_app();
    let command = app
        .command_palette
        .rows(false)
        .into_iter()
        .find(|row| row.name == CONTEXT_COMMAND)
        .unwrap();

    assert!(command.takes_args());
}

#[test]
fn submit_exit_quits() {
    let mut app = test_app();
    let actions = app.handle_submit(Submission::from_text("exit".into()));
    assert_eq!(app.exit_request, ExitRequest::Success);
    assert!(matches!(actions.as_slice(), [Action::ManualExit]));
}

#[test]
fn checkpoint_persists_queued_submission_images_and_paste_ranges() {
    const QUEUED_TEXT: &str = "pasted prompt";

    let (_tmp, dir, writer, mut app) = tempdir_app();
    let (queue, _receiver) = shared_queue::queue();
    app.queue.set_shared(queue);
    app.status = Status::Streaming;
    app.run_id = 1;
    let draft_text = format!("  {QUEUED_TEXT}  ");
    let image = ImageSource::new(ImageMediaType::Png, Arc::from("aW1hZ2U="));

    let actions = app.handle_submit_with_admission(
        Submission {
            text: QUEUED_TEXT.into(),
            images: vec![image],
            mentions: Vec::new(),
            commits: Vec::new(),
            draft: InputDraft {
                text: draft_text.clone(),
                paste_ranges: std::iter::once(0..draft_text.len()).collect(),
            },
        },
        caudra_agent::PromptAdmission::Steer,
    );
    app.checkpoint_now();

    assert!(actions.is_empty());
    let id = app.state.session.id;
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    assert_eq!(
        saved.meta.queued_messages,
        [StoredQueuedPrompt {
            mode: Some(StoredMode::Plan),
            text: QUEUED_TEXT.into(),
            images: vec![StoredImage::Base64 {
                media_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
            }],
            paste_ranges: vec![StoredPasteRange {
                start: 0,
                end: QUEUED_TEXT.len(),
            }],
        }]
    );
    assert_eq!(
        saved.meta.queued_message_admissions,
        [StoredPromptAdmission::Steer]
    );
}

#[test_case(PermissionMode::Ask; "ask")]
#[test_case(PermissionMode::Auto; "auto")]
#[test_case(PermissionMode::Yolo; "yolo")]
fn auto_command_toggles_only_ask_and_auto(initial: PermissionMode) {
    let mut app = test_app();
    app.permissions.set_session_mode(Some(initial.clone()));
    app.run_cmdline("auto", 0).unwrap();
    let enabled = initial != PermissionMode::Auto;
    let expected = if enabled {
        PermissionMode::Auto
    } else {
        PermissionMode::Ask
    };
    assert_eq!(app.permissions.mode(), expected);
    assert_eq!(
        app.status_bar.flash_text(),
        Some(if enabled { AUTO_ON_MSG } else { AUTO_OFF_MSG })
    );
    app.checkpoint();
    assert_eq!(app.state.session.meta.permission_mode, Some(expected));
}

#[test_case(false; "ask")]
#[test_case(true; "auto")]
fn yolo_command_still_requires_explicit_opt_in(auto: bool) {
    let mut app = test_app();
    if auto {
        app.execute_command(cmd("/auto"), 0);
    }
    app.execute_command(cmd("/yolo"), 0);
    assert_eq!(app.permissions.mode(), PermissionMode::Yolo);
    assert_eq!(app.status_bar.flash_text(), Some(YOLO_ON_MSG));
    app.execute_command(cmd("/yolo"), 0);
    assert_eq!(app.permissions.mode(), PermissionMode::Ask);
    assert_eq!(app.status_bar.flash_text(), Some(YOLO_OFF_MSG));
}

#[test]
fn cd_command_behavior() {
    let mut app = test_app();
    let original_cwd = app.state.session.cwd.clone();
    let actions = app.execute_command(
        ParsedCommand {
            name: "/cd".into(),
            args: "/tmp".into(),
        },
        0,
    );
    let [Action::ChangeWorkingDirectory(resolved)] = actions.as_slice() else {
        panic!("expected process-wide cwd action");
    };
    assert_eq!(resolved, &std::fs::canonicalize("/tmp").unwrap());
    assert_eq!(app.state.session.cwd, original_cwd);

    app.execute_command(
        ParsedCommand {
            name: "/cd".into(),
            args: "/nonexistent_path_12345".into(),
        },
        0,
    );
    let flash = app.status_bar.flash_text().unwrap();
    assert!(flash.starts_with("cd: "), "error flash={flash:?}");
}

#[test]
fn remote_cd_never_resolves_a_same_named_local_directory() {
    let directory = TempDir::new().unwrap();
    std::fs::create_dir(directory.path().join("canary")).unwrap();
    let mut app = test_app();
    app.workspace_session = Some(remote_workspace_session());
    let original_cwd = app.state.session.cwd.clone();

    let actions = app.execute_command(
        ParsedCommand {
            name: "/cd".into(),
            args: "canary".into(),
        },
        0,
    );

    assert!(matches!(
        actions.as_slice(),
        [Action::ChangeRemoteWorkingDirectory(path)] if path.as_str() == "canary"
    ));
    assert_eq!(app.state.session.cwd, original_cwd);
    assert!(directory.path().join("canary").is_dir());
}

#[test]
fn remote_cd_defers_parent_navigation_to_the_server_without_changing_the_cursor() {
    let mut app = test_app();
    let workspace = remote_workspace_session();
    let original_cursor = workspace.cursor().clone();
    app.workspace_session = Some(workspace);

    let actions = app.execute_command(
        ParsedCommand {
            name: "/cd".into(),
            args: "../outside".into(),
        },
        0,
    );

    assert!(
        matches!(actions.as_slice(), [Action::ChangeRemoteWorkingDirectory(path)] if path.as_str() == "../outside")
    );
    assert_eq!(
        app.workspace_session.as_ref().unwrap().cursor(),
        &original_cursor
    );
}

#[test]
fn typed_slash_command_executes() {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, "/help");
    assert!(actions.is_empty());
    assert!(app.help_modal.is_open());
}

#[test]
fn toolsmith_is_not_intercepted_as_the_tools_command() {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, TOOLSMITH_PROMPT);
    assert!(matches!(
        actions.as_slice(),
        [Action::SendMessage(input)] if input.message == TOOLSMITH_PROMPT
    ));
    assert!(!app.tools_modal.is_open());
}

#[test]
fn contextual_is_not_intercepted_as_the_context_command() {
    let mut main = test_app();
    let actions = type_and_submit(&mut main, CONTEXTUAL_PROMPT);
    assert!(matches!(
        actions.as_slice(),
        [Action::SendMessage(input)] if input.message == CONTEXTUAL_PROMPT
    ));
    assert!(!main.context_modal.is_open());

    let (mut task, _steer_rx) = steerable_task_app();
    let actions = type_and_submit(&mut task, CONTEXTUAL_PROMPT);
    assert!(actions.is_empty());
    let steers = task_steers(&task);
    assert_eq!(steers.len(), 1);
    assert_eq!(steers[0].text, CONTEXTUAL_PROMPT);
    assert!(!task.context_modal.is_open());
}

/// Only the typed path clears the input, so a keybind or autocmd reaching for
/// `run_command` cannot eat a half-written message.
#[test]
fn run_cmdline_keeps_typed_input() {
    let mut app = test_app();
    app.input_box.set_input("half written".into());

    app.run_cmdline("/usage", 0).unwrap();

    assert_eq!(app.input_box.buffer.value(), "half written");
}

fn ending_on_tool_result() -> Vec<Message> {
    vec![
        Message::user(FORK_FIRST_PROMPT.into()),
        fork_call(),
        tool_result_msg(FORK_CALL_ID, FORK_FIRST_REPLY),
    ]
}

#[test_case(ending_on_reply ; "assistant_text")]
#[test_case(ending_on_tool_result ; "tool_result")]
fn fork_command_copies_the_whole_conversation_when_idle(history: fn() -> Vec<Message>) {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&history());
    app.state.session_mut().replace_messages(items.clone());

    let forked = forked_by_command(&mut app);

    assert_eq!(forked.session.messages(), items);
    assert!(forked.draft.is_none());
}

#[test_case("/sessions move", false, None; "move_picker")]
#[test_case("/sessions migrate", true, None; "migrate_picker")]
#[test_case("/sessions move destination with spaces", false, Some(RELOCATION_DESTINATION); "move_destination")]
#[test_case("/sessions migrate destination with spaces", true, Some(RELOCATION_DESTINATION); "migrate_destination")]
#[test_case("  /SESSIONS Move destination with spaces  ", false, Some(RELOCATION_DESTINATION); "normalized_command")]
fn relocation_commands_request_runtime_preflight(
    command: &str,
    bulk: bool,
    destination: Option<&str>,
) {
    let mut app = test_app();
    let actions = app.run_cmdline(command, 0).unwrap();
    assert!(matches!(
        &actions[..],
        [Action::OpenSessionRelocation { bulk: actual_bulk, destination: actual_destination }]
            if *actual_bulk == bulk && actual_destination.as_deref() == destination
    ));
    assert!(!app.session_relocation_picker.is_open());
}

#[test_case(false; "escape")]
#[test_case(true; "close_all")]
fn relocation_cancellation_preserves_the_draft(close_all: bool) {
    let mut app = test_app();
    app.update(Msg::Paste(RELOCATION_DRAFT.into()));
    open_relocation_picker(&mut app);
    assert!(app.has_modal_overlay());
    if close_all {
        app.close_all_overlays();
    } else {
        assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    }
    assert!(!app.any_overlay_open());
    assert_eq!(app.input_box.buffer.value(), RELOCATION_DRAFT);
}

#[test_case(false, false, false; "composer_keyboard")]
#[test_case(true, false, false; "workbench_keyboard")]
#[test_case(false, true, false; "composer_mouse")]
#[test_case(true, true, false; "workbench_mouse")]
#[test_case(false, false, true; "bulk_composer_keyboard")]
#[test_case(true, false, true; "bulk_workbench_keyboard")]
#[test_case(false, true, true; "bulk_composer_mouse")]
#[test_case(true, true, true; "bulk_workbench_mouse")]
fn relocation_custom_destination_paste_reaches_confirmation(
    workbench: bool,
    mouse: bool,
    bulk: bool,
) {
    let (_temp, storage, writer, mut app) = tempdir_app();
    let destination = TempDir::new().unwrap();
    let destination = destination.path().canonicalize().unwrap();
    let destination_text = destination.to_str().unwrap();
    let location = SessionLocation {
        id: app.state.session.id,
        title: String::new(),
        cwd: app.state.session.cwd.clone(),
        updated_at: 0,
        write_version: RELOCATION_WRITE_VERSION,
    };
    let generation = writer.generation();
    app.update(Msg::Paste(RELOCATION_DRAFT.into()));
    if workbench {
        app.run_builtin(BuiltinAction::Workbench);
    }
    app.open_session_relocation(
        vec![location.clone()],
        bulk,
        None,
        RELOCATION_OTHER_OPEN_COUNT,
    );
    if bulk {
        assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    }
    assert!(
        app.update(Msg::Key(kb::RELOCATION_CUSTOM.to_key_event()))
            .is_empty()
    );
    assert!(app.update(Msg::Paste(destination_text.into())).is_empty());
    assert_eq!(app.input_box.buffer.value(), RELOCATION_DRAFT);
    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(rendered(&mut app).contains(RELOCATION_CONFIRM_TITLE));
    assert!(app.update(Msg::Paste(RELOCATION_DRAFT.into())).is_empty());
    if bulk {
        if mouse {
            let (row, column) = screen_hit(&mut app, RELOCATION_PROJECT_USAGE);
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                assert!(app.update(mouse_event(kind, column, row)).is_empty());
            }
        } else {
            assert!(app.update(Msg::Key(key(KeyCode::Up))).is_empty());
            assert!(
                app.update(Msg::Key(kb::RELOCATION_USAGE.to_key_event()))
                    .is_empty()
            );
        }
        assert!(rendered(&mut app).contains(&format!("[ ] {RELOCATION_PROJECT_USAGE}")));
        if !mouse {
            assert!(app.update(Msg::Key(key(KeyCode::Down))).is_empty());
        }
    }
    let actions = if mouse {
        let (row, column) = screen_hit(&mut app, RELOCATION_CONFIRM);
        assert!(
            app.update(mouse_event(
                MouseEventKind::Down(MouseButton::Left),
                column,
                row
            ))
            .is_empty()
        );
        assert!(app.selection_state.is_none());
        app.update(Msg::Scroll {
            column,
            row,
            delta: 1,
        });
        assert!(
            app.update(mouse_event(
                MouseEventKind::Up(MouseButton::Left),
                column,
                row
            ))
            .is_empty()
        );
        assert!(app.session_relocation_picker.is_open());
        let (row, column) = screen_hit(&mut app, RELOCATION_CONFIRM);
        app.update(mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            column,
            row,
        ));
        app.update(mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            column,
            row,
        ))
    } else {
        app.update(Msg::Key(key(KeyCode::Enter)))
    };
    assert!(matches!(
        &actions[..],
        [Action::RelocateSessions { request, donor: None }]
            if request.source_cwd == bulk.then(|| location.cwd.clone())
                && request.sessions == [location]
                && !request.include_project_usage
                && request.destination == destination_text
    ));
    assert!(!app.session_relocation_picker.is_open());
    assert_eq!(app.input_box.buffer.value(), RELOCATION_DRAFT);
    assert_eq!(writer.generation(), generation);
    assert!(AppSession::load(app.state.session.id, &storage).is_err());
}

#[test]
fn fork_title_uses_next_number_for_base_title() {
    let (_temp, storage, _, mut app) = tempdir_app();
    app.state.session_mut().set_title("Investigate".into());
    let mut existing = AppSession::new(&app.state.session.model, &app.state.session.cwd);
    existing.set_title("Investigate (fork #2)".into());
    existing.save(&storage).unwrap();
    let item = crate::history_items(&[Message::user("prompt".into())]);
    let source = DisplaySource::User(item[0].id);
    app.state.session_mut().replace_messages(item);

    let forked = app.fork_at(source).unwrap();

    assert_eq!(forked.session.title, "Investigate (fork #3)");
    assert_ne!(forked.session.id, app.state.session.id);
    assert!(forked.session.created_at >= app.state.session.created_at);
}

#[test_case(
    |app: &mut App| { app.state.mode = Mode::Plan; app.plan_form.on_plan_ready(); },
    ""
    ; "consumed_by_plan_form"
)]
#[test_case(
    |app: &mut App| {
        crate::push_history_message(app.state.session_mut(), Message::user("test".into()));
        app.open_rewind_picker();
    },
    ""
    ; "routed_to_open_picker"
)]
#[test_case(
    |app: &mut App| { app.update(Msg::Key(kb::SEARCH.to_key_event())); },
    ""
    ; "routed_to_search_modal"
)]
#[test_case(
    |_: &mut App| {},
    "pasted"
    ; "falls_through_to_input"
)]
fn paste_routing(setup: fn(&mut App), expected_input: &str) {
    let mut app = test_app();
    setup(&mut app);
    app.update(Msg::Paste("pasted".into()));
    assert_eq!(app.input_box.buffer.value(), expected_input);
}

#[test]
fn btw_without_a_question_opens_the_empty_window() {
    let mut app = btw_ready_app();
    let actions = app.execute_command(
        ParsedCommand {
            name: "/btw".into(),
            args: String::new(),
        },
        0,
    );
    assert!(actions.is_empty());
    assert!(app.btw.is_open());
    assert!(btw_questions(&app).is_empty());
}

const BTW_COMPOSER_GONE: &str = "the /btw composer must still take text";

const BTW_CHIP_LOST: &str = "a refused draft must come back with its folded paste";

#[test]
fn a_slash_in_btw_offers_only_what_runs_there() {
    let mut app = btw_ready_app();
    with_custom_command(&mut app, BTW_CUSTOM_NAME, BTW_CUSTOM_TEXT);
    press_ask_btw(&mut app);

    type_into_btw(&mut app, "/");

    assert!(app.btw_palette.is_active());
    let mut offered: Vec<String> = app
        .btw_palette
        .rows(false)
        .into_iter()
        .map(|row| row.name)
        .collect();
    offered.sort();
    let mut expected: Vec<String> = ASIDE_COMMANDS
        .iter()
        .map(|command| command.name.to_owned())
        .chain([format!("/project:{BTW_CUSTOM_NAME}")])
        .collect();
    expected.sort();
    assert_eq!(offered, expected);
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    assert!(
        buffer_text(terminal.backend().buffer()).contains(&format!("/project:{BTW_CUSTOM_NAME}")),
        "the palette draws over the /btw composer"
    );

    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(app.btw.is_open() && !app.btw_palette.is_active());
    assert_eq!(btw_input(&app), "/");
}

#[test]
fn a_refused_btw_command_keeps_its_folded_paste() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);

    type_into_btw(&mut app, &format!("{BTW_SESSION_COMMAND} "));
    app.update(Msg::Paste(BTW_LONG_PASTE.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.btw.is_running());
    let composer = app.btw.composer().expect(BTW_COMPOSER_GONE);
    assert!(composer.has_pastes(), "{BTW_CHIP_LOST}");
    assert_eq!(
        composer.expanded_text().trim_end(),
        format!("{BTW_SESSION_COMMAND} {BTW_LONG_PASTE}")
    );
}

#[test]
fn an_at_in_btw_completes_into_its_own_composer() {
    let dir = TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join("target.rs"), "body\n").expect("a file");
    let mut app = btw_ready_app();
    change_directory(&mut app, dir.path());
    press_ask_btw(&mut app);

    type_into_btw(&mut app, "see @targ");
    app.mention_popup.settle();
    assert!(app.mention_popup.is_open(), "{MENTION_POPUP_CLOSED}");
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(btw_input(&app), "see @target.rs");
    assert!(!app.mention_popup.is_open(), "{MENTION_POPUP_LINGERED}");
    assert!(app.input_box.is_empty(), "{BTW_REACHED_MAIN}");
    assert_eq!(app.btw.composer().unwrap().mentions().len(), 1);
}

#[test]
fn a_hash_in_btw_completes_into_its_own_composer() {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);

    type_into_btw(&mut app, "landed in #a1b2");
    app.commit_reload = CommitReload::Idle;
    app.set_commit_index(commit_index());
    app.sync_btw_dropdowns();
    app.commit_popup.settle();
    assert!(app.commit_popup.is_open(), "{COMMIT_POPUP_CLOSED}");
    app.update(Msg::Key(key(KeyCode::Tab)));

    assert_eq!(btw_input(&app), format!("landed in #{COMMIT_SHORT_ID}"));
    assert!(app.input_box.is_empty(), "{BTW_REACHED_MAIN}");
    assert_eq!(app.btw.composer().unwrap().commits().len(), 1);
}

#[test]
fn overlay_zone_click_gating() {
    let mut app = test_app();
    let msg = Rect::new(0, 0, 80, 15);
    let overlay = Rect::new(10, 3, 60, 10);
    set_zone(&mut app, SelectionZone::Messages, msg);
    set_zone(&mut app, SelectionZone::Overlay, overlay);
    app.help_modal.toggle();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 1));
    assert!(app.selection_state.is_none());

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 20, 5));
    let state = app.selection_state.as_ref().unwrap();
    assert_eq!(state.sel().zone, SelectionZone::Overlay);
}

/// A press on the argument prompt itself is a press on the modal, even though
/// the list it replaced is the only stage that scrolls.
#[test]
fn a_press_on_the_argument_prompt_leaves_it_standing() {
    let mut app = test_app();
    open_argument_prompt(&mut app);
    let _ = rendered(&mut app);

    let (column, row) = MODAL_CENTRE;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.command_modal.is_open(), "{DISMISSED}");
}

fn app_with_paste_editor_open() -> App {
    let mut app = test_app();
    app.update(Msg::Paste("a\nb\nc".into()));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Enter)));
    let _ = rendered(&mut app);
    assert!(app.paste_editor.is_open());
    app
}

fn press_outside_modal(app: &mut App) {
    let (column, row) = OUTSIDE_MODAL;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
}

#[test]
fn a_press_outside_an_unedited_paste_editor_closes_it() {
    let mut app = app_with_paste_editor_open();

    press_outside_modal(&mut app);

    assert!(!app.paste_editor.is_open(), "{LEFT_STANDING}");
}

/// It holds edits nothing else has a copy of, so a stray press asks before
/// throwing them away.
#[test]
fn a_press_outside_an_edited_paste_editor_asks_before_discarding() {
    let mut app = app_with_paste_editor_open();
    app.update(Msg::Key(key(KeyCode::Char('!'))));

    press_outside_modal(&mut app);
    let _ = rendered(&mut app);
    assert!(app.paste_editor.is_open());

    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(!app.paste_editor.is_open());
    assert_eq!(app.input_box.buffer.expanded_text(), "a\nb\nc ");
}

#[test]
fn override_shadows_double_ctrl_d_exit() {
    let mut app = test_app();
    let probe = install_override(&mut app, kb::EXIT.code, kb::EXIT.modifiers);

    let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));

    assert!(actions.is_empty());
    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_none());
}

#[test]
fn streaming_cancel_wins_over_esc_override() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let _receiver = attach_processing_queue(&mut app);
    let probe = install_override(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    app.last_esc = Some(Instant::now());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(
        matches!(&actions[0], Action::CancelAgent { .. }),
        "built-in cancel must win while streaming even when Esc is overridden"
    );
    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.cancelling_run, Some(1));
    assert!(probe.try_recv().is_none(), "{OVERRIDE_NOT_DISPATCHED}");
}

#[test]
fn preparing_a_message_keeps_mode_and_model_pending() {
    let mut app = test_app();
    let other = other_model();
    tab(&mut app);
    app.select_model(&other);
    assert_ne!(app.state.applied_model, other.spec(), "{BASELINE_EARLY}");

    app.build_agent_input(&QueuedMessage {
        text: "go".into(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    });

    assert_eq!(app.state.applied_mode, Mode::Plan);
    assert_ne!(
        app.state.applied_model,
        other.spec(),
        "{BASELINE_UNSETTLED}"
    );
}

#[test]
fn thinking_explicit_args() {
    let mut app = test_app();

    app.execute_command(
        ParsedCommand {
            name: "/thinking".into(),
            args: "8192".into(),
        },
        0,
    );
    assert_eq!(app.state.thinking, ThinkingConfig::Budget(8192));

    app.execute_command(
        ParsedCommand {
            name: "/thinking".into(),
            args: "high".into(),
        },
        0,
    );
    assert_eq!(app.state.thinking, ThinkingConfig::Effort("high".into()));
}

#[test_case(KEYBOARD_MULTILINE; "no_paste_chip")]
#[test_case(KEYBOARD_IMAGE_PATH; "no_image_heuristics")]
fn associated_text_is_not_a_paste(text: &str) {
    let mut app = test_app();
    app.update(associated_key(key(KeyCode::Null), Some(text)));
    assert_eq!(app.input_box.buffer.value(), text);
    assert_eq!(app.input_box.expanded_text(), text);
    assert!(app.image_paste_rx.is_empty());
}

#[test_case(None; "missing_text")]
#[test_case(Some(""); "empty_text")]
#[test_case(Some(KEYBOARD_COMMIT); "multiple_scalars")]
#[test_case(Some("\n"); "control_scalar")]
fn associated_invalid_leader_suffix_keeps_the_chord_pending(text: Option<&str>) {
    let mut app = test_app();
    app.update(associated_key(kb::LEADER.to_key_event(), None));
    app.update(associated_key(chord::MODEL_PICKER.to_key_event(), text));
    assert!(app.which_key.is_armed());
    assert!(!app.model_picker.is_open());
    assert!(app.input_box.is_empty());
    app.update(associated_key(
        chord::MODEL_PICKER.to_key_event(),
        Some("m"),
    ));
    assert!(app.model_picker.is_open());
    assert!(!app.which_key.is_armed());
    assert!(app.input_box.is_empty());
}

#[test]
fn without_key_ups_a_quiet_enter_answers_the_permission() {
    let mut app = test_app();
    app.input_box
        .buffer
        .insert_text(REPORTED_PERMISSION_COMMAND);
    let enter = key(KeyCode::Enter);
    assert!(matches!(
        app.update(associated_key(enter, None)).as_slice(),
        [Action::SendMessage(_)]
    ));
    app.update(agent_msg(permission_event(
        REPORTED_PERMISSION_FIRST,
        REPORTED_PERMISSION_COMMAND,
    )));
    rendered(&mut app);
    app.update(associated_key(enter, None));
    assert!(app.permission_prompt.is_open());
    app.permission_prompt.age_last_press(QUIET_GAP);
    app.update(associated_key(enter, None));
    assert!(!app.permission_prompt.is_open());
    assert!(app.input_box.is_empty());
}

#[test_case(KeyModifiers::SHIFT, "Y"; "uppercase")]
#[test_case(KeyModifiers::CONTROL.union(KeyModifiers::ALT), "¥"; "altgr")]
fn associated_text_keeps_physical_permission_release_identity(modifiers: KeyModifiers, text: &str) {
    let mut app = streaming_app();
    let pressed = KeyEvent::new(KeyCode::Char('y'), modifiers);
    app.update(associated_key(pressed, Some(text)));
    app.update(agent_msg(permission_event(
        REPORTED_PERMISSION_FIRST,
        REPORTED_PERMISSION_COMMAND,
    )));
    rendered(&mut app);
    app.update(associated_key(key(KeyCode::Char('y')), Some("y")));
    assert!(app.permission_prompt.is_open());
    let release = KeyEvent::new_with_kind(
        KeyCode::Char('y'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    app.update(associated_key(release, None));
    app.update(associated_key(key(KeyCode::Char('y')), Some("y")));
    assert!(!app.permission_prompt.is_open());
    assert_eq!(app.input_box.expanded_text(), text);
}

#[test]
fn associated_text_edits_the_paste_editor_not_the_composer() {
    let mut app = test_app();
    let id = app.input_box.buffer.insert_paste(PERMISSION_EDITOR_DRAFT);
    app.open_paste_editor(id);
    app.update(associated_key(kb::SELECT_ALL.to_key_event(), None));
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    app.update(associated_key(kb::SAVE.to_key_event(), None));
    assert_eq!(app.input_box.paste_text(id), Some(KEYBOARD_COMMIT));
    assert_eq!(app.input_box.expanded_text(), format!("{KEYBOARD_COMMIT} "));
}

#[test]
fn associated_text_edits_the_workbench_document_and_keeps_commands_physical() {
    let (_dir, path, mut app) = workbench_repeat_editor();
    app.update(associated_key(kb::SELECT_ALL.to_key_event(), Some("a")));
    app.update(associated_key(key(KeyCode::Char('\'')), None));
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    app.update(associated_key(kb::SAVE.to_key_event(), Some("s")));
    assert_eq!(fs::read_to_string(path).unwrap(), KEYBOARD_COMMIT);
    assert!(app.input_box.is_empty());
}

#[test_case(KeyCode::BackTab; "legacy_backtab")]
#[test_case(KeyCode::Tab; "enhanced_shift_tab")]
fn associated_shift_tab_navigates_from_workbench_sidebar_to_editor(code: KeyCode) {
    let (_dir, path, mut app) = workbench_repeat_editor();
    press_chord(
        &mut app,
        Bind::from_workbench(workbench_keys::VIEW_EXPLORER),
    );
    assert!(!app.workbench.text_input_active());
    app.update(associated_key(
        KeyEvent::new(code, KeyModifiers::SHIFT),
        None,
    ));
    assert!(app.workbench.text_input_active());
    assert!(app.workbench.is_open());
    assert_eq!(fs::read_to_string(path).unwrap(), REPEAT_FIELD_TEXT);
    assert!(app.input_box.is_empty());
}

#[test_case(KeyEventKind::Release; "denial_release_does_not_become_a_global_quit")]
#[test_case(KeyEventKind::Repeat; "held_denial_does_not_become_a_global_quit")]
fn reported_ctrl_c_cannot_exit_after_denying_a_prompt(kind: KeyEventKind) {
    let mut app = test_app();
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    assert!(
        dispatch_reported_key(&mut app, kb::QUIT.to_key_event(), KeyEventKind::Press).is_empty()
    );
    assert!(!app.permission_prompt.is_open());
    assert!(dispatch_reported_key(&mut app, kb::QUIT.to_key_event(), kind).is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(
        dispatch_reported_key(&mut app, kb::QUIT.to_key_event(), KeyEventKind::Press)
            .iter()
            .any(|action| matches!(action, Action::ManualExit))
    );
}

#[test_case(KeyEventKind::Repeat; "repeat")]
#[test_case(KeyEventKind::Release; "release")]
fn reported_ctrl_c_cannot_cancel_a_run_after_denying_its_last_prompt(kind: KeyEventKind) {
    let mut app = streaming_app();
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    assert!(
        dispatch_reported_key(&mut app, kb::QUIT.to_key_event(), KeyEventKind::Press).is_empty()
    );
    assert!(!app.permission_prompt.is_open());
    assert!(dispatch_reported_key(&mut app, kb::QUIT.to_key_event(), kind).is_empty());
    assert_eq!(app.status, Status::Streaming);
    assert!(app.cancelling_run.is_none());
    assert_eq!(app.exit_request, ExitRequest::None);
}

#[test]
fn attention_float_marks_app_as_awaiting_input_until_close() {
    let mut app = test_app();
    let buf = Arc::new(caudra_agent::SharedBuf::new());
    let config = caudra_lua::FloatConfig {
        needs_input: true,
        ..caudra_lua::FloatConfig::default()
    };
    let (event_tx, _event_rx) = flume::bounded::<caudra_lua::WinEvent>(8);
    let (cmd_tx, cmd_rx) = flume::bounded::<caudra_lua::WinCommand>(8);

    app.float_mgr.open(buf, config, true, event_tx, cmd_rx);
    assert!(app.awaiting_input());
    assert_eq!(app.attention(), Some(Notification::QuestionRequested));

    cmd_tx
        .send(caudra_lua::WinCommand::SetVisible(false))
        .unwrap();
    let _ = app.float_mgr.tick();
    assert!(!app.awaiting_input());
    assert_eq!(app.attention(), None);

    cmd_tx
        .send(caudra_lua::WinCommand::SetVisible(true))
        .unwrap();
    let _ = app.float_mgr.tick();
    assert_eq!(app.attention(), Some(Notification::QuestionRequested));

    cmd_tx.send(caudra_lua::WinCommand::Close).unwrap();
    let _ = app.float_mgr.tick();
    assert!(!app.awaiting_input());
    assert_eq!(app.attention(), None);
}

#[test]
fn double_esc_in_subagent_cancels_subagent() {
    let mut app = app_with_active_subagent();
    app.last_esc = Some(Instant::now());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        &actions[0],
        Action::CancelSubagent { tool_use_id } if tool_use_id == TASK_ID
    ));
    assert!(app.chats[1].is_finished());
    assert_eq!(app.chats[1].last_message_text(), CANCELLED_TEXT);
}

#[test]
fn esc_in_main_chat_with_active_subagent_no_cancel() {
    let mut app = app_with_subagent();
    assert_eq!(app.active_chat, 0);
    app.last_esc = Some(Instant::now());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(actions.len(), 1);
    assert!(matches!(&actions[0], Action::CancelAgent { .. }));
    assert!(!matches!(&actions[0], Action::CancelSubagent { .. }));
}

#[test]
fn multiple_subagents_cancel_one_other_unaffected() {
    let mut app = app_with_subagent_id(TASK_ID);
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "y".into() },
        "task2",
        Some("build"),
    ));
    assert_eq!(app.chats.len(), 3);

    app.active_chat = *app.chat_index.get("task2").unwrap();
    app.last_esc = Some(Instant::now());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));

    assert_eq!(actions.len(), 1);
    assert!(matches!(
        &actions[0],
        Action::CancelSubagent { tool_use_id } if tool_use_id == "task2"
    ));
    let task1_idx = *app.chat_index.get(TASK_ID).unwrap();
    assert!(!app.chats[task1_idx].is_finished());
    assert!(app.chats[app.active_chat].is_finished());
}

#[test]
fn double_esc_in_finished_subagent_noop() {
    let mut app = app_with_active_subagent();
    finish_subagent_task(&mut app, false);
    app.last_esc = Some(Instant::now());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(actions.is_empty());
}

#[test]
fn turn_response_stops_after_bounded_large_input() {
    let message = Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Text {
                text: format!("first {}", "x".repeat(1_000_000)),
            },
            ContentBlock::Text {
                text: "not reached".into(),
            },
        ],
        ..Default::default()
    };

    let response = turn_response(&message).unwrap();

    assert_eq!(response.chars().count(), 200);
    assert!(response.starts_with("first "));
    assert!(!response.contains("not reached"));
}

#[test]
fn typing_an_at_sigil_opens_the_mention_popup_and_completing_splices_in_place() {
    let dir = TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join("target.rs"), "body\n").expect("a file");
    let mut app = test_app();

    mention_popup_at(&mut app, dir.path(), "see @targ");
    assert!(app.mention_popup.is_open(), "{MENTION_POPUP_CLOSED}");

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(app.input_box.buffer.display_text(), "see @target.rs");
    assert!(!app.mention_popup.is_open(), "{MENTION_POPUP_LINGERED}");
    let mentions = app.input_box.mentions();
    assert_eq!(mentions.len(), 1, "{MENTION_UNRESOLVED}");
    assert_eq!(
        mentions[0].1.local_path(),
        Some(std::path::Path::new("target.rs"))
    );
}

/// Pressing a mention and releasing on prose is a slip rather than a choice.
#[test]
fn releasing_off_the_mention_opens_nothing() {
    let mut app = test_app();
    let (_dir, row, column) = transcript_mention(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 0, row));

    assert!(!app.workbench.is_open(), "{MENTION_OPENED}");
}

#[test_case("#a1b2", KeyCode::Enter; "hash_enter")]
#[test_case("#a1b2", KeyCode::Tab; "hash_tab")]
#[test_case("#login", KeyCode::Enter; "title_enter")]
#[test_case("#login", KeyCode::Tab; "title_tab")]
fn typing_a_hash_sigil_opens_the_commit_popup_and_completing_splices_in_place(
    query: &str,
    completion: KeyCode,
) {
    let mut app = test_app();
    app.update(Msg::Paste(COMMIT_COMPLETION_SUFFIX.to_owned()));
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Home,
        KeyModifiers::CONTROL,
    )));

    commit_popup_at(&mut app, &format!("{COMMIT_COMPLETION_PREFIX}{query}"));
    assert_eq!(
        app.input_box.buffer.display_text(),
        format!("{COMMIT_COMPLETION_PREFIX}{query}{COMMIT_COMPLETION_SUFFIX}")
    );
    assert!(app.commit_popup.is_open(), "{COMMIT_POPUP_CLOSED}");

    app.update(Msg::Key(key(completion)));

    assert_eq!(
        app.input_box.buffer.display_text(),
        format!("{COMMIT_COMPLETION_PREFIX}#{COMMIT_SHORT_ID}{COMMIT_COMPLETION_SUFFIX}")
    );
    assert!(!app.commit_popup.is_open(), "{COMMIT_POPUP_LINGERED}");
    let commits = app.input_box.commits();
    assert_eq!(commits.len(), 1, "{COMMIT_UNRESOLVED}");
    assert_eq!(commits[0].1.id, COMMIT_SHORT_ID);
}

/// Prose that merely contains a `#` is not a revision, so nothing opens and
/// nothing is sent as context.
#[test]
fn a_heading_in_the_composer_is_never_a_commit() {
    let mut app = test_app();

    commit_popup_at(&mut app, "# Notes");

    assert!(!app.commit_popup.is_open(), "{COMMIT_POPUP_LINGERED}");
    assert!(app.input_box.commits().is_empty(), "{COMMIT_UNRESOLVED}");
}

/// Ticks until the log the `#` asked for has landed, the way the event loop
/// would.
#[track_caller]
fn settle_commit_reload(app: &mut App) {
    let deadline = Instant::now() + COMMIT_RELOAD_TIMEOUT;
    while !matches!(app.commit_reload, CommitReload::Idle) {
        assert!(Instant::now() < deadline, "{COMMIT_RELOAD_STALLED}");
        let _ = app.tick();
        std::thread::yield_now();
    }
}

/// The window is read when the reader asks for it, not once at startup, so a
/// commit made during the session is mentionable without leaving it.
#[test]
fn typing_a_hash_rereads_the_log_and_replaces_the_window_it_was_holding() {
    let directory = TempDir::new().expect("a temporary directory");
    let mut app = test_app();
    app.state.session_mut().cwd = directory.path().to_string_lossy().into_owned();
    app.set_commit_index(commit_index());

    app.update(Msg::Key(key(KeyCode::Char('#'))));
    settle_commit_reload(&mut app);

    // The directory is not a repository, so the fresh read is empty. What
    // matters is that it replaced the stale window rather than being ignored.
    assert!(
        app.input_box.commit_index().commits().is_empty(),
        "{COMMIT_WINDOW_STALE}"
    );
    assert!(!app.commit_popup.is_active(), "{COMMIT_POPUP_LINGERED}");
    assert!(app.input_box.commits().is_empty(), "{COMMIT_UNRESOLVED}");
}

/// A sent hash is a click target the way a sent path is, and it lands on
/// source control rather than the explorer.
#[test]
fn clicking_a_commit_in_the_transcript_opens_source_control() {
    let mut app = test_app();
    app.set_commit_index(commit_index());
    app.main_chat()
        .push_user_message("landed in #a1b2c3d".to_owned());
    let (row, column) = screen_hit(&mut app, "#a1b2c3d");

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.workbench.is_open(), "{COMMIT_NOT_OPENED}");
}

#[test]
fn completing_a_mention_leaves_an_earlier_paste_token_intact() {
    let dir = TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join("target.rs"), "body\n").expect("a file");
    let mut app = test_app();
    app.input_box.handle_paste("one\ntwo\nthree");

    mention_popup_at(&mut app, dir.path(), "@targ");
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(app.input_box.has_pastes(), "{MENTION_DROPPED_A_PASTE}");
    assert!(
        app.input_box
            .buffer
            .expanded_text()
            .contains("one\ntwo\nthree")
    );
    assert!(app.input_box.buffer.display_text().ends_with("@target.rs"));
}

#[test_case(KeyCode::Esc ; "esc_backs_out")]
#[test_case(kb::QUIT.code ; "quit_backs_out")]
fn cancelling_a_chord_is_silent(code: KeyCode) {
    let mut app = test_app();
    app.update(Msg::Key(kb::LEADER.to_key_event()));

    let modifiers = match code {
        KeyCode::Esc => KeyModifiers::NONE,
        _ => kb::QUIT.modifiers,
    };
    let actions = app.update(Msg::Key(KeyEvent::new(code, modifiers)));

    assert!(actions.is_empty());
    assert!(!app.which_key.is_armed(), "{LEADER_STAYS_ARMED}");
    assert_eq!(app.input_box.buffer.value(), "", "{CHORD_LEAKED}");
    assert_eq!(app.status_bar.flash_text(), None);
}

/// A layout that needs shift for the chord's letter still reports it, so the
/// chord has to match with shift stripped.
#[test]
fn a_shifted_chord_key_still_resolves() {
    let mut app = test_app();
    app.update(Msg::Key(kb::LEADER.to_key_event()));

    app.update(Msg::Key(KeyEvent::new(
        chord::MODEL_PICKER.code,
        KeyModifiers::SHIFT,
    )));

    assert!(app.model_picker.is_open());
}

const CURSOR_PROBE: &str = "abc";

#[test]
fn shift_arrows_still_reach_the_composer_when_no_diagram_is_visible() {
    let mut app = test_app();
    for character in CURSOR_PROBE.chars() {
        app.update(Msg::Key(key(KeyCode::Char(character))));
    }
    app.update(Msg::Key(kb::PAN_LEFT.to_key_event()));
    app.update(Msg::Key(key(KeyCode::Char('X'))));
    assert_eq!(
        app.input_box.buffer.value(),
        "abX",
        "shift+left selects the last character, which typing then replaces"
    );
}

#[test]
fn a_pasted_image_stays_a_reference_through_stash_and_pop() {
    let (_tmp, mut app) = stash_app();
    let _image = paste_image(&mut app);
    app.execute_command(cmd("/stash"), 0);
    assert!(
        all_references(&stash_entries(&app)[0].images),
        "{PASTED_IMAGE_INLINE}"
    );

    app.execute_command(cmd("/stash pop"), 0);
    app.execute_command(cmd("/stash"), 0);
    assert!(
        all_references(&stash_entries(&app)[0].images),
        "{PASTED_IMAGE_INLINE}"
    );
}

#[test]
fn stash_moves_the_draft_out_of_the_composer() {
    let (_tmp, mut app) = stash_app();
    app.update(Msg::Paste("draft text".into()));
    app.execute_command(cmd("/stash"), 0);

    assert!(app.input_box.is_empty());
    let entries = stash_entries(&app);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "draft text");
    assert_eq!(entries[0].cwd, app.state.session.cwd);
}

#[test]
fn stashing_an_empty_composer_stores_nothing() {
    let (_tmp, mut app) = stash_app();
    app.execute_command(cmd("/stash"), 0);
    assert!(stash_entries(&app).is_empty());
}

#[test]
fn stash_pop_restores_paste_tokens_and_images() {
    let (_tmp, mut app) = stash_app();
    app.update(Msg::Paste("a\nb\nc".into()));
    with_image(&mut app);
    app.execute_command(cmd("/stash"), 0);
    app.execute_command(cmd("/stash pop"), 0);

    assert_eq!(app.input_box.buffer.display_text(), "[Pasted 3 lines] ");
    assert_eq!(app.input_box.buffer.expanded_text(), "a\nb\nc ");
    assert_eq!(app.input_box.pending_images().len(), 1);
    assert!(stash_entries(&app).is_empty());
}

#[test]
fn stash_pop_takes_the_newest_entry() {
    let (_tmp, mut app) = stash_app();
    for text in ["older", "newer"] {
        app.update(Msg::Paste(text.into()));
        app.execute_command(cmd("/stash"), 0);
    }
    app.execute_command(cmd("/stash pop"), 0);

    assert_eq!(app.input_box.buffer.value(), "newer");
    assert_eq!(stash_entries(&app)[0].text, "older");
}

#[test]
fn stash_pop_refuses_to_overwrite_a_draft() {
    let (_tmp, mut app) = stash_app();
    app.update(Msg::Paste("stashed".into()));
    app.execute_command(cmd("/stash"), 0);
    app.update(Msg::Paste("in progress".into()));
    app.execute_command(cmd("/stash pop"), 0);

    assert_eq!(app.input_box.buffer.value(), "in progress");
    assert_eq!(stash_entries(&app).len(), 1);
}

#[test]
fn stash_pop_on_an_empty_stash_leaves_the_composer_alone() {
    let (_tmp, mut app) = stash_app();
    app.execute_command(cmd("/stash pop"), 0);
    assert!(app.input_box.is_empty());
    assert!(!app.stash_picker.is_open());
}

#[test]
fn stash_list_deletes_an_entry_after_two_presses() {
    let (_tmp, mut app) = stash_app();
    for text in ["older", "newer"] {
        app.update(Msg::Paste(text.into()));
        app.execute_command(cmd("/stash"), 0);
    }
    app.execute_command(cmd("/stash list"), 0);

    let delete = KeyEvent::new(kb::DELETE.code, kb::DELETE.modifiers);
    app.update(Msg::Key(delete));
    assert_eq!(
        stash_entries(&app).len(),
        2,
        "one press only arms the delete"
    );

    app.update(Msg::Key(delete));
    let entries = stash_entries(&app);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "older");
    assert!(
        app.stash_picker.is_open(),
        "the picker stays up for more work"
    );
}

#[test]
fn stash_list_on_an_empty_stash_opens_nothing() {
    let (_tmp, mut app) = stash_app();
    app.execute_command(cmd("/stash list"), 0);
    assert!(!app.stash_picker.is_open());
}

#[test_case(chord::STASH_PUSH, "" ; "push_clears_the_composer")]
#[test_case(chord::STASH_POP, "draft" ; "pop_is_inert_while_the_composer_is_busy")]
fn stash_keybindings_reach_the_builtin(bind: Bind, expected: &str) {
    let (_tmp, mut app) = stash_app();
    app.update(Msg::Paste("draft".into()));
    press_chord(&mut app, bind);
    assert_eq!(app.input_box.buffer.value(), expected);
}

const WORKBENCH_CLOSES: &str = "the workbench chord must hand the screen back to the transcript";

const UNDO_MISSED: &str = "Ctrl+Z must undo the last edit wherever the draft is";

const UNDO_DRAFT: &str = "undo this";

/// A chord description no transcript context offers, so seeing it proves the
/// panel is both drawn and scoped to the workbench. One of the first chords
/// listed, because a narrow screen fits one column of eight.
const WORKBENCH_CHORD_DESC: &str = "Narrow / widen the sidebar";

#[test]
fn the_workbench_chord_toggles_the_workbench() {
    let mut app = test_app();
    assert!(!app.workbench.is_open(), "{WORKBENCH_CLOSES}");

    press_chord(&mut app, chord::WORKBENCH);
    assert!(app.workbench.is_open(), "{WORKBENCH_OPENS}");

    press_chord(&mut app, chord::WORKBENCH);
    assert!(!app.workbench.is_open(), "{WORKBENCH_CLOSES}");
}

#[test]
fn esc_leaves_the_workbench() {
    let mut app = open_workbench();
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.workbench.is_open(), "{WORKBENCH_CLOSES}");
}

#[test]
fn ctrl_z_undoes_the_draft() {
    let undo = kb::UNDO.to_key_event();
    let mut app = test_app();
    app.update(Msg::Paste(UNDO_DRAFT.into()));
    app.update(Msg::Key(kb::DELETE_WORD.to_key_event()));
    assert!(app.update(Msg::Key(undo)).is_empty(), "{UNDO_MISSED}");
    assert_eq!(app.input_box.buffer.value(), UNDO_DRAFT, "{UNDO_MISSED}");

    let (_dir, _path, mut app) = workbench_repeat_editor();
    app.update(Msg::Key(key(KeyCode::End)));
    app.update(Msg::Key(key(KeyCode::Char('X'))));
    assert!(app.update(Msg::Key(undo)).is_empty(), "{UNDO_MISSED}");
    assert!(app.workbench.is_open(), "{UNDO_MISSED}");
    assert!(
        !rendered(&mut app).contains(&format!("{REPEAT_FIELD_TEXT}X")),
        "{UNDO_MISSED}"
    );
}

/// The workbench is a full-screen view, not a modal. It used to be rendered
/// with an early return that skipped every overlay, so anything opened over it
/// was invisible while it went on owning the keyboard.
#[test]
fn the_which_key_panel_draws_over_the_workbench() {
    let mut app = open_workbench();
    app.which_key = crate::components::which_key::WhichKey::new(Duration::ZERO);
    app.update(Msg::Key(kb::LEADER.to_key_event()));

    let frame = rendered(&mut app);

    assert!(frame.contains(WORKBENCH_CHORD_DESC), "{OVERLAY_HIDDEN}");
}

#[test]
fn the_workbench_reports_its_own_keybind_contexts() {
    let app = open_workbench();
    let contexts = app.active_keybind_contexts();
    assert!(
        contexts.contains(&KeybindContext::Workbench),
        "the help modal must show the workbench keymap while it is open"
    );
    assert!(
        !contexts.contains(&KeybindContext::Editing),
        "the composer keymap must not be offered while the composer is hidden"
    );
}
