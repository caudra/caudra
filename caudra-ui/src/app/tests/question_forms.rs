use super::*;
use test_case::test_case;

const ARM_ROUTE_MSG: &str =
    "a press routed through the real mouse path arms the window it landed in";

const ARM_WHEEL_MSG: &str = "an armed window takes the wheel that follows the press";

const FOLLOWING_FOOTER: &str = "following";

const PAUSED_FOOTER: &str = "below";

/// Positive is towards the start of the body, as everywhere else.
const CARD_WHEEL_NOTCHES: i32 = 3;

/// The reported defect: pressing inside a card's window did not arm it, so the
/// wheel still went to the transcript. Every panel-level arming test calls the
/// panel directly and so cannot see the routing, which is where it broke.
///
/// Touch is the case that was actually broken and is covered here too: a tap
/// reports no held drag, so `selection_state` never becomes `Dragging` and the
/// whole release-side click dispatch is skipped. Arming therefore has to
/// happen on the press.
#[test_case(false ; "mouse")]
#[test_case(true ; "touch")]
fn a_press_in_a_card_window_arms_it_for_the_wheel(touch: bool) {
    caudra_workbench::scroll::set_touch(touch);
    let mut app = app_with_scroll_card();
    let before = rendered(&mut app);
    assert!(
        before.contains(FOLLOWING_FOOTER),
        "{ARM_ROUTE_MSG}: {before:?}"
    );
    let (column, row) = card_window_cell(&mut app);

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
    assert!(app.chats[0].armed_card_key().is_some(), "{ARM_ROUTE_MSG}");

    app.update(Msg::Scroll {
        column,
        row,
        delta: CARD_WHEEL_NOTCHES,
    });
    let after = rendered(&mut app);
    assert!(after.contains(PAUSED_FOOTER), "{ARM_WHEEL_MSG}: {after:?}");
    caudra_workbench::scroll::set_touch(false);
}

#[test]
fn peer_manager_captures_wheel_above_a_question_that_arrives_later() {
    let mut app = test_app();
    app.open_peer_manager(PeerView::Sessions);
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
    rendered(&mut app);
    let (_, bottom, ..) = app.layout_geometry(TEST_AREA);
    let position = (bottom.y..bottom.bottom())
        .flat_map(|row| (bottom.x..bottom.right()).map(move |column| Position::new(column, row)))
        .find(|position| {
            app.peer_manager.contains(*position) && app.question_form.contains(*position)
        })
        .unwrap();
    let render_question = |app: &mut App| {
        let mut terminal =
            Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
        terminal
            .draw(|frame| app.question_form.view(frame, bottom))
            .unwrap();
        buffer_text(terminal.backend().buffer())
    };
    let before = render_question(&mut app);
    for delta in [EDGE_SCROLL_LINES, -EDGE_SCROLL_LINES] {
        assert!(
            app.update(Msg::Scroll {
                column: position.x,
                row: position.y,
                delta,
            })
            .is_empty()
        );
        assert_eq!(render_question(&mut app), before);
    }
    assert!(app.peer_manager.is_open());
    assert!(app.question_form.is_open());
}

#[test_case(false; "question")]
#[test_case(true; "permission")]
fn remote_answer_notices_name_the_controller_without_the_answer(permission: bool) {
    use caudra_agent::types::Answerer;

    const LABEL: &str = "Firefox on Android";
    const REQUEST: &str = "remote-question";
    let mut app = test_app();
    let by = Answerer::Controller {
        label: LABEL.into(),
    };
    let event = if permission {
        AgentEvent::PermissionRequestResolved {
            request_id: REQUEST.into(),
            source_request_id: REQUEST.into(),
            by: Some(by),
        }
    } else {
        AgentEvent::QuestionResolved {
            request_id: REQUEST.into(),
            by,
        }
    };
    app.update(agent_msg(event));
    let action = if permission {
        super::REMOTE_PERMISSION_ANSWER
    } else {
        super::REMOTE_QUESTION_ANSWER
    };
    let expected = format!("{action} in ADE · {LABEL}");
    assert!(notice_texts(&mut app).contains(&expected));
}

#[test]
fn continuation_reuses_stable_task_chat_and_new_parent_tool_id() {
    const FIRST_TOOL_ID: &str = "tool-first";
    const NEXT_TOOL_ID: &str = "tool-next";
    const CONTINUED_PROMPT: &str = "check the failing test now";

    let mut app = test_app();
    app.run_id = 1;
    let mut first = subagent_info(FIRST_TOOL_ID, RESEARCH_NAME);
    first.task_id = TASK_ID.into();
    first.prompt = Some("inspect the tests".into());
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta {
            text: "first result".into(),
        },
        first,
    ));
    close_subagent_transcript(&mut app, TASK_ID);
    finish_subagent(&mut app, FIRST_TOOL_ID, false);
    assert!(app.chats[1].is_finished());

    let mut continued = subagent_info(NEXT_TOOL_ID, RESEARCH_NAME);
    continued.task_id = TASK_ID.into();
    continued.prompt = Some(CONTINUED_PROMPT.into());
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta {
            text: "continued result".into(),
        },
        continued,
    ));

    assert_eq!(app.chats.len(), 2);
    assert!(!app.chats[1].is_finished());
    assert_eq!(
        app.parent_task_ids.get(NEXT_TOOL_ID).map(String::as_str),
        Some(TASK_ID)
    );
    assert!(
        (0..app.chats[1].message_count()).any(|idx| {
            app.chats[1]
                .message_at(idx)
                .is_some_and(|message| message.text == CONTINUED_PROMPT)
        }),
        "continued prompt missing from reused chat"
    );

    close_subagent_transcript(&mut app, TASK_ID);
    finish_subagent(&mut app, NEXT_TOOL_ID, false);
    assert!(app.chats[1].is_finished());
}

const QUESTION_ANSWER_HEAD: char = '>';

/// An answer being typed keeps `Home` and `End` for its caret, while the page
/// keys go on moving the transcript behind the form.
#[test]
fn an_answer_being_typed_keeps_home_and_end() {
    let mut app = question_app();
    let _ = rendered(&mut app);
    app.update(Msg::Key(key(KeyCode::Down)));
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.question_form.text_input_active());
    app.update(Msg::Paste(QUESTION_ANSWER.into()));
    app.active_chat().enable_auto_scroll();

    app.update(Msg::Key(kb::DOC_TOP.to_key_event()));
    assert!(app.chats[0].auto_scroll(), "Home stays with the answer");
    app.update(Msg::Key(key(KeyCode::Char(QUESTION_ANSWER_HEAD))));
    assert!(rendered(&mut app).contains(&format!("{QUESTION_ANSWER_HEAD}{QUESTION_ANSWER}")));

    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    assert!(
        !app.chats[0].auto_scroll(),
        "PageUp still moves the transcript"
    );
    assert!(app.question_form.text_input_active());
}

/// The keys the form owns must not be handed over with them.
#[test]
fn the_form_still_answers_its_own_keys() {
    let mut app = question_app();
    let _ = rendered(&mut app);

    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(
        !app.question_form.is_open(),
        "Enter picks the option under the cursor and answers"
    );
}

/// Dismissing hands the tool a reply it reads as a refusal, so the agent has
/// something to go on and carries on with it.
#[test]
fn escape_dismisses_the_question_without_stopping_the_run() {
    let mut app = question_app();
    let _ = rendered(&mut app);

    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(actions.is_empty(), "{EXPECT_RUN_LEFT_ALONE}");
    assert!(!app.question_form.is_open());
}

/// Cancelling sends nothing back, so nothing moves until the user does.
#[test]
fn ctrl_c_on_a_question_cancels_the_run() {
    let mut app = question_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let _ = rendered(&mut app);

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert!(matches!(
        actions.as_slice(),
        [Action::CancelAgent { run_id: 1 }]
    ));
    assert!(!app.question_form.is_open());
}

#[test_case(false; "main_agent")]
#[test_case(true; "subagent")]
fn a_non_ui_answer_closes_only_its_id_keyed_question(subagent: bool) {
    use caudra_agent::AnswerBroker;
    use caudra_agent::types::Answerer;

    const CONTROLLER: &str = "another controller";
    let mut app = if subagent {
        app_with_subagent_id(TASK_ID)
    } else {
        test_app()
    };
    app.status = Status::Streaming;
    app.run_id = 1;
    let broker = Arc::new(AnswerBroker::default());
    app.answers = Some(Arc::clone(&broker));
    let (tx, events) = flume::unbounded();
    let sender = caudra_agent::EventSender::new(tx, app.run_id);
    let question = smol::block_on(broker.ask(
        &sender,
        QuestionEvent {
            questions: vec![AskedQuestion {
                question: QUESTION_TEXT.into(),
                ..AskedQuestion::default()
            }],
            ..QuestionEvent::default()
        },
    ));
    let mut envelope = events.recv().unwrap();
    if subagent {
        envelope.subagent = Some(subagent_info(TASK_ID, RESEARCH_NAME));
    }
    app.update(Msg::Agent(Box::new(envelope)));
    assert!(app.question_form.is_open());
    app.update(agent_msg(AgentEvent::QuestionResolved {
        request_id: AUTH_REQUEST.into(),
        by: Answerer::User,
    }));
    assert!(app.question_form.is_open());
    assert!(broker.answer_as(
        question.request_id(),
        QUESTION_DISMISSED_REPLY.into(),
        Answerer::Controller {
            label: CONTROLLER.into()
        }
    ));
    app.update(Msg::Agent(Box::new(events.recv().unwrap())));
    assert!(!app.question_form.is_open());
    assert!(app.question_subagent.is_none());
    assert_eq!(
        smol::block_on(question.recv_async()).unwrap(),
        QUESTION_DISMISSED_REPLY
    );
    assert!(!broker.answer(question.request_id(), QUESTION_DISMISSED_REPLY.into()));
}

#[test_case(key(KeyCode::Enter), QUESTION_ACCEPTED_REPLY ; "accept")]
#[test_case(kb::QUESTION_DECLINE.to_key_event(), QUESTION_DECLINED_REPLY ; "decline")]
#[test_case(key(KeyCode::Esc), QUESTION_DISMISSED_REPLY ; "dismiss")]
fn a_server_request_is_answered_with_its_reply(press: KeyEvent, reply: &str) {
    let (mut app, answers) = server_request_app();

    let actions = app.update(Msg::Key(press));

    assert!(actions.is_empty(), "{EXPECT_RUN_LEFT_ALONE}");
    assert!(!app.question_form.is_open());
    assert_eq!(answers.try_recv().unwrap(), reply);
}

#[test]
fn dismissing_in_one_session_hides_the_banner_in_every_session() {
    let (mut first, notice) = announced(app_without_splash);
    let mut second = app_without_splash();
    second.update_notice = Arc::clone(&notice);
    let _ = second.tick();
    assert!(
        rendered(&mut second).contains(UPDATE_HEADLINE),
        "{BANNER_MISSING}"
    );

    first.execute_command(cmd(DISMISS_UPDATE_COMMAND), 0);
    assert_eq!(first.status_bar.flash_text(), None);
    assert_eq!(second.tick(), Dirty::YES, "{OWED}");
    for app in [&mut first, &mut second] {
        let _ = app.tick();
        assert!(
            !rendered(app).contains(UPDATE_HEADLINE),
            "{BANNER_RETURNED}"
        );
    }
}

const GAP_CALL: &str = "unrecorded-call";

const GAP_REASON: &str = "a workspace quota is exhausted";

const GAP_UNSAVED: &str = "a call that ran unrecorded must stay on the session it changed";

/// A gap outlives the run that hit it: a file revert of that session later
/// leaves the call's changes in place, and has to be able to say so.
#[test_case(true ; "the_first_gap_is_told")]
#[test_case(false ; "a_later_gap_is_only_kept")]
fn an_unrecorded_call_is_kept_with_its_session(notice: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(FIRST_TURN_PROMPT.into()),
    );
    let gap = UnrecordedCall {
        at: ItemId::generate(),
        call_id: GAP_CALL.into(),
        reason: GAP_REASON.into(),
    };
    let told = format!("{UNRECORDED_MSG}: {GAP_REASON}");

    let actions = app.update(agent_msg(AgentEvent::Unrecorded {
        gap: gap.clone(),
        notice,
    }));

    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text(), notice.then_some(told.as_str()));
    app.checkpoint();
    let id = app.state.session.id;
    drain_writer(app, writer);
    assert_eq!(
        AppSession::load(id, &dir).unwrap().meta.unrecorded,
        [gap],
        "{GAP_UNSAVED}"
    );
}

#[test]
fn fork_selects_the_subagent_history_version_on_its_branch() {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user("delegate".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "task-root",
                "task",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "task-root".into(),
                content: "first".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
        Message::user("continue".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "continuation-call",
                "task",
                serde_json::json!({ "task_id": "task-root" }),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "continuation-call".into(),
                content: "second".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
    ]);
    let first = crate::history_items(&[Message::user("first transcript".into())]);
    let second = crate::history_items(&[Message::user("continued transcript".into())]);
    let session = app.state.session_mut();
    session.replace_messages(items.clone());
    session.set_subagent_history(
        "task-root".into(),
        first.clone(),
        Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
    );
    session.set_subagent_history(
        "continuation-call".into(),
        second.clone(),
        Some(caudra_storage::sessions::StoredSubagentTaskSpec::version()),
    );

    let before_continuation = app
        .fork_at(DisplaySource::ToolCall {
            id: items[1].id,
            result_id: Some(items[2].id),
        })
        .unwrap();
    let after_continuation = app
        .fork_at(DisplaySource::ToolCall {
            id: items[4].id,
            result_id: Some(items[5].id),
        })
        .unwrap();

    assert_eq!(
        before_continuation.session.subagent_messages()["task-root"].as_ref(),
        &first
    );
    assert_eq!(
        after_continuation.session.subagent_messages()["task-root"].as_ref(),
        &second
    );
    assert!(
        after_continuation
            .session
            .subagent_messages()
            .contains_key("continuation-call")
    );
}

fn auth_retry_enter(app: &mut App) -> Vec<Action> {
    app.update(Msg::Key(key(KeyCode::Enter)))
}

fn auth_retry_type_then_enter(app: &mut App) -> Vec<Action> {
    type_and_submit(app, "ignored")
}

#[test_case(auth_retry_enter          ; "bare_enter")]
#[test_case(auth_retry_type_then_enter ; "typed_text_then_enter")]
fn auth_retry_sends_empty_answer(submit: fn(&mut App) -> Vec<Action>) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let rx = pending_answer(&mut app);

    app.update(agent_msg(AgentEvent::AuthRequired {
        request_id: rx.request_id().to_owned(),
        refused: None,
    }));
    assert_eq!(
        app.pending_input,
        PendingInput::AuthRetry {
            waiters: HashMap::from([(None, rx.request_id().to_owned())])
        }
    );

    let actions = submit(&mut app);
    assert!(actions.is_empty());
    assert_eq!(app.pending_input, PendingInput::None);
    assert_eq!(rx.try_recv().unwrap(), "");
}

#[test]
fn a_reauth_answer_from_another_controller_clears_the_retry_prompt() {
    let mut app = streaming_app();
    let broker = Arc::new(AnswerBroker::default());
    app.answers = Some(Arc::clone(&broker));
    let (tx, events) = flume::unbounded();
    let pending = broker.register(
        &caudra_agent::EventSender::new(tx, app.run_id),
        |request_id| AgentEvent::AuthRequired {
            request_id,
            refused: None,
        },
    );
    app.update(Msg::Agent(Box::new(events.recv().unwrap())));
    assert!(matches!(app.pending_input, PendingInput::AuthRetry { .. }));

    assert!(broker.answer(pending.request_id(), String::new()));
    app.update(Msg::Agent(Box::new(events.recv().unwrap())));

    assert_eq!(app.pending_input, PendingInput::None);
    assert_eq!(pending.try_recv().unwrap(), "");
}

#[test]
fn mcp_toggle_dispatches_action() {
    let mut app = test_app();
    app.mcp_picker = McpPicker::new(
        McpSnapshotReader::from_snapshot(McpSnapshot {
            infos: vec![McpServerInfo {
                name: "test-srv".into(),
                transport_kind: "stdio",
                tool_count: 2,
                prompt_count: 0,
                status: McpServerStatus::Running,
                config_path: PathBuf::from("/tmp/config.toml"),
                url: None,
                oauth: None,
                resolved_addresses: Vec::new(),
                review: McpReviewSummary {
                    command: Some(vec!["test-server".into()]),
                    url: None,
                    config_source: McpConfigSource::Runtime,
                    environment_names: vec![],
                    project_env_names: vec![],
                    header_names: vec![],
                },
                kind: None,
                discovery: None,
            }],
            prompts: vec![],
            resources: Vec::new(),
            pids: vec![],
            generation: 0,
        }),
        McpConfigErrors::new(PathBuf::new()),
    );
    app.execute_command(cmd("/mcp"), 0);

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(matches!(
        &actions[0],
        Action::ToggleMcp(name, false) if name == "test-srv"
    ));
}

#[test]
fn a_remote_aside_streams_to_every_client_under_its_asker() {
    let (mut app, script) = btw_scripted_app();
    let received = attach_aside_client(&app);
    let controller = remote_controller();
    let AsideAdmission::Started { run_id, .. } = aside_asked_by(
        &mut app,
        None,
        AsidePrompt::Question(BTW_QUESTION.into()),
        Some(controller.clone()),
    ) else {
        panic!("{BTW_NOT_SENT}")
    };
    assert!(btw_window_notices(&app).contains(&format!("{ASKED_FROM_PREFIX}{REMOTE_ASKER}")));
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();

    let published = published_asides(&received);
    let thread_id = app.btw.thread().unwrap().id;
    assert!(published.iter().all(|event| event.aside_id == run_id
        && event.thread_id == thread_id
        && event.task_id.is_none()
        && event.controller.as_ref() == Some(&controller)));
    let changes: Vec<_> = published.into_iter().map(|event| event.change).collect();
    assert_eq!(
        changes.first(),
        Some(&AsideChange::Started {
            question: BTW_QUESTION.into()
        })
    );
    assert!(changes.contains(&AsideChange::Update {
        delta: AsideDelta::Text {
            text: BTW_ANSWER.into()
        }
    }));
    let Some(AsideChange::Ended { end }) = changes.last() else {
        panic!("{BTW_NOT_ENDED}")
    };
    assert_eq!(end.outcome, AsideOutcome::Answered);
    assert_eq!(end.answer.as_deref(), Some(BTW_ANSWER));
}

/// Two sides ask one conversation at once: the first one in runs, the other
/// is refused, and clients hear of the run that started only.
#[test_case(true; "screen_first")]
#[test_case(false; "remote_first")]
fn asking_at_once_runs_only_the_first_question(screen_first: bool) {
    let mut app = btw_ready_app();
    let received = attach_aside_client(&app);
    let remote_ask = |app: &mut App| {
        aside_asked_by(
            app,
            None,
            AsidePrompt::Question(BTW_FOLLOW_UP.into()),
            Some(remote_controller()),
        )
    };
    if screen_first {
        app.start_btw(BTW_QUESTION.into());
        assert!(matches!(remote_ask(&mut app), AsideAdmission::Busy));
        assert_eq!(btw_input(&app), "");
    } else {
        assert!(matches!(
            remote_ask(&mut app),
            AsideAdmission::Started { .. }
        ));
        app.start_btw(BTW_QUESTION.into());
    }
    let first = (!screen_first).then(|| REMOTE_ASKER.to_owned());
    assert_eq!(started_by(&published_asides(&received)), [first]);
    assert!(app.btw.is_running());
}

fn btw_window_notices(app: &App) -> Vec<String> {
    app.btw.window().map_or_else(Vec::new, |window| {
        let chat = window.chat();
        (0..chat.message_count())
            .filter_map(|i| chat.message_at(i))
            .filter(|m| m.role == DisplayRole::Notice)
            .map(|m| m.text.clone())
            .collect()
    })
}

const BTW_NOT_ENDED: &str = "a published side question must end";

const SWEEP_ANSWERED: &str = "a sweep over an option must copy it and answer nothing";

#[test_case(false; "transcript")]
#[test_case(true; "workbench")]
fn a_sweep_over_a_question_option_copies_it_and_answers_nothing(workbench: bool) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let answers = pending_answer(&mut app);
    open_question(&mut app);
    bind_answer(&mut app, &answers);
    if workbench {
        app.execute_command(cmd("/workbench"), 0);
        assert!(app.workbench.is_open());
    }
    let from = drawn_cell(&mut app, QUESTION_TEXT);
    let (column, row) = drawn_cell(&mut app, QUESTION_OPTION);

    sweep_app(
        &mut app,
        from,
        (column + QUESTION_OPTION.width() as u16, row),
    );

    assert_selection_copied(&app);
    assert!(app.question_form.is_open(), "{SWEEP_ANSWERED}");
    assert_eq!(
        answers.try_recv(),
        Err(TryRecvError::Empty),
        "{SWEEP_ANSWERED}"
    );
}

#[test]
fn a_leader_override_answers_the_chord_and_shadows_the_builtin() {
    let mut app = test_app();
    let probe = install_override_at(
        &mut app,
        chord::MODEL_PICKER.code,
        chord::MODEL_PICKER.modifiers,
        true,
    );

    let actions = press_chord(&mut app, chord::MODEL_PICKER);

    assert!(actions.is_empty());
    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert!(!app.model_picker.is_open(), "{OVERRIDE_DISPATCHED}");
}

#[test]
fn associated_text_edits_the_question_answer_not_the_composer() {
    let mut app = test_app();
    open_question(&mut app);
    app.update(associated_key(key(KeyCode::Down), None));
    app.update(associated_key(key(KeyCode::Enter), None));
    assert!(app.question_form.text_input_active());
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    assert!(rendered_visible_text(&mut app).contains(KEYBOARD_COMMIT));
    assert!(app.input_box.is_empty());
}

#[test_case(KeyCode::BackTab; "legacy_backtab")]
#[test_case(KeyCode::Tab; "enhanced_shift_tab")]
fn associated_shift_tab_navigates_questions_backward(code: KeyCode) {
    let mut app = test_app();
    app.question_form.open(
        [QUESTION_TEXT, QUESTION_BTW_REPLACEMENT]
            .into_iter()
            .map(|question| AskedQuestion {
                question: question.into(),
                header: QUESTION_HEADER.into(),
                options: vec![QuestionOption {
                    label: QUESTION_OPTION.into(),
                    description: String::new(),
                }],
                multiple: false,
                ..Default::default()
            })
            .collect(),
        None,
    );
    let first = rendered_question(&mut app);
    app.update(associated_key(key(KeyCode::Tab), None));
    assert_ne!(rendered_question(&mut app), first);
    app.update(associated_key(
        KeyEvent::new(code, KeyModifiers::SHIFT),
        None,
    ));
    assert_eq!(rendered_question(&mut app), first);
    assert!(app.question_form.is_open());
    assert!(app.input_box.is_empty());
}

#[test_case(Status::Idle; "idle_question")]
#[test_case(Status::Streaming; "streaming_question")]
fn pane_status_question_form_requires_a_decision(status: Status) {
    let mut app = test_app();
    app.status = status;
    app.question_form.open(
        vec![AskedQuestion {
            question: QUESTION_TEXT.into(),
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
    assert_eq!(
        app.pane_status().state,
        PaneState::Blocked(Some(BlockKind::Question)),
        "{PROGRAM_STATUS_DECISION}"
    );
    app.question_form.close();
    assert_eq!(
        app.pane_status().state,
        if app.status == Status::Streaming {
            PaneState::Working
        } else {
            PaneState::Idle
        }
    );
}

#[test]
fn pane_status_secret_form_waits_for_a_secret() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.question_form.open(
        vec![AskedQuestion {
            question: QUESTION_TEXT.into(),
            header: QUESTION_HEADER.into(),
            answer: AnswerKind::Secret {
                name: QUESTION_HEADER.into(),
                placeholder: None,
                replaces: false,
                space: None,
            },
            ..Default::default()
        }],
        None,
    );

    let status = app.pane_status();

    assert_eq!(status.state, PaneState::Blocked(Some(BlockKind::Secret)));
    assert_eq!(status.label.as_deref(), Some(SECRET_BLOCKER));
}
