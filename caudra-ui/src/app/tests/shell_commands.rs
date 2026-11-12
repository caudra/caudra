use super::*;
use test_case::test_case;

/// Built with the header's own formatter: these tests pin which tool gets the
/// usage, not how it is spelled (caudra-providers covers the spelling).
fn sub_usage_text() -> String {
    SUB_TOKENS.format_sum_cost(SUB_COST)
}

#[test]
fn subagent_turn_complete_updates_matching_parent_header_with_last_turn() {
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(agent_msg(tool_start("task2", "task")));

    app.update(sub_turn_complete());
    // The second turn's tokens differ, so a sum or a stale first turn would fail.
    let last = TokenUsage {
        input: 42,
        ..SUB_TOKENS
    };
    app.update(subagent_msg(
        turn_complete(last, "child-model", SUB_COST),
        TASK_ID,
        Some(SUBAGENT_NAME),
    ));

    let expected = last.format_sum_cost(SUB_COST.map(|cost| cost * 2.0));
    assert_eq!(
        app.chats[0].tool_turn_usage(TASK_ID),
        Some(expected.as_str())
    );
    assert_eq!(app.chats[0].tool_turn_usage("task2"), None);
}

#[test_case(false ; "plain_tool_takes_the_parent_turn")]
#[test_case(true  ; "subagent_stamp_is_not_overwritten")]
fn parent_turn_flush_stamps_the_last_unstamped_tool(subagent_ran: bool) {
    let mut app = streaming_app();
    app.update(main_turn());
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    if subagent_ran {
        app.update(sub_turn_complete());
    }

    app.update(agent_msg(tool_results_submitted()));

    let expected = if subagent_ran {
        sub_usage_text()
    } else {
        MAIN_TOKENS.format(MAIN_COST)
    };
    assert_eq!(
        app.chats[0].tool_turn_usage(TASK_ID),
        Some(expected.as_str())
    );
}

#[test]
fn tool_inside_subagent_chat_gets_its_turn_usage() {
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

    assert_eq!(
        app.chats[1].tool_turn_usage(TOOL_ID),
        Some(SUB_TOKENS.format(SUB_COST).as_str())
    );
}

#[test_case(KeyCode::Enter, Some(vec![vec![QUESTION_OPTION.to_owned()]]) ; "answered")]
#[test_case(KeyCode::Esc, None ; "dismissed")]
fn the_note_goes_to_the_agent_with_the_reply(code: KeyCode, answers: Option<Vec<Vec<String>>>) {
    let (mut app, replies) = noted_question_app();

    let actions = app.update(Msg::Key(key(code)));

    assert!(actions.is_empty(), "{EXPECT_RUN_LEFT_ALONE}");
    assert!(!app.question_form.is_open());
    assert_eq!(
        QuestionReply::decode(&replies.try_recv().unwrap()),
        QuestionReply {
            answers,
            note: QUESTION_NOTE_TEXT.into(),
        }
    );
}

const SECRET_CANARY: &str = "secret-canary-4711";

const SECRET_VARIABLE: &str = "CLOUDFLARE_API_TOKEN";

const SECRET_LEAKED: &str = "the secret must reach only the answer channel";

/// The main agent's run, waiting on its `request_secret` card.
fn secret_request_app() -> (App, PendingAnswer) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let answers = pending_answer(&mut app);
    app.update(agent_msg(AgentEvent::Question(Box::new(QuestionEvent {
        questions: vec![AskedQuestion {
            question: QUESTION_TEXT.into(),
            header: QUESTION_HEADER.into(),
            answer: AnswerKind::Secret {
                name: SECRET_VARIABLE.into(),
                placeholder: None,
                replaces: false,
            },
            ..AskedQuestion::default()
        }],
        ..QuestionEvent::default()
    }))));
    assert!(app.question_form.is_open());
    bind_answer(&mut app, &answers);
    (app, answers)
}

#[test]
fn a_secret_reaches_only_the_answer_channel() {
    let (mut app, answers) = secret_request_app();
    app.update(Msg::Paste(SECRET_CANARY.into()));
    assert!(
        !rendered(&mut app).contains(SECRET_CANARY),
        "{SECRET_LEAKED}"
    );

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.question_form.is_open());
    let SecretReply::Save { value, .. } = SecretReply::decode(&answers.try_recv().unwrap()) else {
        panic!("Enter saves the secret");
    };
    assert_eq!(value.expose(), SECRET_CANARY);
    assert!(app.input_box.is_empty(), "{SECRET_LEAKED}");
    assert!(
        !rendered(&mut app).contains(SECRET_CANARY),
        "{SECRET_LEAKED}"
    );
}

const CLEARED_GOAL_UNNAMED: &str = "a goal another controller clears is named as the tab clears it";

#[test]
fn a_goal_another_controller_clears_is_named() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    app.update(goal_announced(Some(GOAL_CONDITION)));
    app.state.goal.clear();

    app.update(goal_announced(None));

    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("Goal cleared: {GOAL_CONDITION}").as_str()),
        "{CLEARED_GOAL_UNNAMED}"
    );
}

#[derive(Default)]
struct TestRemoteControl(std::sync::Mutex<Vec<caudra_workspace::WorkspaceControlCommand>>);

#[async_trait::async_trait]
impl caudra_workspace::WorkspaceControlService for TestRemoteControl {
    async fn execute(
        &self,
        command: caudra_workspace::WorkspaceControlCommand,
    ) -> Result<String, WorkspaceError> {
        self.0.lock().unwrap().push(command);
        Ok("Remote control response".to_owned())
    }
}

#[test_case("status", true; "status")]
#[test_case("pending", true; "pending")]
#[test_case("reconnect", true; "reconnect")]
#[test_case("reconcile", true; "reconcile")]
#[test_case("acknowledge operation", false; "confirmation_required")]
#[test_case("acknowledge operation --accept-possible-effects", true; "confirmed")]
fn remote_ui_command_uses_the_dedicated_controller(args: &str, dispatched: bool) {
    let mut app = test_app();
    let original = remote_workspace_session();
    let control = Arc::new(TestRemoteControl::default());
    app.workspace_session = Some(
        WorkspaceSession::new(
            WorkspaceHandle::new(
                original.binding().authority().clone(),
                WorkspaceCapabilities::default(),
                WorkspaceServices {
                    control: Some(control.clone()),
                    ..Default::default()
                },
            )
            .unwrap(),
            original.binding().clone(),
            original.cursor().clone(),
        )
        .unwrap(),
    );
    let actions = app.execute_command(
        ParsedCommand {
            name: "/remote".into(),
            args: args.into(),
        },
        0,
    );
    let [Action::RemoteControl(args)] = actions.as_slice() else {
        panic!("expected dedicated control action");
    };
    let (tx, rx) = flume::bounded(1);
    super::shell::spawn_remote_control(app.workspace_session.clone(), args.clone(), tx);
    app.handle_shell_event(smol::block_on(rx.recv_async()).unwrap());
    assert_eq!(!control.0.lock().unwrap().is_empty(), dispatched);
}

#[test]
fn reserved_shell_survives_parent_done_until_shell_done() {
    let mut app = streaming_app_with_history();
    let id = app.shell.reserve_id();

    app.update(done_event());
    assert!(app.shell.active_ids().contains(&id));

    app.handle_shell_event(shell::ShellEvent::Start {
        id: id.clone(),
        command: "true".into(),
    });
    assert_eq!(app.chats[0].in_progress_count(), 1);
    app.handle_shell_event(shell::ShellEvent::Done {
        id: id.clone(),
        command: "true".into(),
        output: String::new(),
        is_error: false,
        visible: false,
        max_output_lines: 10,
        max_output_bytes: 1_024,
    });
    assert_eq!(app.chats[0].in_progress_count(), 0);
    assert!(!app.shell.active_ids().contains(&id));
}

#[test]
fn active_shell_survives_agent_error_while_agent_and_child_tools_fail() {
    let mut app = streaming_app_with_history();
    let shell_id = app.shell.reserve_id();
    app.handle_shell_event(shell::ShellEvent::Start {
        id: shell_id.clone(),
        command: "true".into(),
    });
    app.update(agent_msg(AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: "agent-tool".into(),
        effect: ToolEffect::Unknown,
        tool: "read".into(),
        summary: "reading".into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
        early: false,
    }))));
    app.update(subagent_msg(
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: "child-tool".into(),
            effect: ToolEffect::Unknown,
            tool: "read".into(),
            summary: "reading".into(),
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            render_header: None,
            early: false,
        })),
        "task1",
        Some("research"),
    ));

    app.update(agent_msg(AgentEvent::Error {
        message: "provider overloaded".into(),
    }));

    assert_eq!(app.chats[0].in_progress_count(), 1);
    assert_eq!(app.chats[1].in_progress_count(), 0);
    assert!(app.chats[1].is_finished());

    app.handle_shell_event(shell::ShellEvent::Done {
        id: shell_id.clone(),
        command: "true".into(),
        output: String::new(),
        is_error: false,
        visible: false,
        max_output_lines: 10,
        max_output_bytes: 1_024,
    });
    assert_eq!(app.chats[0].in_progress_count(), 0);
    assert!(!app.shell.active_ids().contains(&shell_id));
}

#[test]
fn main_shell_exclusion_does_not_protect_same_id_in_child_chat() {
    let mut app = streaming_app_with_history();
    let id = app.shell.reserve_id();
    app.handle_shell_event(shell::ShellEvent::Start {
        id: id.clone(),
        command: "true".into(),
    });
    app.update(subagent_msg(
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: id.clone(),
            effect: ToolEffect::Unknown,
            tool: "read".into(),
            summary: "reading".into(),
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            render_header: None,
            early: false,
        })),
        "task1",
        Some("research"),
    ));

    app.update(done_event());

    assert_eq!(app.chats[0].in_progress_count(), 1);
    assert_eq!(app.chats[1].in_progress_count(), 0);
    assert!(app.chats[1].is_finished());
}

#[test]
fn toggling_back_before_sending_asks_for_the_first_model_again() {
    let mut app = test_app();
    let plan_model = app.state.model.clone();
    app.prefs.select_model(StoredMode::Plan, &plan_model.spec());
    app.prefs.select_model(StoredMode::Build, OTHER_MODEL_SPEC);

    tab(&mut app);
    app.select_model(&other_model());
    let actions = tab(&mut app);

    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(
        asked_for(&actions),
        Some(plan_model.spec().as_str()),
        "{MODEL_UNASKED}"
    );
}
