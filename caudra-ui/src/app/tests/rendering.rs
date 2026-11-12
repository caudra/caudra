use super::*;
use test_case::test_case;

const CONFIRMATION_USER_TEXT: &str = "confirmation target";

const REPEAT_WORDS_CARET_HOME: &str = "Xalpha beta";

const MENTION_ATE_SELECTION: &str = "a drag across a mention must still select text";

const CONTEXT_TRAILING_COMMAND: &str = "/context   ";

const CONTEXT_ALL_COMMAND: &str = "/context all";

const CONTEXT_ALL_UPPERCASE_COMMAND: &str = "/context ALL";

const CONTEXT_INVALID_COMMAND: &str = "/context everything";

const CONTEXT_EXISTING_MESSAGE: &str = "existing conversation";

const COMPACTION_CONTEXT_WINDOW: u32 = 1_000_000;

#[test_case(ModelPurpose::Subagent; "task_model")]
#[test_case(ModelPurpose::Best; "task_model_indirection")]
fn tools_preview_refreshes_changed_purpose_bindings(purpose: ModelPurpose) {
    let mut app = tools_preview_app();
    let previous = model_registry::binding(purpose);
    model_registry::clear_binding_and_persist(purpose, &app.storage).unwrap();
    app.execute_tools();
    let before = app.tools_snapshot.held().unwrap();
    let binding = Binding::Exact(PREVIEW_VISION_MODEL.into());
    model_registry::set_binding_and_persist(purpose, binding, &app.storage).unwrap();
    let rebound = app.poll_tools_snapshot();
    let after_bind = app.tools_snapshot.held().unwrap();
    app.tools_modal.close();
    model_registry::clear_binding_and_persist(purpose, &app.storage).unwrap();
    app.execute_tools();
    let after_unbind = app.tools_snapshot.held().unwrap();
    let unchanged = app.poll_tools_snapshot();
    if let Some(previous) = previous {
        model_registry::set_binding_and_persist(purpose, previous, &app.storage).unwrap();
    }

    assert_eq!(rebound, Dirty::YES);
    assert!(!Arc::ptr_eq(&before, &after_bind));
    assert!(!Arc::ptr_eq(&after_bind, &after_unbind));
    assert_eq!(before.model, after_bind.model);
    assert_eq!(before.mode, after_bind.mode);
    assert_eq!(app.execution_agent_mode(), AgentMode::Build);
    assert_eq!(unchanged, Dirty::NO);
}

/// The composer's select-all lives in the workbench keymap: the app never
/// matches it, the document does, so there is no `key::` const to reach for.
fn select_all_key() -> KeyEvent {
    KeyEvent::new(
        caudra_workbench::keys::SELECT_ALL.code,
        caudra_workbench::keys::SELECT_ALL.modifiers,
    )
}

/// Select-all puts the whole draft under the next keystroke, so copy has to
/// reach the clipboard rather than the discard path behind it.
#[test]
fn ctrl_c_copies_a_selection_instead_of_clearing_the_draft() {
    let mut app = test_app();
    with_text(&mut app);
    app.update(Msg::Key(select_all_key()));

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));

    assert!(actions.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert_eq!(app.input_box.buffer.value(), "hi");
}

#[test]
fn shift_delete_cuts_the_selection_out_of_the_draft() {
    let mut app = test_app();
    with_text(&mut app);
    app.update(Msg::Key(select_all_key()));

    app.update(Msg::Key(kb::CUT.to_key_event()));

    assert!(app.input_box.buffer.value().is_empty());
}

#[test_case(Duration::ZERO ; "no_ordinary_flash")]
#[test_case(LONG_FLASH_DURATION ; "long_ordinary_flash")]
fn ctrl_d_confirmation_uses_fixed_window(flash_duration: Duration) {
    for (elapsed, confirmed) in CONFIRMATION_TIMINGS {
        let mut app = test_app();
        app.status_bar.flash_duration = flash_duration;

        assert!(app.update(Msg::Key(kb::EXIT.to_key_event())).is_empty());
        assert_eq!(app.status_bar.clear_expired_hint(), Dirty::NO);
        assert_eq!(app.status_bar.flash_text(), Some(FLASH_EXIT));

        let pressed_at = Instant::now().checked_sub(elapsed).unwrap();
        app.last_exit = Some(pressed_at);
        let actions = app.update(Msg::Key(kb::EXIT.to_key_event()));

        if confirmed {
            assert_eq!(app.exit_request, ExitRequest::Success);
            assert!(matches!(actions.as_slice(), [Action::ManualExit]));
            assert!(app.last_exit.is_none());
        } else {
            assert_eq!(app.exit_request, ExitRequest::None);
            assert!(actions.is_empty());
            assert!(
                app.last_exit
                    .is_some_and(|rearmed_at| rearmed_at > pressed_at)
            );
            assert_eq!(app.status_bar.flash_text(), Some(FLASH_EXIT));
        }
    }
}

#[test_case(false, false; "main_partial_keeps_usage")]
#[test_case(true, false; "child_partial_keeps_usage")]
#[test_case(false, true; "stale_cancelled_partial_keeps_exact_activity")]
fn activity_excludes_interrupted_chat_responses(child: bool, cancelled: bool) {
    let mut app = streaming_app_with_history();
    let mut event = turn_complete(MAIN_TOKENS, MAIN_MODEL, None);
    if let AgentEvent::TurnComplete(turn) = &mut event {
        turn.interrupted = true;
    }
    if cancelled {
        app.begin_main_cancel(false, true);
    }

    app.update(if child {
        subagent_msg(event, ACTIVITY_TASK, None)
    } else {
        agent_msg(event)
    });

    assert_eq!(
        app.state.token_usage,
        if cancelled {
            TokenUsage::default()
        } else {
            MAIN_TOKENS
        }
    );
    assert_eq!(
        app.state.session.meta.activity,
        Some(SessionActivity::new())
    );
}

#[test_case(Status::Idle      ; "idle")]
#[test_case(Status::Streaming ; "streaming")]
fn paste_works_regardless_of_status(status: Status) {
    let mut app = test_app();
    app.status = status;
    app.update(Msg::Paste("pasted".into()));
    assert_eq!(app.input_box.buffer.value(), "pasted");
}

#[test]
fn paste_file_path_triggers_image_load() {
    let mut app = test_app();
    app.update(Msg::Paste(IMAGE_PATH_PASTE.into()));
    assert!(!app.image_paste_rx.is_empty());
    assert_eq!(app.input_box.buffer.value(), "");
}

#[test]
fn tab_in_palette_completes_command() {
    let mut app = test_app();
    type_slash(&mut app);
    assert!(app.command_palette.is_active());

    app.update(Msg::Key(key(KeyCode::Tab)));
    let val = app.input_box.buffer.value();
    assert!(val.starts_with('/'));
}

#[test]
fn chat_navigation_actions() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "sub".into() },
        TASK_ID,
        Some("research"),
    ));
    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.active_chat, 0);

    app.run_builtin(BuiltinAction::NextChat);
    assert_eq!(app.active_chat, 1);

    app.run_builtin(BuiltinAction::NextChat);
    assert_eq!(app.active_chat, 1);

    app.run_builtin(BuiltinAction::PrevChat);
    assert_eq!(app.active_chat, 0);

    app.run_builtin(BuiltinAction::PrevChat);
    assert_eq!(app.active_chat, 0);
}

#[test]
fn active_context_snapshot_rejects_stale_main_window() {
    let mut app = test_app();
    let mut snapshot = current_context_snapshot(&app);
    snapshot.window.tokens = CHAT_CONTEXT_WINDOW;
    let store = ContextStore::new();
    store.publisher(ContextKey::Main).publish(snapshot);
    app.context_store = Some(store);

    assert!(app.active_context_snapshot().is_none());
}

#[test]
fn compaction_turn_does_not_replace_the_chat_context_window() {
    let mut app = streaming_app();
    app.update(agent_msg(turn_complete_from(
        TEST_PROVIDER,
        TokenUsage::default(),
        MAIN_MODEL,
        None,
        LedgerPurpose::Chat,
        CHAT_CONTEXT_WINDOW,
    )));
    assert_eq!(app.chats[0].context_window, CHAT_CONTEXT_WINDOW);

    app.update(agent_msg(turn_complete_from(
        OTHER_PROVIDER,
        TokenUsage::default(),
        LEDGER_MODEL,
        None,
        LedgerPurpose::Compaction,
        COMPACTION_CONTEXT_WINDOW,
    )));

    assert_eq!(app.chats[0].context_window, CHAT_CONTEXT_WINDOW);
}

const ARM_SWEEP_MSG: &str = "arming leaves the press free to start a selection sweep";

/// Arming must not consume the press, or a card body's own text could no
/// longer be swept and copied, which is the other thing that body is for.
#[test]
fn arming_a_window_still_lets_a_sweep_start_in_it() {
    let mut app = app_with_scroll_card();
    let _ = rendered(&mut app);
    let (column, row) = card_window_cell(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.selection_state.is_some(), "{ARM_SWEEP_MSG}");
}

/// Only the children that dispatched a subagent have a transcript to open.
/// The rest keep the fold they always had, even while a sibling on the same
/// roster is holding a chat of its own.
#[test]
fn clicking_a_child_that_dispatched_nothing_still_folds_it() {
    let mut app = streaming_app();
    app.update(agent_msg(batch_roster(TASK_ID, 2)));
    app.update(subagent_msg(
        progress_event(SubagentActivity::Responding, 1),
        &format!("{TASK_ID}:1"),
        Some(SUBAGENT_NAME),
    ));

    click_roster_row(&mut app, &format!("{TASK_ID}:0"));

    assert_eq!(app.active_chat, 0, "an undispatched child opens no chat");
}

#[test]
fn cancel_resets_all_chats_and_indices() {
    let mut app = app_with_subagent();
    let _receiver = attach_processing_queue(&mut app);
    app.update(subagent_msg(
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: "sub_t1".into(),
            effect: ToolEffect::Unknown,
            tool: "bash".into(),
            summary: "running".into(),
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            render_header: None,
            early: false,
        })),
        TASK_ID,
        None,
    ));
    let buf = Arc::new(caudra_agent::SharedBuf::new());
    app.update(subagent_msg(
        AgentEvent::LiveToolBuf {
            id: "sub_t1".into(),
            body: buf,
        },
        "task1",
        None,
    ));

    let actions = app.handle_cancel();
    assert!(matches!(actions.as_slice(), [Action::CancelAgent { .. }]));
    assert_eq!(app.chats[0].in_progress_count(), 0);
    assert_eq!(app.chats[1].in_progress_count(), 0);
    assert!(app.chats[1].is_finished());
    assert!(app.chat_index.is_empty());
    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.cancelling_run, Some(1));
    assert!(app.cadence().moves());
}

#[test]
fn scroll_disables_auto_scroll() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));
    app.active_chat().enable_auto_scroll();

    app.update(Msg::Scroll {
        column: 10,
        row: 10,
        delta: 3,
    });
    assert!(!app.chats[0].auto_scroll());
}

#[test]
fn scroll_outside_msg_area_ignored() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));
    app.active_chat().enable_auto_scroll();

    app.update(Msg::Scroll {
        column: 10,
        row: 25,
        delta: 3,
    });
    assert!(app.chats[0].auto_scroll());
}

const TMUX_PREFIX: KeyEvent = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL);

const TMUX_PREFIX_SCROLLED: &str = "tmux keeps Ctrl+B for its prefix, so it must not scroll";

#[test]
fn scroll_shortcuts_toggle_auto_scroll() {
    let mut app = test_app();
    app.active_chat().enable_auto_scroll();
    app.update(Msg::Key(kb::SCROLL_TOP.to_key_event()));
    assert!(!app.chats[0].auto_scroll());
    app.update(Msg::Key(TMUX_PREFIX));
    assert!(!app.chats[0].auto_scroll(), "{TMUX_PREFIX_SCROLLED}");
    press_chord(&mut app, chord::SCROLL_BOTTOM);
    assert!(app.chats[0].auto_scroll());
}

/// The Ctrl binds answer wherever the focus sits, so a full draft never has to
/// give the keyboard up to reach the top of the chat.
#[test]
fn ctrl_scroll_binds_ignore_the_focus() {
    let mut app = main_chat_app();
    fill_transcript(&mut app);
    app.update(Msg::Key(key(KeyCode::Char('a'))));
    assert_eq!(app.key_focus, KeyFocus::Composer);

    app.update(Msg::Key(kb::SCROLL_TOP.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), 0);
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");

    press_chord(&mut app, chord::SCROLL_BOTTOM);
    assert!(app.chats[0].auto_scroll());
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");
}

/// Where the pointer is decides whose wheel event it is.
#[test]
fn the_wheel_goes_to_whichever_of_the_two_it_lands_on() {
    let mut app = question_app();
    let _ = rendered(&mut app);
    let (msg_area, bottom_area, ..) = app.layout_geometry(TEST_AREA);

    app.active_chat().enable_auto_scroll();
    app.update(Msg::Scroll {
        column: msg_area.x + 1,
        row: msg_area.y + 1,
        delta: 3,
    });
    assert!(
        !app.chats[0].auto_scroll(),
        "the wheel over the chat has to move the chat"
    );

    app.active_chat().enable_auto_scroll();
    app.update(Msg::Scroll {
        column: bottom_area.x + 1,
        row: bottom_area.y + 1,
        delta: 3,
    });
    assert!(
        app.chats[0].auto_scroll(),
        "the wheel over the form is the form's"
    );
}

#[test]
fn the_transcript_can_be_selected_while_a_question_is_open() {
    let mut app = question_app();
    let _ = rendered(&mut app);
    let (msg_area, ..) = app.layout_geometry(TEST_AREA);
    let row = msg_area.y + 1;

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        msg_area.x + PAST_THE_GUTTER,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        msg_area.x + PAST_THE_GUTTER + 5,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        msg_area.x + PAST_THE_GUTTER + 5,
        row,
    ));
    assert!(
        matches!(
            app.selection_state,
            Some(SelectionState::PendingCopy { .. })
        ),
        "a drag across the transcript has to end in a selection"
    );
}

/// Docked means the form takes rows from the chat instead of covering them,
/// and leaves the status bar where it was.
#[test]
fn the_question_form_docks_between_the_transcript_and_the_status_bar() {
    let (msg_before, ..) = test_app().layout_geometry(TEST_AREA);
    let mut app = question_app();
    let (msg_after, bottom, status, ..) = app.layout_geometry(TEST_AREA);

    assert!(
        msg_after.height < msg_before.height,
        "the chat shrinks to make room for the form"
    );
    assert_eq!(bottom.bottom(), status.y, "the status bar keeps its row");

    let backend = ratatui::backend::TestBackend::new(TEST_AREA.width, TEST_AREA.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    assert!(
        app.question_form
            .contains(Position::new(bottom.x, bottom.y))
            && !app
                .question_form
                .contains(Position::new(bottom.x, status.y)),
        "the form drew in the rows the layout reserved and nowhere else"
    );
    assert!(
        app.zones.find(SelectionZone::Input).is_none(),
        "the composer is not drawn under a pending question"
    );
}

/// Home and End cannot be taken from a draft by anything but a deliberate page
/// press or a click, so typing never has to wonder where they will land.
#[test]
fn bare_home_and_end_keep_moving_the_input_cursor() {
    let mut app = test_app();
    for c in "abc".chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }

    app.update(Msg::Key(key(KeyCode::Home)));
    app.update(Msg::Key(key(KeyCode::Char('!'))));
    assert_eq!(app.input_box.buffer.value(), "!abc");

    app.update(Msg::Key(key(KeyCode::End)));
    app.update(Msg::Key(key(KeyCode::Char('?'))));
    assert_eq!(app.input_box.buffer.value(), "!abc?");
}

/// A click is the mouse's way in, and it works in both directions.
#[test_case(SelectionZone::Messages, KeyFocus::Transcript ; "transcript")]
#[test_case(SelectionZone::Input,    KeyFocus::Composer   ; "composer")]
fn clicking_a_surface_gives_it_the_navigation_keys(zone: SelectionZone, expected: KeyFocus) {
    let mut app = main_chat_app();
    fill_transcript(&mut app);
    app.key_focus = match expected {
        KeyFocus::Composer => KeyFocus::Transcript,
        KeyFocus::Transcript => KeyFocus::Composer,
    };
    let area = rendered_zone(&mut app, zone);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        area.x,
        area.y,
    ));
    assert_eq!(app.key_focus, expected);
}

#[test]
fn right_click_opens_message_actions_without_changing_selection() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (column, row) = message_action_position(&mut app);
    let area = app.msg_area();
    let body_column = area.x + 3;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        body_column,
        row,
    ));
    let before = *app.selection_state.as_ref().unwrap().sel();

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Right),
        column,
        row,
    ));

    assert!(app.message_actions.is_open());
    let after = app.selection_state.as_ref().unwrap().sel();
    assert_eq!(after.normalized(), before.normalized());
    assert_eq!(after.area, before.area);
    assert_eq!(after.zone, before.zone);
}

#[test]
fn left_click_keeps_existing_message_interaction_path() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (_, row) = message_action_position(&mut app);
    let body_column = app.msg_area().x + 3;

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        body_column,
        row,
    ));

    assert!(matches!(
        app.selection_state,
        Some(SelectionState::Dragging { .. })
    ));
    assert!(!app.message_actions.is_open());
}

#[test]
fn left_click_message_action_handle_opens_message_actions() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (column, row) = message_action_position(&mut app);
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        app.msg_area().x + 3,
        row,
    ));
    let before = *app.selection_state.as_ref().unwrap().sel();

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

    assert!(app.message_actions.is_open());
    let after = app.selection_state.as_ref().unwrap().sel();
    assert_eq!(after.normalized(), before.normalized());
    assert_eq!(after.area, before.area);
    assert_eq!(after.zone, before.zone);
}

#[test]
fn a_subagent_message_menu_shows_its_details_without_actions() {
    const TOOL_ID: &str = "sub_bash";
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(subagent_msg(
        tool_start(TOOL_ID, "bash"),
        TASK_ID,
        Some(SUBAGENT_NAME),
    ));
    app.update(sub_turn_complete());
    app.update(subagent_msg(
        tool_results_submitted(),
        TASK_ID,
        Some(SUBAGENT_NAME),
    ));
    app.active_chat = 1;
    let (column, row) = message_action_position(&mut app);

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

    assert!(app.message_actions.is_open());
    assert!(!app.message_actions.offers(MessageActionKind::Fork));
    let info = app.message_actions.info_text().unwrap_or_default();
    assert!(
        info.contains(&SUB_TOKENS.format(SUB_COST)),
        "the menu names the call's usage: {info}"
    );
    assert!(rendered(&mut app).contains(ACTIONS_MAIN_CHAT_ONLY));
}

#[test]
fn left_click_message_body_does_not_open_message_actions() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (_, row) = message_action_position(&mut app);
    let body_column = app.msg_area().x + 3;

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        body_column,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        body_column,
        row,
    ));

    assert!(!app.message_actions.is_open());
}

#[test]
fn transcript_links_are_encoded_for_the_terminal_host() {
    const URL: &str = "https://example.com/docs";
    let mut app = test_app();
    app.main_chat().push_user_message(format!("[docs]({URL})"));
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            app.view(frame);
            app.apply_terminal_links(frame.buffer_mut());
        })
        .unwrap();

    let linked = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| cell.symbol().contains(URL))
        .collect::<Vec<_>>();
    assert_eq!(linked.len(), "docs".len());
    assert!(linked.iter().all(|cell| matches!(
        cell.diff_option,
        CellDiffOption::ForcedWidth(width) if width.get() == 1
    )));
}

#[test]
fn matching_link_click_uses_the_local_fallback_only_when_available() {
    const URL: &str = "https://example.com/docs";
    let mut app = test_app();
    app.main_chat().push_user_message(format!("[docs]({URL})"));
    let _ = rendered(&mut app);
    let area = app.msg_area();
    let (row, column) = (area.y..area.bottom())
        .flat_map(|row| (area.x..area.right()).map(move |column| (row, column)))
        .find(|&(row, column)| app.chats[0].link_at(row, column, area).as_deref() == Some(URL))
        .expect("rendered link cell");

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    let actions = app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column,
        row,
    ));

    if crate::terminal::local_url_opener_available() {
        assert!(matches!(&actions[..], [Action::OpenUrl(target)] if target == URL));
    } else {
        assert!(actions.is_empty());
    }
}

#[test]
fn right_click_streaming_row_flashes_unavailable() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::TextDelta {
        text: "partial".into(),
    }));
    let _ = rendered(&mut app);
    let area = app.msg_area();

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 2,
        area.y,
    ));

    assert!(!app.message_actions.is_open());
    assert_eq!(
        app.status_bar.flash_text(),
        Some("Message actions unavailable here")
    );
}

#[test_case(Status::Idle, Duration::ZERO ; "rewind_without_ordinary_flash")]
#[test_case(Status::Idle, LONG_FLASH_DURATION ; "rewind_with_long_ordinary_flash")]
#[test_case(Status::Streaming, Duration::ZERO ; "cancel_without_ordinary_flash")]
#[test_case(Status::Streaming, LONG_FLASH_DURATION ; "cancel_with_long_ordinary_flash")]
fn main_esc_confirmation_uses_fixed_window(status: Status, flash_duration: Duration) {
    for (elapsed, confirmed) in CONFIRMATION_TIMINGS {
        let mut app = test_app();
        app.status = status.clone();
        app.run_id = 1;
        let _receiver = attach_processing_queue(&mut app);
        app.status_bar.flash_duration = flash_duration;
        crate::push_history_message(
            app.state.session_mut(),
            Message::user(CONFIRMATION_USER_TEXT.into()),
        );
        let prompt = if status == Status::Streaming {
            FLASH_CANCEL
        } else {
            FLASH_REWIND
        };

        assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
        assert_eq!(app.status_bar.clear_expired_hint(), Dirty::NO);
        assert_eq!(app.status_bar.flash_text(), Some(prompt));

        let pressed_at = Instant::now().checked_sub(elapsed).unwrap();
        app.last_esc = Some(pressed_at);
        let actions = app.update(Msg::Key(key(KeyCode::Esc)));

        assert_eq!(
            app.rewind_picker.is_open(),
            confirmed && status == Status::Idle
        );
        if confirmed && status == Status::Streaming {
            assert!(matches!(
                actions.as_slice(),
                [Action::CancelAgent { run_id: 1 }]
            ));
            assert_eq!(app.cancelling_run, Some(1));
        } else {
            assert!(actions.is_empty());
            assert_eq!(app.cancelling_run, None);
        }
        if confirmed {
            assert!(app.last_esc.is_none());
        } else {
            assert!(
                app.last_esc
                    .is_some_and(|rearmed_at| rearmed_at > pressed_at)
            );
            assert_eq!(app.status, status);
            assert_eq!(app.status_bar.flash_text(), Some(prompt));
        }
    }
}

#[test]
fn system_prompt_command_opens_the_viewer() {
    let mut app = test_app();
    app.execute_command(cmd("/system-prompt"), 0);
    assert!(app.system_prompt_modal.is_open());
    assert!(!app.prompt_profile_picker.is_open());
}

/// The chip warns that prompts are being skipped, so clicking it is the way
/// back to them and the warning goes with the state it described.
#[test]
fn clicking_the_yolo_chip_turns_it_off() {
    let mut app = bypassing_app();
    let hit = status_hit(&mut app, StatusBarHitTarget::Yolo);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Yolo));

    assert!(click_status(&mut app, StatusBarHitTarget::Yolo).is_empty());

    assert!(!app.permissions.is_yolo());
    assert_eq!(app.status_hover, None);
    assert_eq!(app.status_bar.flash_text(), Some(YOLO_OFF_MSG));
    let _ = rendered(&mut app);
    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::Yolo)
    );
}

#[test]
fn scroll_preserves_dragging_and_updates_cursor() {
    let mut app = test_app();
    for i in 0..50 {
        app.active_chat()
            .push(DisplayMessage::new(DisplayRole::User, format!("line {i}")));
    }

    let area = Rect::new(0, 0, 80, 20);
    set_zone(&mut app, SelectionZone::Messages, area);

    let backend = ratatui::backend::TestBackend::new(area.width, area.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            app.active_chat().view(frame, area, false, false);
        })
        .unwrap();

    let max_scroll = app.active_chat().scroll_top();
    assert!(
        max_scroll > 0,
        "scroll_top should be non-zero after rendering scrollable content"
    );

    app.update(Msg::Scroll {
        column: DRAG_COL,
        row: DRAG_ROW,
        delta: SCROLL_LINES,
    });
    let scroll_before = app.active_chat().scroll_top();
    assert!(
        scroll_before < max_scroll,
        "scroll up should move scroll_top away from max_scroll"
    );

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        DRAG_COL,
        DRAG_ROW,
    ));

    app.update(Msg::Scroll {
        column: DRAG_COL,
        row: DRAG_ROW,
        delta: -SCROLL_LINES,
    });

    assert!(
        matches!(
            app.selection_state.as_ref().unwrap(),
            SelectionState::Dragging { .. }
        ),
        "scroll keeps dragging"
    );

    let (start, end) = app.selection_state.as_ref().unwrap().sel().normalized();
    let anchor_row = scroll_before + DRAG_ROW as u32;
    assert_eq!(start.row, anchor_row, "anchor keeps its doc row");
    assert_eq!(
        end.row,
        anchor_row + SCROLL_LINES as u32,
        "cursor re-projects by the scrolled lines"
    );
    assert_eq!(start.col, DRAG_COL, "anchor column is unchanged");
    assert_eq!(end.col, DRAG_COL, "cursor column is unchanged");

    make_pending_copy(&mut app);
    app.update(Msg::Scroll {
        column: DRAG_COL,
        row: DRAG_ROW,
        delta: -SCROLL_LINES,
    });
    assert!(
        app.selection_state.as_ref().unwrap().is_pending_copy(),
        "scroll preserves pending copy"
    );
}

#[test]
fn new_mouse_down_replaces_pending_copy_with_dragging() {
    let mut app = test_app();
    make_pending_copy(&mut app);

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 15, 15));
    assert!(matches!(
        app.selection_state.as_ref().unwrap(),
        SelectionState::Dragging { .. }
    ));
}

#[test]
fn pending_copy_ignores_drag_and_tick() {
    let mut app = test_app();
    make_pending_copy(&mut app);

    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 50, 50));
    assert!(app.selection_state.as_ref().unwrap().is_pending_copy());

    let _ = app.tick_edge_scroll();
    assert!(app.selection_state.as_ref().unwrap().is_pending_copy());
}

/// A middle press anchors, and every tick after it carries the view further
/// the further the pointer has wandered. Rows per tick, so no clock is needed.
#[test]
fn a_middle_press_scrolls_until_it_is_pressed_again() {
    let mut app = test_app();
    for index in 0..60 {
        app.main_chat().push_user_message(format!("line {index}"));
    }
    let _ = rendered(&mut app);
    let area = app
        .zones
        .find(SelectionZone::Messages)
        .expect(MISSING_ZONE)
        .area;
    app.active_chat().scroll_to_top();

    let origin = area.y + 2;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Middle),
        area.x + 1,
        origin,
    ));
    app.update(mouse_event(
        MouseEventKind::Moved,
        area.x + 1,
        area.bottom() - 1,
    ));
    for _ in 0..3 {
        assert_eq!(app.tick_autoscroll(), Dirty::YES, "{BAR_IGNORED}");
    }
    let reached = app.chats[0].scroll_top();
    assert!(reached > 0, "{BAR_IGNORED}");

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Middle),
        area.x + 1,
        origin,
    ));
    assert_eq!(app.tick_autoscroll(), Dirty::NO, "{BAR_IGNORED}");
    assert_eq!(app.chats[0].scroll_top(), reached, "{BAR_IGNORED}");
}

/// Parking the pointer on the origin has to hold the view still, or the
/// gesture would start moving the moment it was armed.
#[test]
fn autoscroll_holds_still_inside_its_dead_zone() {
    let mut app = test_app();
    for index in 0..60 {
        app.main_chat().push_user_message(format!("line {index}"));
    }
    let _ = rendered(&mut app);
    let area = app
        .zones
        .find(SelectionZone::Messages)
        .expect(MISSING_ZONE)
        .area;
    app.active_chat().scroll_to_top();

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Middle),
        area.x + 1,
        area.y + 4,
    ));

    assert_eq!(app.tick_autoscroll(), Dirty::NO, "{BAR_IGNORED}");
    assert_eq!(app.chats[0].scroll_top(), 0, "{BAR_IGNORED}");
}

#[test]
fn consumed_batch_renders_separate_grouped_user_bubbles() {
    let mut app = test_app();
    app.run_id = 1;
    start_queued_run(&mut app, 1);

    app.update(agent_msg(AgentEvent::QueueBatchConsumed {
        items: vec![
            caudra_agent::QueueConsumedItem {
                id: caudra_agent::QueueItemId::new(),
                message_id: None,
                text: "first".into(),
                images: Vec::new(),
            },
            caudra_agent::QueueConsumedItem {
                id: caudra_agent::QueueItemId::new(),
                message_id: None,
                text: "second".into(),
                images: Vec::new(),
            },
        ],
    }));

    assert_eq!(app.main_chat().message_count(), 2);
    assert_eq!(app.main_chat().message_at(0).unwrap().text, "first");
    assert_eq!(app.main_chat().message_at(1).unwrap().text, "second");
    assert_eq!(app.status, Status::Streaming);
}

#[test]
fn the_view_command_cycles_like_the_keybinding() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();

    app.execute_command(cmd("/view"), 0);
    assert_eq!(app.view, ViewMode::Auto);

    app.execute_command(cmd("/view"), 0);
    assert_eq!(app.view, ViewMode::Compact);

    app.execute_command(cmd("/view"), 0);
    assert_eq!(app.view, ViewMode::Expanded);
}

#[test]
fn view_toggle_is_reachable_from_lua() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    app.run_builtin(BuiltinAction::ViewToggle);
    assert_eq!(app.view, ViewMode::Auto);
}

#[test_case(CONTEXT_COMMAND, Some(false), None ; "summary")]
#[test_case(CONTEXT_UPPERCASE_COMMAND, Some(false), None ; "uppercase_command")]
#[test_case(CONTEXT_TRAILING_COMMAND, Some(false), None ; "summary_trailing_whitespace")]
#[test_case(CONTEXT_ALL_COMMAND, Some(true), None ; "all")]
#[test_case(CONTEXT_ALL_UPPERCASE_COMMAND, Some(true), None ; "case_insensitive_all")]
#[test_case(CONTEXT_ALL_TRAILING_COMMAND, Some(true), None ; "all_trailing_whitespace")]
#[test_case(CONTEXT_INVALID_COMMAND, None, Some(CONTEXT_USAGE) ; "invalid_args")]
#[test_case(CONTEXT_EXCESS_ARGS_COMMAND, None, Some(CONTEXT_USAGE) ; "excess_args")]
fn context_command_is_local_and_does_not_mutate_the_chat(
    command: &str,
    expected_expanded: Option<bool>,
    expected_flash: Option<&str>,
) {
    let mut app = test_app();
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(CONTEXT_EXISTING_MESSAGE.into()),
    );
    app.restore_display();
    let history_before = app.state.session.messages().to_vec();
    let display_count_before = app.main_chat().message_count();
    let display_text_before = app.main_chat().last_message_text().to_owned();

    let actions = type_and_submit(&mut app, command);

    assert!(actions.is_empty());
    assert_eq!(app.state.session.messages(), history_before.as_slice());
    assert_eq!(app.main_chat().message_count(), display_count_before);
    assert_eq!(app.main_chat().last_message_text(), display_text_before);
    assert_eq!(app.status_bar.flash_text(), expected_flash);
    let Some(expanded) = expected_expanded else {
        assert!(!app.context_modal.is_open());
        return;
    };
    assert!(app.context_modal.is_open());
    let frame = rendered(&mut app);
    let expected_title = if expanded {
        CONTEXT_EXPANDED_TITLE
    } else {
        CONTEXT_TITLE
    };
    assert!(frame.contains(expected_title.trim()), "frame={frame:?}");
    assert_eq!(
        frame.contains(CONTEXT_EXPANDED_TITLE.trim()),
        expanded,
        "frame={frame:?}"
    );
}

#[test]
fn fork_targets_every_display_source_with_user_before_and_other_items_inclusive() {
    let (_temp, _, _, mut app) = tempdir_app();
    let image = ImageSource::new(ImageMediaType::Png, Arc::from("aW1hZ2U="));
    let items = crate::history_items(&[
        Message::user_display_with_images(
            "expanded".into(),
            "editable".into(),
            vec![image.clone()],
        ),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::thinking("reason".into(), None),
                ContentBlock::Text {
                    text: "answer".into(),
                },
                ContentBlock::tool_use("call-1", "read", serde_json::json!({})),
            ],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: "result".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
    ]);
    let sources = [
        (DisplaySource::User(items[0].id), 0),
        (DisplaySource::Reasoning(items[1].id), 2),
        (DisplaySource::AssistantText(items[2].id), 3),
        (
            DisplaySource::ToolCall {
                id: items[3].id,
                result_id: Some(items[4].id),
            },
            5,
        ),
        (DisplaySource::ToolResult(items[4].id), 5),
    ];
    app.state.session_mut().replace_messages(items.clone());

    for (source, expected_len) in sources {
        let forked = app.fork_at(source).unwrap();
        assert_eq!(forked.session.messages(), &items[..expected_len]);
        if matches!(source, DisplaySource::User(_)) {
            let draft = forked.draft.unwrap();
            assert_eq!(draft.text, "editable");
            assert_eq!(draft.images.as_slice(), std::slice::from_ref(&image));
        } else {
            assert!(forked.draft.is_none());
        }
    }
}

#[test_case(false; "current_root_reply_applied_by_tick_not_render")]
#[test_case(true; "foreign_candidate_context_rejected")]
fn pattern_suggestions_are_polled_outside_rendering(foreign: bool) {
    let mut app = test_app();
    let project = app.permissions.project_cwd();
    let (request, requested) = flume::unbounded();
    let candidate = pattern_suggestion_candidate(if foreign {
        Path::new("/another/project")
    } else {
        &project
    });
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        let (reply, receiver) = flume::bounded(1);
        reply
            .send(Arc::new(PatternDiscoveryOutcome::Ready(
                test_pattern_discovery_report(vec![candidate.clone()]),
            )))
            .unwrap();
        request.send(project).unwrap();
        receiver
    })));
    assert_eq!(requested.try_recv().unwrap(), project);
    let backend = ratatui::backend::TestBackend::new(TEST_AREA.width, TEST_AREA.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    assert!(app.pending_pattern_suggestions.is_some());
    assert!(requested.is_empty());
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    assert!(app.pending_pattern_suggestions.is_none());
    assert_eq!(
        app.permissions.pattern_proposal_inventory().2.len(),
        usize::from(!foreign)
    );
    if foreign {
        let DiscoveryState::Complete(outcome) = app.permissions_picker.discovery_state() else {
            panic!("missing discovery failure")
        };
        assert!(matches!(
            outcome.as_ref(),
            PatternDiscoveryOutcome::Unavailable(PATTERN_INVALID_CONTEXT)
        ));
    }
    assert_eq!(app.poll_pattern_suggestions(), Dirty::NO);
}

#[test]
fn search_hover_outside_results_preserves_current_preview() {
    let mut app = test_app();
    for text in ["item zero", "item one", "item two"] {
        app.main_chat()
            .push(DisplayMessage::new(DisplayRole::Assistant, text.into()));
    }
    let _ = rendered(&mut app);
    app.run_builtin(BuiltinAction::Search);
    app.route_text_paste("item");
    let _ = rendered(&mut app);
    let row = app.search_modal.row_area(2).unwrap();

    app.update(mouse_event(MouseEventKind::Moved, row.x, row.y));
    let selected = app.search_modal.current_segment_index();
    app.update(mouse_event(
        MouseEventKind::Moved,
        row.x.saturating_sub(1),
        row.y,
    ));

    assert_eq!(app.search_modal.current_segment_index(), selected);
}

#[test]
fn a_leader_override_leaves_the_bare_key_alone() {
    let mut app = test_app();
    let probe = install_override_at(&mut app, KeyCode::Char('m'), KeyModifiers::NONE, true);

    app.update(Msg::Key(key(KeyCode::Char('m'))));

    assert!(probe.try_recv().is_none(), "{OVERRIDE_NOT_DISPATCHED}");
    assert_eq!(app.input_box.buffer.value(), "m");
}

#[test]
fn associated_control_shortcut_selects_before_generated_text_replaces_selection() {
    let mut app = test_app();
    app.input_box.buffer.insert_text(REPEAT_WORDS);
    app.update(associated_key(kb::SELECT_ALL.to_key_event(), Some("a")));
    assert_eq!(app.input_box.selected_text().as_deref(), Some(REPEAT_WORDS));
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    assert_eq!(app.input_box.expanded_text(), KEYBOARD_COMMIT);
}

#[test_case(open_search; "transcript_search")]
#[test_case(open_repeat_test_session_picker; "session_filter")]
#[test_case(open_command_modal; "command_filter")]
fn associated_text_updates_the_owning_filter(open: fn(&mut App)) {
    let mut app = test_app();
    open(&mut app);
    app.update(associated_key(key(KeyCode::Char('\'')), None));
    app.update(associated_key(
        key(KeyCode::Char('x')),
        Some(KEYBOARD_COMMIT),
    ));
    assert!(rendered_visible_text(&mut app).contains(KEYBOARD_COMMIT));
    assert!(app.input_box.is_empty());
}

#[test]
fn a_held_word_motion_keeps_crossing_words() {
    let mut app = test_app();
    app.update(Msg::Paste(REPEAT_WORDS.into()));
    let word_left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
    for _ in 0..2 {
        dispatch_reported_key(&mut app, word_left, KeyEventKind::Repeat);
    }
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), KeyEventKind::Repeat);
    assert_eq!(app.input_box.buffer.value(), REPEAT_WORDS_CARET_HOME);
}

/// A held selection chord keeps extending instead of stopping after the first
/// word: the field keymap reads Shift as extending, and a motion repeats.
#[test]
fn a_held_word_selection_keeps_extending() {
    let mut app = test_app();
    app.update(Msg::Paste(REPEAT_WORDS.into()));
    let extend_left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    for _ in 0..2 {
        dispatch_reported_key(&mut app, extend_left, KeyEventKind::Repeat);
    }
    assert_eq!(app.input_box.selected_text().as_deref(), Some(REPEAT_WORDS));
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn search_field_preserves_text_and_backspace_repeats(kind: KeyEventKind) {
    let mut app = test_app();
    open_search(&mut app);
    app.update(Msg::Paste(REPEAT_FIELD_TEXT.into()));
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    let extended = format!("{REPEAT_FIELD_TEXT}X");
    assert!(rendered(&mut app).contains(&extended));
    dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    let screen = rendered(&mut app);
    assert!(screen.contains(REPEAT_FIELD_TEXT));
    assert!(!screen.contains(&extended));
    assert!(dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Repeat).is_empty());
    assert!(app.search_modal.is_open());
    assert!(app.input_box.is_empty());
}

/// `carve` already tests the per-direction geometry; this pins the app wiring:
/// a split shrinks the chat while the status stays aligned to the main gutter.
/// Below is tested separately since it also hides the input box.
#[test_case(caudra_lua::Split::Above ; "above")]
#[test_case(caudra_lua::Split::Left ; "left")]
#[test_case(caudra_lua::Split::Right ; "right")]
fn non_below_split_reserves_band_and_keeps_status_aligned(dir: caudra_lua::Split) {
    let mut app = test_app();
    let (msg_before, _b, _s, _i, _sp) = app.layout_geometry(TEST_AREA);

    open_split_window(&mut app, dir);
    let (msg_after, _bottom, status_after, _input, splits) = app.layout_geometry(TEST_AREA);

    assert!(splits.rect(dir).is_some(), "split must reserve a band");
    assert!(
        msg_after.area() < msg_before.area(),
        "chat must shrink to make room for the split",
    );
    let footer_rows = crate::components::status_bar::height(TEST_AREA.height);
    assert_eq!(
        status_after,
        super::view::main_content_area(Rect::new(
            TEST_AREA.x,
            TEST_AREA.bottom() - footer_rows,
            TEST_AREA.width,
            footer_rows,
        )),
        "status bar stays aligned to the main gutter regardless of the split",
    );
}

/// Too short to spare a transcript row for a second footer row.
const SHORT_TERMINAL_ROWS: u16 = 12;

const MEDIUM_TERMINAL_ROWS: u16 = 24;

const FOOTER_EDGE_MSG: &str = "the footer must sit on the terminal's bottom edge";

/// Only the terminal's height picks the footer's rows, so nothing the footer
/// shows can move the composer above it.
#[test_case(TEST_AREA.height    => 3 ; "a_tall_terminal_gives_messages_a_row")]
#[test_case(MEDIUM_TERMINAL_ROWS => 2 ; "a_medium_terminal_splits_it")]
#[test_case(SHORT_TERMINAL_ROWS => 1 ; "a_short_terminal_keeps_one_row")]
fn the_footer_rows_follow_the_terminal_height(rows: u16) -> u16 {
    let area = Rect {
        height: rows,
        ..TEST_AREA
    };
    let (_msg, _bottom, status, _input, _splits) = test_app().layout_geometry(area);

    assert_eq!(status.bottom(), area.bottom(), "{FOOTER_EDGE_MSG}");
    status.height
}

#[test]
fn closing_split_restores_layout() {
    let mut app = test_app();
    let before = app.layout_geometry(TEST_AREA);

    open_split_window(&mut app, caudra_lua::Split::Below);
    app.float_mgr.close_all();

    let after = app.layout_geometry(TEST_AREA);
    assert_eq!(after, before, "closing the split restores the layout");
}

#[test]
fn permission_prompt_takes_bottom_precedence_over_below_split() {
    let mut app = test_app();
    open_split_window(&mut app, caudra_lua::Split::Below);
    open_split_window(&mut app, caudra_lua::Split::Left);
    open_split_window(&mut app, caudra_lua::Split::Above);
    app.permission_prompt.open(
        "perm-1".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["ls".into()],
        None,
    );

    let (_msg, _bottom, _status, _input, splits) = app.layout_geometry(TEST_AREA);
    assert!(
        splits.rect(caudra_lua::Split::Below).is_none(),
        "below split must yield the bottom area to an open permission prompt",
    );
    assert!(
        splits.rect(caudra_lua::Split::Left).is_some(),
        "the prompt must leave a left split untouched",
    );
    assert!(
        splits.rect(caudra_lua::Split::Above).is_some(),
        "the prompt must leave an above split untouched",
    );
}

const NOTICE_FILLER: &str = "x";

#[test]
fn automation_notice_text_is_cut_like_a_response_preview() {
    let notice = Notification::automation_notice(
        NOTICE_AUTOMATION,
        &NOTICE_FILLER.repeat(NOTIFICATION_PREVIEW_CHARS * 2),
    );

    assert_eq!(
        notice,
        Notification::AutomationNotice {
            automation: NOTICE_AUTOMATION.into(),
            text: NOTICE_FILLER.repeat(NOTIFICATION_PREVIEW_CHARS),
        }
    );
}

/// Dragging across a mention is how a reader copies the text around it, so it
/// must stay a selection.
#[test]
fn dragging_over_a_mention_selects_instead_of_opening() {
    let mut app = test_app();
    let (_dir, row, column) = transcript_mention(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        column + 5,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column + 5,
        row,
    ));

    assert!(!app.workbench.is_open(), "{MENTION_OPENED}");
    assert!(app.selection_state.is_some(), "{MENTION_ATE_SELECTION}");
}

/// Clicking away moves the caret out of the query, and the popup has no
/// business outliving it.
#[test]
fn clicking_the_composer_closes_the_commit_popup() {
    let mut app = test_app();

    commit_popup_at(&mut app, "landed in #a1b2");
    let (row, column) = screen_hit(&mut app, "landed in #a1b2");

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(!app.commit_popup.is_open(), "{COMMIT_POPUP_LINGERED}");
}

#[test]
fn arming_the_leader_shows_the_panel_and_types_nothing() {
    let mut app = test_app();

    assert!(app.update(Msg::Key(kb::LEADER.to_key_event())).is_empty());

    assert!(app.which_key.is_armed());
    assert_eq!(app.input_box.buffer.value(), "", "{CHORD_LEAKED}");
}

/// Wide enough that the panel lays its chords out in columns and none of the
/// ones these tests click is cut off.
const CHORD_PANEL_WIDTH: u16 = 200;

const CHORD_NOT_CLICKED: &str = "a click on a listed chord must run it as its key would";

const CHORD_NOT_LISTED: &str = "the panel must list the chord the test clicks";

fn arm_visible_leader(app: &mut App) {
    app.which_key = crate::components::which_key::WhichKey::new(Duration::ZERO);
    assert!(app.update(Msg::Key(kb::LEADER.to_key_event())).is_empty());
    rendered_wide(app, CHORD_PANEL_WIDTH);
}

#[test]
fn clicking_a_listed_chord_runs_it() {
    let mut app = test_app();
    arm_visible_leader(&mut app);
    let hit = app.which_key.hit(chord::MODEL_PICKER.to_key_event());
    assert_ne!(hit, Rect::default(), "{CHORD_NOT_LISTED}");

    click(&mut app, hit);

    assert!(app.model_picker.is_open(), "{CHORD_NOT_CLICKED}");
    assert!(!app.which_key.is_armed(), "{LEADER_STAYS_ARMED}");
    assert_eq!(app.input_box.buffer.value(), "", "{CHORD_LEAKED}");
}

#[test]
fn a_press_outside_the_panel_cancels_the_chord_silently() {
    let mut app = test_app();
    arm_visible_leader(&mut app);

    let actions = click(&mut app, Rect::default());

    assert!(actions.is_empty());
    assert!(!app.which_key.is_armed(), "{LEADER_STAYS_ARMED}");
    assert!(!app.any_overlay_open());
    assert_eq!(app.input_box.buffer.value(), "", "{CHORD_LEAKED}");
    assert_eq!(app.status_bar.flash_text(), None);
}

/// The workbench answers the pointer before every overlay but the leader, so
/// the click proves the panel is asked first.
#[test]
fn clicking_a_chord_over_the_workbench_runs_it() {
    let mut app = open_workbench();
    arm_visible_leader(&mut app);
    let hit = app.which_key.hit(chord::WORKBENCH.to_key_event());
    assert_ne!(hit, Rect::default(), "{CHORD_NOT_LISTED}");

    click(&mut app, hit);

    assert!(!app.workbench.is_open(), "{CHORD_NOT_CLICKED}");
    assert!(!app.which_key.is_armed(), "{LEADER_STAYS_ARMED}");
}

#[test]
fn a_sideways_wheel_over_prose_pans_nothing() {
    let mut app = test_app();
    app.chats[0].push(DisplayMessage::new(
        DisplayRole::Assistant,
        "just some prose".into(),
    ));
    let _ = rendered(&mut app);
    for row in 0..24 {
        app.update(mouse_event(MouseEventKind::ScrollRight, 5, row));
    }
    assert_eq!(app.chats[0].panned_diagram_count(), 0);
}

#[test]
fn the_workbench_command_opens_the_same_view() {
    let mut app = test_app();
    app.execute_command(cmd("/workbench"), 0);
    assert!(app.workbench.is_open(), "{WORKBENCH_OPENS}");
}
