use super::*;
use caudra_agent::ProviderStall;
use caudra_config::limits::{Blocked, LimitPart, ModelUse};
use caudra_config::spaces::SpaceContext;
use caudra_terminal_host::status::StallCause;
use test_case::test_case;

const TODO_NEXT_CALL: &str = "sticky-todo-next-call";

const OTHER_TASK_ID: &str = "task2";

const TODO_PANEL_WIDTH: u16 = 120;

const LATE_MODEL_SPEC: &str = "zai/glm-5";

const BACKOFF_SLEPT: &str = "a backgrounded task's countdown has to keep the loop awake";

const TOOLS_COMMAND: &str = "/tools";

const TOOLS_UPPERCASE_COMMAND: &str = "/TOOLS";

const TOOLS_EXCESS_ARGS_COMMAND: &str = "/tools all";

const SKILLS_COMMAND: &str = "/skills";

const SKILLS_EXCESS_ARGS_COMMAND: &str = "/skills all";

/// Hands back the slot providers publish their model lists into, since the app
/// keeps no handle to it once the picker owns it.
fn app_with_model_slot() -> (App, Arc<ArcSwapOption<Vec<String>>>) {
    let models = Arc::new(ArcSwapOption::empty());
    let mut app = test_app();
    app.model_picker = ModelPicker::new(Arc::clone(&models));
    (app, models)
}

fn subagent_msg_with_prompt(
    event: AgentEvent,
    parent_id: &str,
    name: Option<&str>,
    prompt: Option<&str>,
) -> Msg {
    let mut info = subagent_info(parent_id, name.unwrap_or("Agent"));
    info.prompt = prompt.map(String::from);
    Msg::Agent(Box::new(Envelope {
        task: None,
        event,
        subagent: Some(info),
        run_id: 1,
    }))
}

#[test]
fn tools_preview_task_uses_own_mode_and_audience() {
    let mut app = priced_subagent_app();
    let store = ContextStore::new();
    let mut snapshot = context_snapshot(TASK_CONTEXT_SPEC, CHAT_CONTEXT_WINDOW);
    snapshot.mode = AgentMode::ReadOnly;
    snapshot.audience = ToolAudience::GENERAL_SUB;
    store
        .publisher(ContextKey::task(TASK_ID))
        .publish(snapshot.clone());
    app.context_store = Some(store);
    app.execute_tools();
    for mode in [Mode::Plan, Mode::Build] {
        app.state.mode = mode;
        assert_eq!(app.poll_tools_snapshot(), Dirty::NO);
        assert_eq!(app.tools_snapshot.get(), Some(&snapshot));
        assert_eq!(app.tools_basis, "Task · Read-only");
    }
}

#[test_case(false; "report_after_final_answer")]
#[test_case(true; "stop_suppresses_report")]
fn normal_done_keeps_background_continuation_eligible(stopped: bool) {
    const REPORT: &str = "The audit found a missing validation check.";
    const FINAL: &str = "Implementation is ready; the audit is still running.";
    let mut app = streaming_app();
    app.main_chat()
        .push(DisplayMessage::new(DisplayRole::Assistant, FINAL.into()));
    end_turn(&mut app);
    assert_eq!(app.status, Status::Idle);
    assert!(app.state.goal.status().is_none());
    let run_id = app.run_id;
    if stopped {
        app.handle_cancel();
        assert!(app.cancelling_run.is_none());
    }
    let observation = Message::observation(REPORT.into());
    let actions = app.start_mailbox_run(vec![observation.clone()], StartedBy::Mailbox);
    if stopped {
        assert!(actions.is_empty());
        assert!(app.automatic_wakes_suppressed);
        type_and_submit(&mut app, REPORT);
        assert!(!app.automatic_wakes_suppressed);
    } else {
        assert_eq!(app.run_id, run_id + 1);
        assert!(matches!(actions.as_slice(), [Action::SendMessage(input)]
            if input.message.is_empty() && input.preamble.len() == 1 && input.preamble[0].first_text_content() == observation.first_text_content()));
        assert_eq!(app.main_chat().last_message_text(), FINAL);
        app.update(agent_msg_with_run_id(done(), app.run_id));
        assert!(
            !app.start_mailbox_run(
                vec![Message::observation(REPORT.into())],
                StartedBy::Mailbox
            )
            .is_empty()
        );
    }
}

/// The main agent rests while a task works, so `Enter` would queue the prompt
/// and the guide and replace chords must take it too.
fn idle_app_with_working_task() -> App {
    let mut app = app_with_subagent();
    app.status = Status::Idle;
    app.input_box.set_input(ADMISSION_WHILE_TASKS_RUN.into());
    app
}

#[test]
fn the_steer_chord_guides_while_tasks_run() {
    let mut app = idle_app_with_working_task();

    let actions = press_chord(&mut app, chord::STEER_PROMPT);

    assert!(actions.is_empty());
    assert_eq!(
        app.queue
            .pending_prompts()
            .into_iter()
            .map(|prompt| (prompt.text, prompt.admission))
            .collect::<Vec<_>>(),
        [(
            ADMISSION_WHILE_TASKS_RUN.to_owned(),
            caudra_agent::PromptAdmission::Steer
        )]
    );
}

#[test]
fn the_interrupt_chord_replaces_while_tasks_run() {
    let mut app = idle_app_with_working_task();

    let actions = press_chord(&mut app, chord::INTERRUPT_PROMPT);

    assert!(
        actions
            .iter()
            .any(|action| matches!(action, Action::CancelAgent { .. }))
    );
    assert_eq!(
        app.queue
            .pending_prompts()
            .into_iter()
            .map(|prompt| (prompt.text, prompt.admission))
            .collect::<Vec<_>>(),
        [(
            ADMISSION_WHILE_TASKS_RUN.to_owned(),
            caudra_agent::PromptAdmission::Interrupt
        )]
    );
}

#[test]
fn admission_controls_take_the_row_while_tasks_run() {
    let mut app = idle_app_with_working_task();

    admission_hit(&mut app, caudra_agent::PromptAdmission::Steer);
    admission_hit(&mut app, caudra_agent::PromptAdmission::Interrupt);

    assert!(app.chord_hint_hit.is_none());
}

#[test_case("/tasks"; "plural")]
#[test_case("/tasks list"; "plural_list")]
fn task_commands_open_local_picker_without_transcript(command: &str) {
    let mut app = app_with_subagent();
    let before = app.chats[0].message_count();
    let actions = type_and_submit(&mut app, command);
    assert!(actions.is_empty());
    assert!(app.task_picker.is_open());
    assert_eq!(app.chats[0].message_count(), before);
}

const ONE_MODAL: &str = "opening Tasks or Shell must close the other";

/// `/shells` needs no running command, and the two modals never stack. Shell
/// taking over from a previewing task picker returns to the chat the picker
/// was opened from, and an outside press leaves Shell without moving it.
#[test]
fn shell_and_task_modals_replace_each_other_over_the_same_chat() {
    let mut app = app_with_subagent();
    let before = app.chats[0].message_count();
    assert!(type_and_submit(&mut app, "/shells").is_empty());
    assert!(app.shell_modal.is_open());
    assert_eq!(app.chats[0].message_count(), before);
    let _ = rendered(&mut app);
    let (column, row) = OUTSIDE_MODAL;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    assert!(!app.shell_modal.is_open(), "{LEFT_STANDING}");
    assert_eq!(app.active_chat, 0);

    app.focus_task(TASK_ID).unwrap();
    app.tasks_browse();
    let _ = rendered(&mut app);
    app.update(Msg::Key(key(KeyCode::Up)));
    assert_eq!(app.active_chat, 0, "the preview should have moved to Main");
    app.shells_browse();
    assert!(app.shell_modal.is_open());
    assert!(!app.task_picker.is_open(), "{ONE_MODAL}");
    assert_eq!(app.active_chat, 1, "{ORIGIN_RESTORED}");

    app.tasks_browse();
    assert!(app.task_picker.is_open());
    assert!(!app.shell_modal.is_open(), "{ONE_MODAL}");
}

#[test_case("/tasks status"; "missing_id")]
#[test_case("/tasks list extra"; "extra_list_id")]
#[test_case("/tasks cancel id extra"; "extra_cancel_argument")]
#[test_case("/tasks invalid id"; "invalid_operation")]
#[test_case("/tasks status id extra more"; "many_extra_arguments")]
fn malformed_task_commands_never_send_or_steer(command: &str) {
    let mut app = app_with_subagent();
    app.active_chat = 1;
    let before = app.chats[1].message_count();
    let actions = type_and_submit(&mut app, command);
    assert!(actions.is_empty());
    assert_eq!(app.chats[1].message_count(), before);
    assert!(!app.task_picker.is_open());
}

#[test_case("/tasks"; "plural")]
fn task_status_selects_without_preview_then_enter_opens(command: &str) {
    let mut app = app_with_subagent();
    assert!(type_and_submit(&mut app, &format!("{command} status {TASK_ID}")).is_empty());
    assert!(app.task_picker.is_open());
    assert_eq!(app.active_chat, 0);
    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert_eq!(app.active_chat, 1);
    assert!(!app.task_picker.is_open());
}

#[test_case(false, "standalone"; "without_streamed_prediction")]
#[test_case(true, "standalone"; "adopt_streamed_prediction")]
#[test_case(false, "entry"; "batch_without_prediction")]
#[test_case(true, "entry"; "batch_adopts_prediction")]
#[test_case(false, "root"; "batch_root_parameters")]
#[test_case(false, "flat"; "batch_root_flat_parameters")]
fn task_admission_creates_navigable_chat_before_first_child_event(predicted: bool, shape: &str) {
    const ASSIGNED_TASK: &str = "neat-wanted-cowbird";
    const ASSIGNED_PROMPT: &str = "Wait for a permit, then inspect the source";
    let batch = shape != "standalone";
    let mut app = streaming_app();
    let call_id = if batch {
        format!("{TASK_ID}:0")
    } else {
        TASK_ID.to_owned()
    };
    let mut start = if batch {
        batch_roster(TASK_ID, 1)
    } else {
        tool_start(TASK_ID, "task")
    };
    if let AgentEvent::ToolStart(event) = &mut start {
        let input = Some(serde_json::json!({ "prompt": ASSIGNED_PROMPT }));
        if shape == "root" {
            event.raw_input = Some(
                serde_json::json!({ "tool_calls": [{ "tool": "task", "parameters": input }] }),
            );
        } else if shape == "flat" {
            event.raw_input = Some(
                serde_json::json!({ "tool_calls": [{ "tool": "task", "prompt": ASSIGNED_PROMPT }] }),
            );
        } else if let Some(ToolOutput::Batch { entries, .. }) = &mut event.output {
            entries[0].raw_input = input;
        } else {
            event.raw_input = input;
        }
    }
    app.update(agent_msg(start));
    if predicted {
        app.delegation_delta(caudra_agent::Delegation {
            parent_tool_use_id: call_id.clone(),
            name: Some(RESEARCH_NAME.into()),
            prompt: Some(ASSIGNED_PROMPT.into()),
            task_id: None,
        });
    }
    let card = serde_json::from_value(serde_json::json!({
        "task_id": ASSIGNED_TASK, "invocation_id": "private-invocation",
        "call_id": call_id, "root_call_id": TASK_ID, "label": RESEARCH_NAME,
        "state": "queued", "background": true, "mode": "build",
        "generation": 1, "created_at": 1, "updated_at": 1
    }))
    .unwrap();
    app.update(agent_msg(AgentEvent::TaskAdmitted(card)));
    app.discard_pending_delegations_under(TASK_ID);
    assert!(app.focus_task(ASSIGNED_TASK).is_ok());
    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[1].name, RESEARCH_NAME);
    assert_eq!(app.chats[1].message_at(0).unwrap().text, ASSIGNED_PROMPT);
}

#[test]
fn subagents_get_descriptive_names() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "a".into() },
        TASK_ID,
        Some("first"),
    ));
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "b".into() },
        "task2",
        Some("second"),
    ));
    assert_eq!(app.chats.len(), 3);
    assert_eq!(app.chats[1].name, "first");
    assert_eq!(app.chats[2].name, "second");
}

#[test]
fn subagent_prompt_shown_once_and_not_duplicated() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg_with_prompt(
        AgentEvent::TextDelta { text: "a".into() },
        TASK_ID,
        Some("research"),
        Some("Find all TODO comments"),
    ));
    assert_eq!(app.chats[1].message_count(), 1);
    assert_eq!(app.chats[1].last_message_text(), "Find all TODO comments");

    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "b".into() },
        TASK_ID,
        Some("research"),
    ));
    app.chats[1].flush();
    assert_eq!(app.chats[1].message_count(), 2);
    assert_eq!(app.chats[1].last_message_text(), "ab");
}

/// Each server call a snippet made lands in `/tools` under its own name, beside
/// the `code` run that made it, and costs the context window nothing.
#[test]
fn an_mcp_run_counts_each_server_call_it_made() {
    use caudra_agent::code::output::{
        CALL_SOURCE, CodeCall, CodeCallStatus, CodeOutput, HostedResult,
    };
    use caudra_agent::tools::{CODE_TOOL_NAME, ToolFailure};
    use caudra_storage::tool_ledger::ToolOutcome;

    const SERVER: &str = "github";
    const LISTED: &str = "list_issues";
    const CREATED: &str = "create_issue";
    const RUN_SOURCE: &str = "native";
    const LISTED_MS: u64 = 40;
    const HOSTED_TOOL: &str = "image_generate";
    const HOSTED_MS: u64 = 70;

    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let call = |tool: &str, status, failure, duration_ms| CodeCall {
        server: SERVER.into(),
        tool: tool.into(),
        status,
        failure,
        duration_ms,
        ..CodeCall::default()
    };
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "t1".into(),
        tool: CODE_TOOL_NAME.into(),
        output: ToolOutput::Code(CodeOutput {
            calls: vec![
                call(LISTED, CodeCallStatus::Success, None, LISTED_MS),
                call(
                    CREATED,
                    CodeCallStatus::Refused,
                    Some(ToolFailure::Denied),
                    0,
                ),
                CodeCall {
                    hosted: Some(Box::new(HostedResult {
                        tool: HOSTED_TOOL.into(),
                        source: Some(RUN_SOURCE.into()),
                        output: Some(ToolOutput::Plain("".into())),
                        ..HostedResult::default()
                    })),
                    ..call("generate", CodeCallStatus::Success, None, HOSTED_MS)
                },
            ],
            ..CodeOutput::default()
        }),
        accounting: ToolAccounting {
            source: Some(RUN_SOURCE.into()),
            outcome: Some(ToolOutcome::Ok),
            ..ToolAccounting::default()
        },
        is_error: false,
        ..ToolDoneEvent::error("t1".into(), String::new())
    }))));

    let rows: Vec<_> = app
        .state
        .session
        .tool_usage()
        .iter()
        .map(|row| {
            (
                row.tool.as_str(),
                row.source.as_str(),
                row.outcome,
                row.duration_ms,
                row.tokens,
            )
        })
        .collect();
    assert!(
        rows.iter()
            .any(|(tool, source, ..)| *tool == CODE_TOOL_NAME && *source == RUN_SOURCE),
        "{rows:?}"
    );
    let listed = format!("{SERVER}.{LISTED}");
    let created = format!("{SERVER}.{CREATED}");
    assert!(
        rows.contains(&(listed.as_str(), CALL_SOURCE, ToolOutcome::Ok, LISTED_MS, 0)),
        "{rows:?}"
    );
    assert!(
        rows.contains(&(created.as_str(), CALL_SOURCE, ToolOutcome::Denied, 0, 0)),
        "{rows:?}"
    );
    assert!(
        rows.contains(&(HOSTED_TOOL, RUN_SOURCE, ToolOutcome::Ok, HOSTED_MS, 0)),
        "a module call counts under the tool it ran: {rows:?}"
    );
}

fn tool_done_msg(id: &str) -> Msg {
    agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: id.into(),
        tool: caudra_agent::tools::TASK_TOOL_NAME.into(),
        output: ToolOutput::Plain("done".into()),
        is_error: false,
        annotation: None,
        written_path: None,
        written_paths: Vec::new(),
        output_ref: None,
        output_limits: None,
        model_suffix: None,
        model_output: None,
        model_output_from_ref: false,
        documents: Vec::new(),
        accounting: ToolAccounting::default(),
    })))
}

/// A streaming task opens its chat before anything runs, so the reader can
/// walk into it and watch the brief being written.
#[test]
fn a_streaming_delegation_opens_an_enterable_chat_before_its_call_runs() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some("Rename it "),
    )]));
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        None,
        Some("everywhere."),
    )]));

    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[1].name, DELEGATE_NAME);
    app.chats[1].flush();
    assert_eq!(app.chats[1].last_message_text(), DELEGATE_PROMPT);
    assert!(
        app.chat_index.is_empty(),
        "nothing routes a subagent's events to a chat with no subagent behind it"
    );
    app.focus_task(DELEGATE_ID).expect("the task is reachable");
    assert_eq!(app.active_chat, 1);
    assert_eq!(
        app.tasks()
            .into_iter()
            .map(|task| (task.id.to_string(), task.status))
            .collect::<Vec<_>>(),
        [
            (MAIN_TASK_ID.to_owned(), None),
            (DELEGATE_ID.to_owned(), Some(TaskStatus::Working)),
        ]
    );
}

/// The prediction becomes the real chat: one transcript, one copy of the
/// instruction, and the routing cache finally pointing at it.
#[test]
fn the_subagent_adopts_the_chat_its_brief_already_opened() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    app.update(subagent_msg_with_prompt(
        AgentEvent::TextDelta { text: "a".into() },
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    ));

    assert_eq!(
        app.chats.len(),
        2,
        "the prediction was adopted, not doubled"
    );
    assert_eq!(app.chats[1].message_count(), 1);
    assert_eq!(app.chats[1].last_message_text(), DELEGATE_PROMPT);
    assert_eq!(app.chat_index.get(DELEGATE_ID), Some(&1));
    assert!(app.pending_delegations.is_empty());
}

/// The reserved id differs from the predicted one when the call collided with
/// its own history. The chat follows the real id rather than being shadowed.
#[test]
fn a_subagent_reserved_under_another_id_still_adopts_the_chat() {
    const RESERVED: &str = "session-fresh";
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    let mut info = subagent_info(DELEGATE_ID, DELEGATE_NAME);
    info.task_id = RESERVED.into();
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta { text: "a".into() },
        info,
    ));

    assert_eq!(app.chats.len(), 2);
    assert_eq!(
        app.chats[1].task_id().map(|id| id.to_string()).as_deref(),
        Some(RESERVED)
    );
    assert_eq!(app.chat_index.get(RESERVED), Some(&1));
}

/// A batch writes its children under ids that extend its own, and each brief
/// has to land in the chat that child will run in.
#[test]
fn every_batched_delegation_opens_its_own_chat() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![
        delegation("batch1:0", Some("first"), Some("do one")),
        delegation("batch1:1", Some("second"), Some("do two")),
    ]));

    assert_eq!(app.chats.len(), 3);
    for (idx, (name, prompt)) in [("first", "do one"), ("second", "do two")]
        .into_iter()
        .enumerate()
    {
        let chat = &mut app.chats[idx + 1];
        chat.flush();
        assert_eq!(chat.name, name);
        assert_eq!(chat.last_message_text(), prompt);
    }
}

#[test_case(
    |app: &mut App| { app.update(agent_msg(AgentEvent::StreamReset)); }
    ; "a_reset_stream"
)]
#[test_case(
    |app: &mut App| { app.update(tool_done_msg(DELEGATE_ID)); }
    ; "a_call_that_never_opened_a_subagent"
)]
#[test_case(end_turn ; "the_end_of_the_turn")]
fn an_unclaimed_delegation_is_dropped_by(abandon: fn(&mut App)) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    app.active_chat = 1;

    abandon(&mut app);

    assert_eq!(app.chats.len(), 1, "the prediction left nothing behind");
    assert_eq!(app.active_chat, 0, "focus followed the chat that went");
    assert!(app.pending_delegations.is_empty());
}

/// Removing a chat shifts every index behind it, and `chat_index` is a map of
/// indices, so a real subagent must not be left pointing at the wrong one.
#[test]
fn dropping_a_prediction_keeps_the_surviving_chats_addressable() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "a".into() },
        TASK_ID,
        Some("real"),
    ));
    assert_eq!(app.chat_index.get(TASK_ID), Some(&2));

    app.update(tool_done_msg(DELEGATE_ID));

    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chat_index.get(TASK_ID), Some(&1));
    assert_eq!(app.chats[1].name, "real");
}

/// A continuation names a chat that already holds a transcript. Its
/// instruction lands there whole when the call runs, so the prediction opened
/// beside it goes rather than showing the brief twice.
#[test]
fn a_continuation_drops_the_prediction_and_leaves_its_chat_alone() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "a".into() },
        TASK_ID,
        Some("earlier"),
    ));
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some("more work"),
    )]));
    assert_eq!(app.chats.len(), 3);

    app.update(delegation_msg(vec![caudra_agent::Delegation {
        task_id: Some(TASK_ID.into()),
        ..delegation(DELEGATE_ID, None, None)
    }]));

    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[1].name, "earlier");
    assert!(app.pending_delegations.is_empty());
}

#[test]
fn turn_complete_tracks_usage_and_context_per_chat() {
    let mut app = app_with_subagent();

    let main_usage = TokenUsage {
        input: 100,
        output: 50,
        ..Default::default()
    };
    app.update(agent_msg(turn_complete(main_usage, "test", None)));

    let sub_usage = TokenUsage {
        input: 200,
        output: 75,
        ..Default::default()
    };
    app.update(subagent_msg(
        turn_complete(sub_usage, "test", None),
        TASK_ID,
        None,
    ));

    assert_eq!(app.state.token_usage.input, 300);
    assert_eq!(app.state.token_usage.output, 125);
    assert_eq!(
        u64::from(app.chats[0].context_size),
        main_usage.context_tokens()
    );
    assert_eq!(
        u64::from(app.chats[1].context_size),
        sub_usage.context_tokens()
    );
}

#[test]
fn active_context_snapshot_uses_current_main_then_unfiltered_active_task() {
    let mut app = app_with_subagent();
    let main_spec = app.state.model.spec();
    let store = ContextStore::new();
    let main = store.publisher(ContextKey::Main);
    main.publish(current_context_snapshot(&app));
    main.for_task(TASK_ID)
        .publish(context_snapshot(TASK_CONTEXT_SPEC, CHAT_CONTEXT_WINDOW));
    app.context_store = Some(store);

    let snapshot = app.active_context_snapshot().unwrap();
    assert_eq!(snapshot.model.spec, main_spec);

    app.run_builtin(BuiltinAction::NextChat);
    let snapshot = app.active_context_snapshot().unwrap();
    assert_eq!(snapshot.model.spec, TASK_CONTEXT_SPEC);
    assert_eq!(snapshot.window.tokens, CHAT_CONTEXT_WINDOW);
}

/// The tally has to survive the call it describes, or the transcript loses
/// the only record of how much the subagent actually did.
#[test]
fn a_finished_subagent_keeps_the_tally_it_ended_on() {
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(subagent_msg(
        progress_event(SubagentActivity::Responding, 7),
        TASK_ID,
        Some(SUBAGENT_NAME),
    ));

    finish_subagent(&mut app, TASK_ID, false);

    let progress = app.chats[0].message_at(0).unwrap().progress.as_ref();
    assert_eq!(progress.map(|p| p.report.tools), Some(7));
    assert_eq!(progress.map(ToolProgress::is_live), Some(false));
    assert!(
        progress.is_some_and(|p| p.elapsed() >= SUBAGENT_ELAPSED),
        "a settled report keeps the clock it stopped at"
    );
}

const RESULT_CALL: &str = "result-call";
const RESULT_HEAD: &str = "{\n  \"answer\": ";
const RESULT_TAIL: &str = "\"42\"\n}";
const RESULT_ON_TASK_CARD: &str =
    "the result a subagent returns streams onto its task's card and clears once the task ends";

fn returned_result(body: &str) -> AgentEvent {
    AgentEvent::ToolInputDelta {
        id: RESULT_CALL.into(),
        name: STRUCTURED_OUTPUT_TOOL.into(),
        delta: String::new(),
        preview: None,
        size: None,
        body: Some(body.into()),
        roster: None,
        todos: None,
        patch: None,
        delegations: Vec::new(),
        complete: false,
    }
}

#[test]
fn a_returned_result_streams_onto_its_task_card() {
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(subagent_msg(
        progress_event(SubagentActivity::Responding, 1),
        TASK_ID,
        Some(SUBAGENT_NAME),
    ));
    let live_result = |app: &App| {
        app.chats[0]
            .message_at(0)
            .and_then(|msg| msg.progress.as_ref())
            .and_then(|progress| progress.live_result().map(str::to_owned))
    };

    for body in [RESULT_HEAD, RESULT_TAIL] {
        app.update(subagent_msg(
            returned_result(body),
            TASK_ID,
            Some(SUBAGENT_NAME),
        ));
    }
    assert_eq!(
        live_result(&app),
        Some(format!("{RESULT_HEAD}{RESULT_TAIL}")),
        "{RESULT_ON_TASK_CARD}"
    );

    finish_subagent(&mut app, TASK_ID, false);
    assert_eq!(live_result(&app), None, "{RESULT_ON_TASK_CARD}");
}

/// An id that names neither a header nor a roster still has to fall through
/// quietly rather than stamp the main chat.
#[test]
fn a_progress_report_for_no_known_call_is_dropped() {
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(TASK_ID, "batch")));

    app.update(subagent_msg(
        progress_event(SubagentActivity::Thinking { title: None }, 0),
        "session-generated",
        Some(SUBAGENT_NAME),
    ));

    assert_eq!(parent_progress(&app, 0), None);
}

/// A batch child's row sits inside the batch's own card, so the card answers
/// for it and every row on the roster opened the same transcript. Docs promise
/// that clicking a task call opens the subagent it dispatched.
#[test]
fn clicking_a_dispatched_child_opens_that_childs_transcript() {
    let mut app = streaming_app();
    let child_id = format!("{TASK_ID}:1");
    app.update(agent_msg(batch_roster(TASK_ID, 2)));
    app.update(subagent_msg(
        progress_event(SubagentActivity::Responding, 1),
        &child_id,
        Some(SUBAGENT_NAME),
    ));

    click_roster_row(&mut app, &child_id);

    assert_eq!(
        app.chats[app.active_chat].task_id().map(|id| &**id),
        Some(&*child_id),
        "the click opened the subagent the child dispatched"
    );
}

/// A batch child's brief streams into a chat before the child runs, and that
/// row is the only way the pointer reaches it. Nothing has dispatched yet, so
/// the row has to answer for itself rather than through `parent_task_ids`.
#[test]
fn clicking_a_delegating_child_opens_the_chat_it_is_still_being_given() {
    let mut app = streaming_app();
    let child_id = format!("{TASK_ID}:1");
    app.update(delegation_msg(vec![delegation(
        &child_id,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    app.update(agent_msg(batch_roster(TASK_ID, 2)));

    click_roster_row(&mut app, &child_id);

    assert_eq!(
        app.chats[app.active_chat].task_id().map(|id| &**id),
        Some(&*child_id),
        "the click opened the chat the brief is being written into"
    );
    app.chats[app.active_chat].flush();
    assert_eq!(
        app.chats[app.active_chat].last_message_text(),
        DELEGATE_PROMPT,
        "the brief was already on screen when the chat opened"
    );
}

#[test]
fn turn_complete_accumulates_usage_by_model() {
    let mut app = app_with_subagent();

    app.update(agent_msg(turn_complete(
        TokenUsage {
            input: 100,
            output: 50,
            cache_read: 10,
            ..Default::default()
        },
        "main-model",
        None,
    )));
    app.update(subagent_msg(
        turn_complete(
            TokenUsage {
                input: 200,
                output: 75,
                ..Default::default()
            },
            "sub-model",
            None,
        ),
        TASK_ID,
        None,
    ));

    let by_model = app.state.session.usage_by_model();
    assert_eq!(by_model.len(), 2);
    let main = &by_model[&format!("{TEST_PROVIDER}/main-model")];
    assert_eq!(main.input, 100);
    assert_eq!(main.output, 50);
    assert_eq!(main.cache_read, 10);
    let sub = &by_model[&format!("{TEST_PROVIDER}/sub-model")];
    assert_eq!(sub.input, 200);
    assert_eq!(sub.output, 75);
}

#[test_case(agent_msg; "in_the_main_chat")]
#[test_case(|event| subagent_msg(event, TASK_ID, None); "in_a_subagent")]
fn a_finished_turn_files_its_account_and_blocks(message: fn(AgentEvent) -> Msg) {
    const MODEL: &str = "blocked-model";
    const ACCOUNT: &str = "work";

    let mut app = app_with_subagent();
    let space = SpaceContext::detached();
    app.permissions.enter(&space);
    let blocked = |part, item: &str| {
        space.refuse(Refusal::Blocked(Blocked {
            part,
            item: item.to_owned(),
            by: LevelOwner::Space {
                id: GENERAL,
                name: String::new(),
            },
            reads: false,
        }))
    };
    let mut turn = turn_complete(TokenUsage::default(), MODEL, None);
    if let AgentEvent::TurnComplete(turn) = &mut turn {
        turn.provider_account = Some(ACCOUNT.into());
    }
    let tool = blocked(LimitPart::Tool, SHELL_TOOL_NAME);
    let mut refused = ToolDoneEvent::error("refused".into(), String::new());
    refused.output = ToolOutput::Plain(TextOutput::refused(tool.to_string(), &tool));
    let model = blocked(LimitPart::Model(ModelUse::Chat), MODEL).to_string();
    for event in [
        turn,
        AgentEvent::ToolDone(Box::new(refused)),
        AgentEvent::Error { message: model },
    ] {
        app.update(message(event));
    }

    let uses = app.state.session.uses().iter();
    assert_eq!(
        uses.map(|used| (used.kind.as_str(), used.item.as_str(), used.blocked_by))
            .collect::<Vec<_>>(),
        [
            ("models.chat", MODEL, Some(GENERAL)),
            (
                "provider_accounts",
                &*format!("{TEST_PROVIDER}:{ACCOUNT}"),
                None
            ),
            ("tools", SHELL_TOOL_NAME, Some(GENERAL)),
        ]
    );
}

#[test]
fn subagent_paste_submits_expanded() {
    let (mut app, steer_tx, _steer_rx) = focused_task_composer();

    app.update(Msg::Paste("a\nb\nc".into()));
    assert_eq!(
        app.subagent_input_box.buffer.display_text(),
        "[Pasted 3 lines] "
    );
    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert_eq!(steer_tx.entries()[0].text, "a\nb\nc");
}

/// A steer becomes the task's latest input, so it has to name the session
/// plan the task inherited or the task loses it mid-run.
#[test]
fn a_task_steer_keeps_the_session_plan() {
    const STEER: &str = "check the plan's second step";

    let (mut app, steer_queue, _steer_rx) = focused_task_composer();
    app.state.plan = PlanState::Drafting(PathBuf::from(HANDOFF_PLAN_FILE));
    app.subagent_input_box.set_input(STEER.into());

    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());

    let id = steer_queue.entries()[0].id;
    let steer = steer_queue.remove(id).unwrap();
    assert_eq!(steer.plan, app.state.plan.target());
}

#[test]
fn slash_opens_the_palette_in_a_task_composer() {
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();

    type_slash(&mut app);

    assert!(app.command_palette.is_active());
}

#[test]
fn task_composer_executes_an_allowed_command() {
    let (mut app, steer_tx, _steer_rx) = focused_task_composer();

    type_and_submit(&mut app, "/help");

    assert!(app.help_modal.is_open());
    assert!(steer_tx.entries().is_empty(), "command must not steer");
    assert!(app.subagent_input_box.is_empty());
}

#[test_case("/compact" ; "compact")]
#[test_case("/continue" ; "resume")]
#[test_case("/model next" ; "model_next")]
#[test_case("/goal" ; "goal")]
fn task_composer_blocks_a_main_only_command(command: &str) {
    let (mut app, steer_tx, _steer_rx) = focused_task_composer();

    let actions = type_and_submit(&mut app, command);

    assert_eq!(app.status_bar.flash_text(), Some(MAIN_ONLY_CMD_MSG));
    assert!(actions.is_empty(), "{command} must not act on the main run");
    assert!(steer_tx.entries().is_empty(), "{command} must not steer");
}

/// `/model` and the footer chip on a task open a picker whose choice moves
/// that task, never the session.
#[test_case(false ; "command")]
#[test_case(true ; "footer_chip")]
fn a_task_model_pick_targets_the_task(from_footer: bool) {
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();
    let session_model = app.state.model.spec();
    if from_footer {
        click_status(&mut app, StatusBarHitTarget::Model);
    } else {
        type_and_submit(&mut app, "/model");
    }
    assert!(app.model_picker.is_open());

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(
        matches!(&actions[..], [Action::SwitchTaskModel { task_id, .. }] if task_id == TASK_ID),
        "{TASK_PICK_LEAKED}"
    );
    assert_eq!(app.state.model.spec(), session_model, "{TASK_PICK_LEAKED}");
}

#[test]
fn run_cmdline_reports_main_only_commands_in_a_task_view() {
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();

    let error = app.run_cmdline("/compact", 0).err();

    assert_eq!(error.as_deref(), Some(MAIN_ONLY_CMD_MSG));
}

#[test]
fn custom_command_steers_the_focused_task() {
    const RENDERED: &str = "check the retry path";
    let (mut app, steer_tx, _steer_rx) = focused_task_composer();
    with_custom_command(&mut app, "audit", RENDERED);

    let actions = type_and_submit(&mut app, "/project:audit");

    assert!(actions.is_empty(), "the main session must not run it");
    assert_eq!(steer_tx.entries()[0].text, RENDERED);
}

/// A finished task has no composer, so the modal palette is the only way in.
/// The template has nowhere to steer and must not be swallowed.
#[test]
fn custom_command_falls_back_to_main_when_the_task_cannot_be_steered() {
    const RENDERED: &str = "check the retry path";
    let (mut app, _steer_tx, steer_rx) = focused_task_composer();
    with_custom_command(&mut app, "audit", RENDERED);
    drop(steer_rx);
    app.chats[app.active_chat].mark_finished(TaskOutcome::Done, DONE_TEXT);

    let actions = app.execute_command(cmd("/project:audit"), 0);

    assert!(actions.iter().any(|a| matches!(a, Action::SendMessage(..))));
}

#[test]
fn file_picker_inserts_into_the_focused_task_composer() {
    const PATH: &str = "src/main.rs";
    const MENTION: &str = "@src/main.rs";
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();

    app.handle_file_picker_action(FilePickerModalAction::Select(PATH.into()));

    assert!(app.subagent_input_box.buffer.value().contains(MENTION));
    assert!(app.input_box.is_empty(), "the main draft must be untouched");
}

#[test]
fn ctrl_shortcuts_reach_a_focused_task_composer() {
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();

    app.update(Msg::Key(kb::FILE_PICKER.to_key_event()));
    assert!(app.file_picker.is_open(), "Ctrl+S");
    app.file_picker.close();

    app.update(Msg::Key(kb::SEARCH.to_key_event()));
    assert!(app.search_modal.is_open(), "Ctrl+F");
}

/// A finished task draws no composer, so the chords that only make sense with
/// one stay inert while the transcript-wide ones keep working.
#[test]
fn a_read_only_task_takes_search_but_not_the_file_picker() {
    let mut app = read_only_task_app();

    app.update(Msg::Key(kb::FILE_PICKER.to_key_event()));
    assert!(!app.file_picker.is_open(), "nothing to insert a path into");

    app.update(Msg::Key(kb::SEARCH.to_key_event()));
    assert!(app.search_modal.is_open());
}

#[test]
fn switching_tasks_closes_the_palette() {
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();
    type_slash(&mut app);
    assert!(app.command_palette.is_active());

    app.focus_task(MAIN_TASK_ID).unwrap();
    app.sync_subagent_input_target();

    assert!(!app.command_palette.is_active());
}

#[test]
fn unconsumed_subagent_steer_remains_unsent_on_close() {
    const STEER: &str = "do not change the public API";

    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();
    app.subagent_input_box.set_input(STEER.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    close_subagent_transcript(&mut app, TASK_ID);

    assert_eq!(app.subagent_input_box.buffer.value(), "");
    assert!(!app.task_guidance_holds(TASK_ID));
    assert!(task_steers(&app).is_empty());
    assert_eq!(app.unsent_subagent_steers[TASK_ID][0].text, STEER);
}

/// A main run's error leaves a task's guidance waiting until the task itself ends, which
/// withdraws it into the unsent list.
#[test]
fn main_error_preserves_unconsumed_subagent_steers_as_unsent() {
    const STEER: &str = "keep this guidance";
    let (mut app, _steer_queue, _receiver) = focused_task_composer();
    app.subagent_input_box.set_input(STEER.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.active_chat = 0;

    app.update(agent_msg(AgentEvent::Error {
        message: "provider failed".into(),
    }));
    assert_eq!(task_steers(&app)[0].text, STEER);
    close_subagent_transcript(&mut app, TASK_ID);

    assert_eq!(app.unsent_subagent_steers[TASK_ID][0].text, STEER);
    assert!(task_steers(&app).is_empty());
}

#[test]
fn subagent_done_only_in_subagent_chat() {
    let mut app = app_with_subagent();
    finish_subagent_task(&mut app, false);
    assert_ne!(app.chats[0].last_message_role(), Some(&DisplayRole::Done));
}

#[test_case(|app: &mut App| finish_subagent_task(app, false), DONE_TEXT,      &DisplayRole::Done  ; "task_success")]
#[test_case(|app: &mut App| finish_subagent_task(app, true),  ERROR_TEXT,     &DisplayRole::Error ; "task_failure")]
#[test_case(cancel_app as fn(&mut App),                       CANCELLED_TEXT, &DisplayRole::Error ; "cancel")]
#[test_case(error_app  as fn(&mut App),                       ERROR_TEXT,     &DisplayRole::Error ; "main_error")]
fn subagent_terminal_marker(
    terminate: fn(&mut App),
    expected_text: &str,
    expected_role: &DisplayRole,
) {
    let mut app = app_with_subagent();
    terminate(&mut app);
    assert_eq!(app.chats[1].last_message_text(), expected_text);
    assert_eq!(app.chats[1].last_message_role(), Some(expected_role));
}

#[test_case(error_app  as fn(&mut App) ; "error")]
#[test_case(cancel_app as fn(&mut App) ; "cancel")]
fn subagent_already_done_not_double_marked(terminate: fn(&mut App)) {
    let mut app = app_with_subagent();
    finish_subagent_task(&mut app, false);
    let count_before = app.chats[1].message_count();
    terminate(&mut app);
    assert_eq!(app.chats[1].message_count(), count_before);
    assert_eq!(app.chats[1].last_message_text(), DONE_TEXT);
}

#[test_case(false, DONE_TEXT,  &DisplayRole::Done  ; "batch_subagent_success")]
#[test_case(true,  ERROR_TEXT, &DisplayRole::Error ; "batch_subagent_failure")]
fn batch_subagent_done_marker(is_error: bool, expected_text: &str, expected_role: &DisplayRole) {
    let mut app = app_with_subagent_id("batch1__0");
    finish_subagent(&mut app, "batch1__0", is_error);
    assert_eq!(app.chats[1].last_message_text(), expected_text);
    assert_eq!(app.chats[1].last_message_role(), Some(expected_role));
}

/// The shape the picker filters on: the main chat first without a status, then
/// every status a subagent can report, spelled the way Lua reads it.
#[test]
fn tasks_report_main_chat_then_subagent_outcomes() {
    let mut app = app_with_subagent_id("task1");
    for (id, name) in [("task2", "build"), ("task3", "deploy")] {
        app.update(subagent_msg(
            AgentEvent::TextDelta { text: "y".into() },
            id,
            Some(name),
        ));
    }
    finish_subagent(&mut app, "task1", false);
    finish_subagent(&mut app, "task2", true);

    let tasks = serde_json::to_value(app.tasks()).unwrap();
    assert_eq!(
        tasks,
        serde_json::json!([
            { "id": "main", "name": "Main", "focused": true },
            { "id": "task1", "name": "research", "status": "done", "focused": false },
            { "id": "task2", "name": "build", "status": "error", "focused": false },
            { "id": "task3", "name": "deploy", "status": "working", "focused": false },
        ])
    );
}

/// Escaping out of a subagent takes the single-chat cancel path instead of the
/// sweep over the whole turn, and that path has to land the task in `error`
/// too, or it spins forever.
#[test]
fn cancelling_from_inside_a_subagent_reports_error() {
    let mut app = app_with_subagent();
    app.focus_task(TASK_ID).unwrap();
    cancel_app(&mut app);
    assert_eq!(
        serde_json::to_value(app.tasks()).unwrap()[1]["status"],
        serde_json::json!("error")
    );
}

/// The form is docked over whichever chat is on screen, so the subagent it
/// belongs to is found by id and cancelled on its own.
#[test]
fn ctrl_c_on_a_subagent_question_cancels_only_that_subagent() {
    let mut app = app_with_subagent();
    open_question(&mut app);
    app.question_subagent = Some(TASK_ID.to_owned());
    let run_id = app.run_id;
    let _ = rendered(&mut app);

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert!(matches!(
        actions.as_slice(),
        [Action::CancelSubagent { tool_use_id }] if tool_use_id == TASK_ID
    ));
    assert_eq!(app.run_id, run_id, "{EXPECT_RUN_LEFT_ALONE}");
    assert!(app.chats[1].is_finished());
    assert!(!app.question_form.is_open());
}

#[test]
fn a_subagent_cannot_withdraw_the_main_agents_form() {
    let (mut app, answers) = server_request_app();

    app.update(subagent_msg(
        AgentEvent::QuestionClosed {
            request_id: TASK_ID.into(),
        },
        TASK_ID,
        None,
    ));

    assert!(app.question_form.is_open());
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn a_subagent_withdraws_only_its_own_form() {
    let mut app = app_with_subagent();
    app.update(subagent_msg(server_question(None), TASK_ID, None));
    assert_eq!(app.question_subagent.as_deref(), Some(TASK_ID));

    app.update(agent_msg(AgentEvent::QuestionClosed {
        request_id: TASK_ID.into(),
    }));
    assert!(app.question_form.is_open(), "the main agent asked nothing");

    app.update(subagent_msg(
        AgentEvent::QuestionClosed {
            request_id: String::new(),
        },
        TASK_ID,
        None,
    ));
    assert!(!app.question_form.is_open());
    assert_eq!(app.question_subagent, None);
}

/// Focus belongs to the chat it was taken in, so a switch cannot leave the
/// next composer answering keys the reader aimed at a transcript.
#[test]
fn switching_chats_returns_the_navigation_keys_to_the_composer() {
    let (mut app, _steer_rx) = steerable_task_app();
    fill_transcript(&mut app);
    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    assert_eq!(app.key_focus, KeyFocus::Transcript, "{FOCUS_TAKEN}");

    app.focus_task(MAIN_TASK_ID).unwrap();
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");
}

/// Providers publish their model list into a shared slot that wakes nothing,
/// so an open picker keeps showing the stale list until the user happens to
/// press a key.
#[test]
fn model_list_arriving_in_the_background_owes_a_frame() {
    let (mut app, models) = app_with_model_slot();
    app.execute_command(cmd("/model"), 0);
    assert!(app.model_picker.is_open());

    assert_owes_one_frame(&mut app, || {
        models.store(Some(Arc::new(vec![LATE_MODEL_SPEC.into()])));
    });
}

fn drafted_todos(id: &str, items: Vec<TodoItem>) -> AgentEvent {
    AgentEvent::ToolInputDelta {
        id: id.into(),
        name: TODOWRITE_TOOL_NAME.into(),
        delta: String::new(),
        preview: None,
        size: None,
        body: None,
        roster: None,
        todos: Some(items),
        patch: None,
        delegations: Vec::new(),
        complete: false,
    }
}

fn rendered_sticky_todos(app: &mut App) -> String {
    let height = app.todo_panel.height().max(1);
    let mut terminal = Terminal::new(TestBackend::new(TODO_PANEL_WIDTH, height)).unwrap();
    terminal
        .draw(|frame| app.todo_panel.view(frame, frame.area()))
        .unwrap();
    buffer_text(terminal.backend().buffer())
}

fn assert_sticky_todo_source(app: &mut App, task: Option<(&str, &str)>, items: &[TodoItem]) {
    assert_eq!(app.chats[app.active_chat].todos(), items);
    let completed = items
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    let progress = format!("{completed}/{}", items.len());
    let tip = app.todo_panel.progress_tip();
    let title = match task {
        Some((id, name)) => {
            assert!(tip.contains(id), "{tip}");
            assert!(tip.contains(name), "{tip}");
            format!("Todos · Task: {name} · {progress}")
        }
        None => {
            assert!(!tip.contains(TODO_FIRST_ID), "{tip}");
            assert!(!tip.contains(TODO_SECOND_ID), "{tip}");
            format!("Todos · {progress}")
        }
    };
    if items.is_empty() {
        assert!(!app.todo_panel.is_visible());
        assert!(app.todo_panel.hint_label().is_none());
        assert!(rendered_sticky_todos(app).trim().is_empty());
    } else if app.todo_panel.is_visible() {
        let panel = rendered_sticky_todos(app);
        assert!(panel.contains(&title), "{panel}");
        for item in items {
            assert!(panel.contains(&item.content), "{panel}");
        }
        for text in [TODO_MAIN_TEXT, TODO_FIRST_TEXT, TODO_SECOND_TEXT] {
            if !items.iter().any(|item| item.content == text) {
                assert!(!panel.contains(text), "{panel}");
            }
        }
    } else {
        let expected = task.map_or(progress.clone(), |(_, name)| {
            format!("Task: {name} · {progress}")
        });
        assert_eq!(
            app.todo_panel.hint_label().as_deref(),
            Some(expected.as_str())
        );
    }
}

#[test]
fn sticky_todos_live_updates_are_local_to_main_and_each_task() {
    let mut app = sticky_todo_app();
    let main = sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed);
    let first = sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending);
    let second = sticky_todo(TODO_SECOND_TEXT, TodoStatus::InProgress);
    assert_eq!(app.chats[0].todos(), main);
    assert_eq!(app.chats[1].todos(), first);
    assert_eq!(app.chats[2].todos(), second);
    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(app.todo_panel.is_visible());
    assert_sticky_todo_source(&mut app, None, &main);

    app.focus_task(TODO_FIRST_ID).unwrap();
    let second = sticky_todo(TODO_SECOND_TEXT, TodoStatus::Completed);
    publish_sticky_todos(
        &mut app,
        Some((TODO_SECOND_ID, TODO_SECOND_NAME)),
        second.clone(),
    );
    let main = sticky_todo(TODO_MAIN_TEXT, TodoStatus::Pending);
    publish_sticky_todos(&mut app, None, main.clone());
    assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &first);
    assert_eq!(app.chats[0].todos(), main);
    assert_eq!(app.chats[2].todos(), second);

    let first = sticky_todo(TODO_FIRST_TEXT, TodoStatus::Completed);
    publish_sticky_todos(
        &mut app,
        Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
        first.clone(),
    );
    assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &first);
    app.focus_task(TODO_SECOND_ID).unwrap();
    assert_sticky_todo_source(&mut app, Some((TODO_SECOND_ID, TODO_SECOND_NAME)), &second);
    app.focus_task(MAIN_TASK_ID).unwrap();
    assert_sticky_todo_source(&mut app, None, &main);
}

const DRAFTED_TODO_CALL: &str = "sticky-todo-drafted";

const DRAFTED_TODO_TEXT: &str = "Stream the list as it is written";

/// The panel shows the list a call is still writing, and the list it stored
/// once it finishes.
#[test]
fn sticky_todos_follow_a_streaming_call_until_it_stores_its_list() {
    let mut app = sticky_todo_app();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    let draft = sticky_todo(DRAFTED_TODO_TEXT, TodoStatus::Pending);
    app.update(agent_msg(AgentEvent::ToolPending {
        id: DRAFTED_TODO_CALL.into(),
        name: TODOWRITE_TOOL_NAME.into(),
    }));
    app.update(agent_msg(drafted_todos(DRAFTED_TODO_CALL, draft.clone())));
    assert_sticky_todo_source(&mut app, None, &draft);

    let stored = sticky_todo(DRAFTED_TODO_TEXT, TodoStatus::InProgress);
    app.update(agent_msg(tool_start(
        DRAFTED_TODO_CALL,
        TODOWRITE_TOOL_NAME,
    )));
    app.update(agent_msg(todo_done(
        DRAFTED_TODO_CALL,
        ToolOutput::TodoList(stored.clone()),
        false,
    )));
    assert_sticky_todo_source(&mut app, None, &stored);
}

/// A list that never got stored was never the plan, so the panel goes back
/// to the last one that was.
#[test_case(todo_done(DRAFTED_TODO_CALL, ToolOutput::Plain("invalid todos".into()), true) ; "the_call_failed")]
#[test_case(AgentEvent::StreamReset ; "the_stream_reset")]
#[test_case(done() ; "the_run_ended_without_it")]
fn sticky_todos_drop_a_draft_that_was_never_stored(end: AgentEvent) {
    let mut app = sticky_todo_app();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    let main = sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed);
    app.update(agent_msg(AgentEvent::ToolPending {
        id: DRAFTED_TODO_CALL.into(),
        name: TODOWRITE_TOOL_NAME.into(),
    }));
    app.update(agent_msg(drafted_todos(
        DRAFTED_TODO_CALL,
        sticky_todo(DRAFTED_TODO_TEXT, TodoStatus::Pending),
    )));
    app.update(agent_msg(end));
    assert_sticky_todo_source(&mut app, None, &main);
}

#[test]
fn cancelling_drops_a_streaming_todo_draft() {
    let mut app = sticky_todo_app();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    let main = sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed);
    app.update(agent_msg(drafted_todos(
        DRAFTED_TODO_CALL,
        sticky_todo(DRAFTED_TODO_TEXT, TodoStatus::Pending),
    )));
    app.handle_cancel();
    assert_sticky_todo_source(&mut app, None, &main);
}

#[test_case(false; "collapsed")]
#[test_case(true; "revealed")]
fn sticky_todos_chat_cycling_preserves_the_global_reveal_preference(revealed: bool) {
    let mut app = sticky_todo_app();
    if revealed {
        press_chord(&mut app, chord::PLAN_TOGGLE);
    }
    for (action, task, text, status) in [
        (
            BuiltinAction::NextChat,
            Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
            TODO_FIRST_TEXT,
            TodoStatus::Pending,
        ),
        (
            BuiltinAction::NextChat,
            Some((TODO_SECOND_ID, TODO_SECOND_NAME)),
            TODO_SECOND_TEXT,
            TodoStatus::InProgress,
        ),
        (
            BuiltinAction::PrevChat,
            Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
            TODO_FIRST_TEXT,
            TodoStatus::Pending,
        ),
        (
            BuiltinAction::PrevChat,
            None,
            TODO_MAIN_TEXT,
            TodoStatus::Completed,
        ),
    ] {
        app.run_builtin(action);
        assert_eq!(app.todo_panel.is_visible(), revealed);
        assert_sticky_todo_source(&mut app, task, &sticky_todo(text, status));
    }
    app.focus_task(TODO_FIRST_ID).unwrap();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    app.focus_task(MAIN_TASK_ID).unwrap();
    assert_eq!(app.todo_panel.is_visible(), !revealed);
    assert_sticky_todo_source(
        &mut app,
        None,
        &sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed),
    );
}

#[test_case(false; "escape")]
#[test_case(true; "outside_click")]
fn sticky_todos_picker_preview_and_cancel_restore_the_origin_source(outside_click: bool) {
    let mut app = sticky_todo_app();
    app.focus_task(TODO_FIRST_ID).unwrap();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    app.tasks_browse();
    let _ = rendered(&mut app);
    app.update(Msg::Key(key(KeyCode::Up)));
    assert_eq!(app.active_chat, 0);
    assert_sticky_todo_source(
        &mut app,
        None,
        &sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed),
    );
    if outside_click {
        let (column, row) = OUTSIDE_MODAL;
        app.update(mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            column,
            row,
        ));
    } else {
        app.update(Msg::Key(key(KeyCode::Esc)));
    }
    assert!(!app.task_picker.is_open());
    assert_eq!(app.active_chat, 1);
    assert!(app.todo_panel.is_visible());
    assert_sticky_todo_source(
        &mut app,
        Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
        &sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending),
    );
}

#[test_case(false; "no_list")]
#[test_case(true; "explicit_empty_list")]
fn sticky_todos_empty_tasks_do_not_leak_another_chats_panel_or_count(explicit_empty: bool) {
    let mut app = streaming_app();
    let main = sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed);
    publish_sticky_todos(&mut app, None, main.clone());
    start_subagent(&mut app, TODO_FIRST_ID, TODO_FIRST_NAME);
    press_chord(&mut app, chord::PLAN_TOGGLE);
    if explicit_empty {
        publish_sticky_todos(
            &mut app,
            Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
            sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending),
        );
    }
    app.focus_task(TODO_FIRST_ID).unwrap();
    if explicit_empty {
        assert!(app.todo_panel.is_visible());
        publish_sticky_todos(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), Vec::new());
    }
    assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &[]);
    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(!app.todo_panel.is_visible());
    app.focus_task(MAIN_TASK_ID).unwrap();
    assert!(app.todo_panel.is_visible());
    assert_sticky_todo_source(&mut app, None, &main);
    publish_sticky_todos(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), Vec::new());
    assert_sticky_todo_source(&mut app, None, &main);
    publish_sticky_todos(&mut app, None, Vec::new());
    assert_sticky_todo_source(&mut app, None, &[]);
}

#[test_case(false; "finished")]
#[test_case(true; "failed")]
fn sticky_todos_survive_task_completion_and_resumption(is_error: bool) {
    let mut app = sticky_todo_app();
    let expected = sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending);
    app.focus_task(TODO_FIRST_ID).unwrap();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    finish_subagent(&mut app, TODO_FIRST_ID, is_error);
    assert!(app.chats[1].is_finished());
    assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &expected);
    app.focus_task(MAIN_TASK_ID).unwrap();
    let mut continued = subagent_info(TODO_NEXT_CALL, TODO_FIRST_NAME);
    continued.task_id = TODO_FIRST_ID.into();
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta {
            text: TODO_FIRST_TEXT.into(),
        },
        continued,
    ));
    assert_eq!(app.chats.len(), 3);
    assert!(!app.chats[1].is_finished());
    assert_eq!(app.chats[1].todos(), expected);
    app.focus_task(TODO_FIRST_ID).unwrap();
    assert!(app.todo_panel.is_visible());
    assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &expected);
}

#[test_case(false; "stable_id_lookup")]
#[test_case(true; "cached_route")]
fn sticky_todos_focused_resumption_refreshes_the_task_name(cached: bool) {
    let mut app = sticky_todo_app();
    app.focus_task(TODO_FIRST_ID).unwrap();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    finish_subagent(&mut app, TODO_FIRST_ID, false);
    if !cached {
        app.chat_index.remove(TODO_FIRST_ID);
    }
    let mut continued = subagent_info(TODO_NEXT_CALL, TODO_SECOND_NAME);
    continued.task_id = TODO_FIRST_ID.into();
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta {
            text: TODO_FIRST_TEXT.into(),
        },
        continued,
    ));
    assert_sticky_todo_source(
        &mut app,
        Some((TODO_FIRST_ID, TODO_SECOND_NAME)),
        &sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending),
    );
    assert!(!app.todo_panel.progress_tip().contains(TODO_FIRST_NAME));
}

#[test]
fn a_running_task_composer_gives_its_todo_hint_slot_to_guide_and_replace() {
    let mut app = sticky_todo_app();
    let (steer_tx, _steer_rx) = caudra_agent::steering_queue();
    let mut info = subagent_info(TODO_FIRST_ID, TODO_FIRST_NAME);
    info.steer_tx = Some(steer_tx);
    with_task_guidance(&mut app).observe_as_session(&Envelope {
        event: AgentEvent::TextDelta {
            text: String::new(),
        },
        subagent: Some(info),
        run_id: app.run_id,
        task: None,
    });
    app.focus_task(TODO_FIRST_ID).unwrap();
    let _ = rendered(&mut app);
    assert!(app.chord_hint_hit.is_none());
    let admissions: Vec<_> = app.admission_hits.iter().map(|hit| hit.admission).collect();
    assert_eq!(
        admissions,
        [
            caudra_agent::PromptAdmission::Steer,
            caudra_agent::PromptAdmission::Interrupt
        ]
    );
}

fn sticky_todo_history(call: &str) -> Vec<Message> {
    vec![
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                call,
                TODOWRITE_TOOL_NAME,
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
    ]
}

#[test_case(false, false; "both_latest_lists")]
#[test_case(false, true; "task_latest_empty")]
#[test_case(true, false; "main_latest_empty")]
#[test_case(true, true; "both_latest_empty")]
fn sticky_todos_session_restore_uses_each_chats_latest_list(main_empty: bool, task_empty: bool) {
    let (_temp, storage, _, mut app) = tempdir_app();
    let main = if main_empty {
        Vec::new()
    } else {
        sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed)
    };
    let task = if task_empty {
        Vec::new()
    } else {
        sticky_todo(TODO_FIRST_TEXT, TodoStatus::InProgress)
    };
    let session = app.state.session_mut();
    for (id, text, latest) in [
        (MAIN_TASK_ID, TODO_MAIN_TEXT, &main),
        (TODO_FIRST_ID, TODO_FIRST_TEXT, &task),
    ] {
        let latest_call = format!("{id}-{TODO_NEXT_CALL}");
        let mut messages = sticky_todo_history(id);
        messages.extend(sticky_todo_history(&latest_call));
        let history = crate::history_items(&messages);
        if id == MAIN_TASK_ID {
            session.replace_messages(history);
        } else {
            session.set_subagent_messages(id.into(), history);
        }
        session.insert_tool_output(
            id.into(),
            ToolOutput::TodoList(sticky_todo(text, TodoStatus::Pending)),
        );
        session.insert_tool_output(latest_call, ToolOutput::TodoList(latest.clone()));
    }
    session.set_subagents(vec![StoredSubagent {
        tool_use_id: TODO_FIRST_ID.into(),
        parent_tool_use_id: None,
        root_tool_use_id: None,
        name: TODO_FIRST_NAME.into(),
        model: None,
        thinking: None,
        fast: false,
        outcome: StoredSubagentOutcome::Done,
    }]);
    session.save(&storage).unwrap();
    app.state.session = Arc::new(AppSession::load(app.state.session.id, &storage).unwrap());
    app.restore_display();
    assert_eq!(app.chats.len(), 2);
    assert_sticky_todo_source(&mut app, None, &main);
    app.focus_task(TODO_FIRST_ID).unwrap();
    assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &task);
    if !task_empty {
        press_chord(&mut app, chord::PLAN_TOGGLE);
        assert!(app.todo_panel.is_visible());
        assert_sticky_todo_source(&mut app, Some((TODO_FIRST_ID, TODO_FIRST_NAME)), &task);
    }
    app.focus_task(MAIN_TASK_ID).unwrap();
    assert_sticky_todo_source(&mut app, None, &main);
}

#[test]
fn sticky_todos_new_session_resets_lists_source_and_reveal_preference() {
    let mut app = sticky_todo_app();
    app.focus_task(TODO_FIRST_ID).unwrap();
    press_chord(&mut app, chord::PLAN_TOGGLE);
    app.reset_session();
    assert_eq!(app.active_chat, 0);
    assert_eq!(app.chats.len(), 1);
    assert_sticky_todo_source(&mut app, None, &[]);
    app.status = Status::Streaming;
    app.run_id = 1;
    let main = sticky_todo(TODO_MAIN_TEXT, TodoStatus::Pending);
    publish_sticky_todos(&mut app, None, main.clone());
    assert!(!app.todo_panel.is_visible());
    assert_sticky_todo_source(&mut app, None, &main);
}

#[test_case(false; "dismissed_main_plan")]
#[test_case(true; "visible_main_plan")]
fn sticky_todos_task_chord_ignores_ready_main_plan_but_main_keeps_plan_priority(
    plan_visible: bool,
) {
    let mut app = plan_app();
    if !plan_visible {
        app.plan_form.hide();
    }
    publish_sticky_todos(
        &mut app,
        None,
        sticky_todo(TODO_MAIN_TEXT, TodoStatus::Completed),
    );
    publish_sticky_todos(
        &mut app,
        Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
        sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending),
    );
    app.focus_task(TODO_FIRST_ID).unwrap();
    assert!(matches!(app.chord_subject(), Some((ChordTopic::Todo, _))));
    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(app.todo_panel.is_visible());
    assert_eq!(app.plan_form.is_visible(), plan_visible);
    assert_sticky_todo_source(
        &mut app,
        Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
        &sticky_todo(TODO_FIRST_TEXT, TodoStatus::Pending),
    );
    let screen = rendered(&mut app);
    assert!(
        screen.contains(&format!("Todos · Task: {TODO_FIRST_NAME} · 0/1")),
        "{screen}"
    );
    assert!(!app.plan_form_takes_input());
    assert_eq!(app.plan_form_active(), plan_visible);
    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(!app.todo_panel.is_visible());
    assert_eq!(app.plan_form.is_visible(), plan_visible);
    app.focus_task(MAIN_TASK_ID).unwrap();
    if plan_visible {
        press_chord(&mut app, chord::PLAN_TOGGLE);
    }
    assert!(!app.plan_form.is_visible());
    assert!(matches!(app.chord_subject(), Some((ChordTopic::Plan, _))));
    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(app.plan_form.is_visible());
    assert!(!app.todo_panel.is_visible());
    assert!(app.state.plan.is_ready());
}

/// A task transcript pauses on its own, so resuming it must leave the main
/// chat waiting behind it exactly as it was.
#[test]
fn a_subagent_footer_resumes_only_its_own_transcript() {
    let mut app = read_only_task_app();
    fill_transcript(&mut app);
    app.update(Msg::Key(kb::SCROLL_TOP.to_key_event()));
    assert!(!app.chats[app.active_chat].auto_scroll());
    let main_scroll = app.chats[0].scroll_top();

    click_status(&mut app, StatusBarHitTarget::ResumeAutoScroll);

    assert!(app.chats[app.active_chat].auto_scroll());
    assert_eq!(app.chats[0].scroll_top(), main_scroll);
}

#[test_case(false, false; "main")]
#[test_case(true, false; "child")]
#[test_case(false, true; "stale_main")]
#[test_case(true, true; "stale_child")]
fn activity_task_chip_opens_picker_and_clears_hover_in_any_chat(child: bool, stale: bool) {
    let mut app = app_with_subagent();
    if child {
        app.focus_task(TASK_ID).unwrap();
    }
    let active_chat = app.active_chat;
    let hit = status_hit(&mut app, StatusBarHitTarget::Tasks);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Tasks));
    if stale {
        finish_subagent(&mut app, TASK_ID, false);
    }
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(
            app.update(mouse_event(kind, hit.area.x, hit.area.y))
                .is_empty()
        );
    }
    assert!(app.task_picker.is_open());
    assert_eq!(app.active_chat, active_chat);
    assert_eq!(app.status_hover, None);
    assert!(app.task_hint_text().is_some());
}

#[test]
fn activity_task_hits_clear_on_resize_and_completion_but_composer_hint_remains() {
    let mut app = app_with_subagent();
    status_hit(&mut app, StatusBarHitTarget::Tasks);
    rendered_wide(&mut app, 1);
    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::Tasks)
    );
    status_hit(&mut app, StatusBarHitTarget::Tasks);
    finish_subagent(&mut app, TASK_ID, false);
    assert_eq!(app.task_activity().agents, 0);
    rendered(&mut app);
    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::Tasks)
    );
    assert!(app.task_hint_text().is_some());
    app.tasks_browse();
    assert!(app.task_picker.is_open());
}

#[test]
fn task_status_back_button_focuses_main_chat() {
    let mut app = app_with_subagent();
    app.focus_task(TASK_ID).unwrap();
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();

    assert!(buffer_text(terminal.backend().buffer()).contains("[< Main] research"));
    let area = app
        .status_hits
        .iter()
        .find(|hit| hit.target == StatusBarHitTarget::BackToMain)
        .expect("task back button should be visible")
        .area;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        area.x,
        area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        area.x,
        area.y,
    ));

    assert_eq!(app.active_chat, 0);
}

#[test]
fn modal_blocks_task_status_back_button() {
    let mut app = app_with_subagent();
    app.focus_task(TASK_ID).unwrap();
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let area = app
        .status_hits
        .iter()
        .find(|hit| hit.target == StatusBarHitTarget::BackToMain)
        .expect("task back button should be visible")
        .area;
    app.help_modal.toggle();

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        area.x,
        area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        area.x,
        area.y,
    ));

    assert_eq!(app.active_chat, 1);
}

const LATER_REPLACEMENT: &str = "stop and list the handlers";

#[test]
fn replace_in_a_task_chat_stops_its_turn_and_supersedes_the_waiting_replacement() {
    let (mut app, steer_queue, receiver) = running_task_chat();
    let turn = armed_turn(&receiver);
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(!turn.is_cancelled());

    app.subagent_input_box.set_input(TASK_REPLACEMENT.into());
    let actions = press_chord(&mut app, chord::INTERRUPT_PROMPT);

    assert!(actions.is_empty());
    assert!(turn.is_cancelled());
    assert!(app.subagent_input_box.buffer.value().is_empty());
    app.subagent_input_box.set_input(LATER_REPLACEMENT.into());
    press_chord(&mut app, chord::INTERRUPT_PROMPT);
    let interrupt = Some(caudra_agent::PromptAdmission::Interrupt);
    let steer = Some(caudra_agent::PromptAdmission::Steer);
    assert_eq!(
        task_queue_rows(&app),
        [
            (LATER_REPLACEMENT.to_owned(), interrupt),
            (TASK_GUIDANCE.to_owned(), steer),
        ]
    );
    assert_eq!(
        steer_queue
            .entries()
            .into_iter()
            .map(|entry| (entry.text, Some(entry.admission)))
            .collect::<Vec<_>>(),
        [
            (TASK_GUIDANCE.to_owned(), steer),
            (LATER_REPLACEMENT.to_owned(), interrupt),
        ]
    );
}

/// The task says which consumed item was its replacement, and only that one marks the turn
/// it stopped as cancelled before its prompt.
#[test_case(true; "a_replacement")]
#[test_case(false; "guidance")]
fn a_consumed_replacement_cancels_the_turn_on_screen(replaced: bool) {
    let (mut app, steer_queue, receiver) = running_task_chat();
    app.subagent_input_box.set_input(TASK_REPLACEMENT.into());
    press_chord(&mut app, chord::INTERRUPT_PROMPT);
    let (id, _) = receiver.take_replacement().unwrap();
    let mut info = subagent_info(TASK_ID, RESEARCH_NAME);
    info.steer_tx = Some(steer_queue.clone());

    app.update(subagent_msg_with_info(
        AgentEvent::QueueItemConsumed {
            id,
            message_id: None,
            text: TASK_REPLACEMENT.into(),
            images: Vec::new(),
            replaced,
        },
        info,
    ));

    assert!(app.active_queue_entries().is_empty());
    let chat = &app.chats[1];
    let count = chat.message_count();
    let cancelled = (0..count).any(|index| chat.message_at(index).unwrap().text == CANCEL_MSG);
    assert_eq!(cancelled, replaced);
    if replaced {
        assert_eq!(chat.message_at(count - 2).unwrap().text, CANCEL_MSG);
    }
    assert_eq!(chat.last_message_text(), TASK_REPLACEMENT);
}

/// A replacement the agent or another client queued takes the task's open question with the
/// turn it stopped.
#[test_case(true; "a_replacement")]
#[test_case(false; "guidance")]
fn a_consumed_replacement_closes_the_tasks_question(replaced: bool) {
    let mut app = app_with_subagent();
    app.update(subagent_msg(server_question(None), TASK_ID, None));
    assert!(app.question_form.is_open());

    app.update(subagent_msg(
        AgentEvent::QueueItemConsumed {
            id: QueueItemId::new(),
            message_id: None,
            text: TASK_REPLACEMENT.into(),
            images: Vec::new(),
            replaced,
        },
        TASK_ID,
        None,
    ));

    assert_eq!(app.question_form.is_open(), !replaced);
    assert_eq!(app.question_subagent.is_none(), replaced);
}

#[test]
fn replacing_a_task_that_stopped_returns_the_draft() {
    let (mut app, steer_queue, receiver) = running_task_chat();
    drop(receiver);
    app.subagent_input_box.set_input(TASK_REPLACEMENT.into());

    let actions = app.handle_task_admission(caudra_agent::PromptAdmission::Interrupt);

    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text(), Some(TASK_NOT_RUNNING));
    assert_eq!(app.subagent_input_box.buffer.value(), TASK_REPLACEMENT);
    assert!(steer_queue.entries().is_empty());
}

#[test]
fn toggling_task_delivery_reaches_the_registry() {
    let (mut app, steer_queue, _receiver) = focused_task_composer();
    let (other_queue, _other_receiver) = caudra_agent::steering_queue();
    let mut other = subagent_info(OTHER_TASK_ID, RESEARCH_NAME);
    other.steer_tx = Some(other_queue.clone());
    app.task_guidance
        .as_ref()
        .expect(REGISTRY_HELD)
        .observe_as_session(&Envelope {
            event: AgentEvent::TextDelta {
                text: String::new(),
            },
            subagent: Some(other),
            run_id: app.run_id,
            task: None,
        });
    app.subagent_input_box.set_input("first".into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.focus_active_queue();

    app.update(Msg::Key(key(KeyCode::Char('b'))));

    let together = caudra_agent::QueueDelivery::TogetherNextTurn;
    assert_eq!(steer_queue.delivery(), together);
    assert_eq!(app.active_queue_delivery(), Some(together));
    let separate = caudra_agent::QueueDelivery::Separate;
    assert_eq!(app.queue.delivery(), separate);
    assert_eq!(other_queue.delivery(), separate);
}

#[test]
fn guiding_a_task_the_registry_no_longer_holds_continues_it() {
    let (mut app, steer_queue, receiver) = running_task_chat();
    drop(receiver);
    app.subagent_input_box.set_input(TASK_GUIDANCE.into());

    app.handle_task_admission(caudra_agent::PromptAdmission::Steer);

    assert!(steer_queue.entries().is_empty());
    assert_eq!(app.subagent_input_box.buffer.value(), TASK_GUIDANCE);
    assert_eq!(
        app.status_bar.flash_text(),
        Some(crate::app::tasks::CONTINUATION_UNAVAILABLE)
    );
}

#[test]
fn finished_task_mouse_action_moves_unsent_item_to_main() {
    const STEER: &str = "report the failure";
    let (mut app, _steer_queue, _receiver) = focused_task_composer();
    app.subagent_input_box.set_input(STEER.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
    close_subagent_transcript(&mut app, TASK_ID);

    click_queue_action(&mut app, QueueAction::Select);
    queue_menu_action(&mut app, QueueActionKind::MoveMain);

    assert!(!app.unsent_subagent_steers.contains_key(TASK_ID));
    assert_eq!(app.queue.panel_entries()[0].text, STEER);
}

#[test]
fn checkpoint_persists_observations_without_using_them_as_title() {
    let mut app = test_app();
    let initial_title = app.state.session.title.clone();
    let _history = attach_live_history(
        &mut app,
        vec![
            Message::observation("build failed".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "I will fix it".into(),
                }],
                ..Default::default()
            },
        ],
    );

    app.checkpoint();

    assert_eq!(app.state.session.messages().len(), 2);
    assert!(matches!(
        app.state.session.messages()[0].kind,
        HistoryItemKind::User {
            origin: UserOrigin::Observation,
            ..
        }
    ));
    assert_eq!(app.state.session.title, initial_title);
}

#[test_case(false; "new_session")]
#[test_case(true; "fork")]
fn peer_controls_are_not_inherited_by_new_session_ids(fork: bool) {
    let mut app = test_app();
    app.suppress_background_wakes(tasks::WAKES_SUPPRESSED_RUN_CANCELLED);
    app.state.session_mut().meta.peer_controls = Some(stored_peer_controls());
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(PEER_CONTROL_PROMPT.into()),
    );
    app.checkpoint_now();
    let old_id = app.state.session.id;
    if fork {
        let source = app.state.session.messages()[0].id;
        let child = app.fork_at(DisplaySource::User(source)).unwrap();
        assert_ne!(child.session.id, old_id);
        assert_eq!(child.session.meta.peer_controls, None);
        assert!(!child.session.meta.automatic_wakes_suppressed);
    } else {
        assert!(!app.reset_session().is_empty());
        app.checkpoint_now();
        assert_ne!(app.state.session.id, old_id);
        assert_eq!(app.state.session.meta.peer_controls, None);
        assert!(!app.automatic_wakes_suppressed);
        assert!(!app.state.session.meta.automatic_wakes_suppressed);
    }
}

#[test]
fn reload_leaves_empty_session_unpersisted_on_disk() {
    let (tmp, _dir, writer, mut app) = tempdir_app();
    app.execute_command(cmd("/reload"), 0);
    drain_writer(app, writer);

    let sessions_dir = tmp.path().join(caudra_storage::sessions::SESSIONS_DIR);
    let entries = std::fs::read_dir(&sessions_dir)
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(entries, 0);
}

#[test_case(CONTEXT_COMMAND, true, None ; "summary")]
#[test_case(CONTEXT_UPPERCASE_COMMAND, true, None ; "uppercase_command")]
#[test_case(CONTEXT_ALL_TRAILING_COMMAND, true, None ; "all_trailing_whitespace")]
#[test_case(CONTEXT_EXCESS_ARGS_COMMAND, false, Some(CONTEXT_USAGE) ; "excess_args")]
fn focused_task_context_command_is_local(
    command: &str,
    expected_open: bool,
    expected_flash: Option<&str>,
) {
    let (mut app, _steer_rx) = steerable_task_app();

    let actions = type_and_submit(&mut app, command);

    assert!(actions.is_empty());
    assert!(task_steers(&app).is_empty());
    assert_eq!(app.context_modal.is_open(), expected_open);
    assert_eq!(app.status_bar.flash_text(), expected_flash);
}

#[test_case(TOOLS_COMMAND, true, None ; "summary")]
#[test_case(TOOLS_UPPERCASE_COMMAND, true, None ; "uppercase_command")]
#[test_case(TOOLS_EXCESS_ARGS_COMMAND, false, Some(TOOLS_USAGE) ; "excess_args")]
fn tools_command_is_local_in_both_the_main_chat_and_a_task(
    command: &str,
    expected_open: bool,
    expected_flash: Option<&str>,
) {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, command);
    assert!(actions.is_empty());
    assert_eq!(app.tools_modal.is_open(), expected_open);
    assert_eq!(app.status_bar.flash_text(), expected_flash);

    let (mut task, _steer_rx) = steerable_task_app();
    let actions = type_and_submit(&mut task, command);
    assert!(actions.is_empty());
    assert!(task_steers(&task).is_empty());
    assert_eq!(task.tools_modal.is_open(), expected_open);
}

#[test_case(SKILLS_COMMAND, true, None ; "summary")]
#[test_case(SKILLS_EXCESS_ARGS_COMMAND, false, Some(SKILLS_USAGE) ; "excess_args")]
fn skills_command_is_local_in_both_the_main_chat_and_a_task(
    command: &str,
    expected_open: bool,
    expected_flash: Option<&str>,
) {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, command);
    assert!(actions.is_empty());
    assert_eq!(app.skills_modal.is_open(), expected_open);
    assert_eq!(app.status_bar.flash_text(), expected_flash);

    let (mut task, _steer_rx) = steerable_task_app();
    let actions = type_and_submit(&mut task, command);
    assert!(actions.is_empty());
    assert!(task_steers(&task).is_empty());
    assert_eq!(task.skills_modal.is_open(), expected_open);
}

#[test_case(true  ; "completed_call_targets_result")]
#[test_case(false ; "incomplete_call_targets_call")]
fn tool_revert_uses_last_atomic_completed_item(completed: bool) {
    let mut app = test_app();
    let mut messages = vec![
        Message::user("run tool".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "call-1",
                "read",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
    ];
    if completed {
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: "result".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        });
    }
    let items = crate::history_items(&messages);
    let call_id = items
        .iter()
        .find(|item| matches!(item.kind, HistoryItemKind::ToolCall { .. }))
        .unwrap()
        .id;
    let expected_head = items.last().unwrap().id;
    app.state.session_mut().replace_messages(items);

    app.revert_to(call_id, RestoreMode::Conversation);
    app.restored_actions();

    assert_eq!(
        crate::session_history_head(&app.state.session),
        Some(expected_head)
    );
}

#[test_case(false; "composer_background")]
#[test_case(true; "workbench_background")]
fn relocation_outside_press_dismisses_without_reaching_the_background(workbench: bool) {
    let mut app = test_app();
    app.update(Msg::Paste(RELOCATION_DRAFT.into()));
    if workbench {
        app.run_builtin(BuiltinAction::Workbench);
    }
    open_relocation_picker(&mut app);
    rendered(&mut app);
    let (column, row) = OUTSIDE_MODAL;
    assert!(
        app.update(mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            column,
            row
        ))
        .is_empty()
    );
    assert!(!app.session_relocation_picker.is_open());
    assert_eq!(app.workbench.is_open(), workbench);
    assert!(app.selection_state.is_none());
    assert_eq!(app.input_box.buffer.value(), RELOCATION_DRAFT);
}

/// Nothing else is in flight while a task sleeps off its backoff, so the loop
/// has only the countdown to stay awake for.
#[test]
fn a_backgrounded_tasks_backoff_keeps_the_loop_awake() {
    let mut app = app_with_retrying_subagent();
    app.status = Status::Idle;
    assert_eq!(app.active_chat, 0);

    assert!(app.has_lifecycle_work(), "{BACKOFF_SLEPT}");
    assert!(app.chats[1].cadence().moves());
    assert_eq!(app.chats[1].task_outcome(), None);

    assert!(matches!(
        &app.cancel_subagent(TASK_ID.into())[..],
        [Action::CancelSubagent { tool_use_id }] if tool_use_id == TASK_ID
    ));
    assert!(app.chats[1].retry().is_none());
    assert_eq!(app.chats[1].task_outcome(), Some(TaskOutcome::Killed));
    assert!(!app.has_lifecycle_work());
}

#[test]
fn auth_required_in_subagent_shows_in_both_chats() {
    let mut app = app_with_subagent_id("sub1");
    app.update(subagent_msg(
        AgentEvent::AuthRequired {
            request_id: AUTH_REQUEST.into(),
            refused: None,
        },
        "sub1",
        Some("research"),
    ));

    assert_eq!(app.chats[1].last_message_text(), AUTH_EXPIRED_MSG);
    assert_eq!(app.chats[0].last_message_text(), AUTH_EXPIRED_MSG);
    assert_eq!(
        app.pending_input,
        PendingInput::AuthRetry {
            waiters: HashMap::from([(Some("sub1".into()), AUTH_REQUEST.into())])
        }
    );
}

#[test]
fn auth_retry_in_subagent_routes_to_subagent_channel() {
    let (mut app, sub_rx, main_rx) = app_with_subagent_tx("sub1");
    app.update(subagent_msg(
        AgentEvent::AuthRequired {
            request_id: sub_rx.request_id().to_owned(),
            refused: None,
        },
        "sub1",
        Some("research"),
    ));
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(actions.is_empty());
    assert_eq!(app.pending_input, PendingInput::None);
    assert_eq!(sub_rx.try_recv().unwrap(), "");
    assert!(main_rx.try_recv().is_err());
}

#[test]
fn cancel_clears_subagent_auth_retry() {
    let (mut app, sub_rx, _main_rx) = app_with_subagent_tx("sub1");
    app.update(subagent_msg(
        AgentEvent::AuthRequired {
            request_id: sub_rx.request_id().to_owned(),
            refused: None,
        },
        "sub1",
        Some("research"),
    ));

    cancel_app(&mut app);

    assert_eq!(app.pending_input, PendingInput::None);
    assert!(sub_rx.try_recv().is_err());
}

#[test]
fn an_auth_answer_uses_its_id_without_subagent_sender_metadata() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let main_rx = pending_answer(&mut app);

    app.pending_input = PendingInput::AuthRetry {
        waiters: HashMap::from([(Some("nonexistent".into()), main_rx.request_id().to_owned())]),
    };
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(main_rx.try_recv().unwrap(), "");
    assert_eq!(app.pending_input, PendingInput::None);
}

/// A side answer's spend reaches the ledger once, from the session's
/// writer, and a client's follow-up asked as the answer lands never waits on
/// that write, even when it is stopped at once.
#[test_case(false, false; "main_asked_here")]
#[test_case(true, false; "main_asked_remotely")]
#[test_case(false, true; "task_asked_here")]
#[test_case(true, true; "task_asked_remotely")]
fn a_btw_answer_is_ledgered_once_and_its_follow_up_never_waits_on_it(remote: bool, task: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let (provider, script) = gated_provider();
    ready_for_btw(&mut app, Arc::clone(&provider));
    let _live = task
        .then(|| task_btw_source_over(&mut app, TaskSource::Live, Some(provider)))
        .flatten();
    let task_id = task.then(|| TASK_ID.to_owned());
    let held = writer.pause();
    let asked = aside_asked_by(
        &mut app,
        task_id.clone(),
        AsidePrompt::Question(BTW_QUESTION.into()),
        remote.then(remote_controller),
    );
    assert!(
        matches!(asked, AsideAdmission::Started { .. }),
        "{BTW_NOT_SENT}"
    );
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_reply();

    let AsideAdmission::Started { run_id, .. } = aside_asked_by(
        &mut app,
        task_id,
        AsidePrompt::Question(BTW_FOLLOW_UP.into()),
        Some(remote_controller()),
    ) else {
        panic!("{BTW_NOT_SENT}")
    };
    assert!(stop_controlled_aside(&mut app, run_id));
    let unwritten = btw_ledgered(&dir);
    drop(held);
    drain_writer(app, writer);

    assert_eq!(unwritten, None);
    let ledgered = btw_ledgered(&dir).unwrap();
    assert_eq!(ledgered.turns, 1);
    assert_eq!(ledgered.input, QUESTION_BTW_INPUT_TOKENS);
}

#[test]
fn closing_a_btw_answer_leaves_its_request_running() {
    let (held, requests) = flume::unbounded();
    let mut app = btw_app_over(Arc::new(HeldProvider(held)));
    app.start_btw(BTW_QUESTION.into());
    let request = requests.recv_timeout(BTW_RUN_DEADLINE).expect(BTW_NOT_SENT);

    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();

    assert!(!app.btw.is_open());
    assert!(app.btw.is_running(), "{BTW_RUN_KEPT}");
    assert_eq!(
        request.try_recv(),
        Err(flume::TryRecvError::Empty),
        "{BTW_RUN_KEPT}"
    );
}

const TASK_REPLY_IN_GAP: &str = "The cache keys on the request prefix.";

const TASK_REPLY_AFTER_RELOAD: &str = "Checked the eviction path too.";

const TASK_CHAT_STALE: &str = "a reload must rebuild an open task's chat from its live transcript";

/// A task's chat holds only what the tab read when the session cut the tab, while the
/// task's live transcript went on. The reload rebuilds the chat from that transcript, and
/// the task's next events still land in it.
#[test]
fn a_reload_rebuilds_an_open_task_chat_that_keeps_taking_its_events() {
    let mut app = app_with_subagent_id(TASK_ID);
    let store = ContextStore::new();
    app.context_store = Some(store.clone());
    let transcript = [
        Message::user(TASK_BTW_REQUEST.into()),
        assistant_message(TASK_REPLY_IN_GAP),
    ];
    let _live = store
        .publisher(ContextKey::task(TASK_ID))
        .track_history(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
            crate::history_items(&transcript),
        ))));

    app.reload_after_cut(&SessionSnapshot::default());
    let chat = &app.chats[1];
    let texts: Vec<_> = (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .map(|message| message.text.clone())
        .collect();
    assert_eq!(
        texts,
        [TASK_BTW_REQUEST, TASK_REPLY_IN_GAP],
        "{TASK_CHAT_STALE}"
    );

    app.update(subagent_msg(
        AgentEvent::TextDelta {
            text: TASK_REPLY_AFTER_RELOAD.into(),
        },
        TASK_ID,
        Some(RESEARCH_NAME),
    ));
    app.chats[1].flush();
    assert_eq!(app.chats[1].message_count(), texts.len() + 1);
    assert_eq!(app.chats[1].last_message_text(), TASK_REPLY_AFTER_RELOAD);
}

const ORIGIN_RESTORED: &str = "dismissing the picker owes the transcript it was opened from";

#[test]
fn a_press_outside_the_task_picker_returns_to_the_origin_transcript() {
    let mut app = app_with_subagent();
    app.focus_task(TASK_ID).unwrap();
    app.tasks_browse();
    let _ = rendered(&mut app);
    app.update(Msg::Key(key(KeyCode::Up)));
    assert_eq!(app.active_chat, 0, "the preview should have moved to Main");

    let (column, row) = OUTSIDE_MODAL;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(!app.task_picker.is_open(), "{LEFT_STANDING}");
    assert_eq!(app.active_chat, 1, "{ORIGIN_RESTORED}");
}

#[test]
fn override_shadows_tab_mode_toggle() {
    let mut app = test_app();
    let initial_mode = app.state.mode;
    let probe = install_override(&mut app, KeyCode::Tab, KeyModifiers::NONE);

    let actions = app.update(Msg::Key(key(KeyCode::Tab)));

    assert!(actions.is_empty());
    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert_eq!(
        app.state.mode, initial_mode,
        "override must consume Tab before the built-in mode toggle runs"
    );
}

#[test]
fn override_shadows_esc_builtin() {
    let mut app = test_app();
    let probe = install_override(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    let actions = app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(actions.is_empty());
    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert!(
        app.last_esc.is_none(),
        "override must consume Esc before the built-in esc handler runs"
    );
}

/// Sessions spawned from Lua have synthetic ids that no ToolDone matches, so
/// SubagentHistory is what finishes their chat.
#[test]
fn subagent_history_finishes_lua_spawned_chat() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "sub".into() },
        "session-abc",
        Some("researcher"),
    ));
    assert_eq!(app.chats.len(), 2);
    assert!(!app.chats[1].is_finished());

    app.update(agent_msg_with_run_id(
        AgentEvent::SubagentHistory {
            task_id: "session-abc".into(),
            parent_tool_use_id: "lua-parent".into(),
            root_tool_use_id: "lua-parent".into(),
            name: "researcher".into(),
            model: SONNET_SPEC.into(),
            messages: vec![],
            spec: None,
        },
        1,
    ));
    assert!(app.chats[1].is_finished());
    assert_eq!(app.chats[1].last_message_text(), DONE_TEXT);
}

#[test]
fn subagent_history_without_prior_events_creates_persisted_chat() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg_with_run_id(
        AgentEvent::SubagentHistory {
            task_id: "failed-task".into(),
            parent_tool_use_id: "task-call".into(),
            root_tool_use_id: "task-call".into(),
            name: "failed researcher".into(),
            model: SONNET_SPEC.into(),
            messages: vec![],
            spec: Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
        },
        1,
    ));

    assert_eq!(app.chats.len(), 2);
    assert!(app.chats[1].is_finished());
    assert!(app.state.session.subagent_messages()["failed-task"].is_empty());
    assert!(
        app.state
            .session
            .subagents()
            .iter()
            .any(|subagent| subagent.tool_use_id == "failed-task")
    );
}

#[test]
fn stale_cancelled_subagent_history_is_still_persisted() {
    let mut app = test_app();
    app.run_id = 2;
    for item in crate::history_items(&[Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: "task-call".into(),
            name: "task".into(),
            input: serde_json::json!({}),
            thought_signature: None,
        }],
        ..Message::default()
    }]) {
        app.state.session_mut().push_message(item);
    }

    app.update(agent_msg_with_run_id(
        AgentEvent::SubagentHistory {
            task_id: "cancelled-task".into(),
            parent_tool_use_id: "task-call".into(),
            root_tool_use_id: "task-call".into(),
            name: "cancelled researcher".into(),
            model: SONNET_SPEC.into(),
            messages: vec![Message::user("partial transcript".into())],
            spec: Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
        },
        1,
    ));

    assert_eq!(app.chats.len(), 1);
    assert!(!app.state.session.subagent_messages()["cancelled-task"].is_empty());
    assert!(
        app.state
            .session
            .subagents()
            .iter()
            .any(|subagent| subagent.tool_use_id == "cancelled-task")
    );
}

#[test]
fn stale_subagent_history_from_inactive_branch_is_ignored() {
    let mut app = test_app();
    app.run_id = 2;

    app.update(agent_msg_with_run_id(
        AgentEvent::SubagentHistory {
            task_id: "abandoned-task".into(),
            parent_tool_use_id: "abandoned-call".into(),
            root_tool_use_id: "abandoned-call".into(),
            name: "abandoned researcher".into(),
            model: SONNET_SPEC.into(),
            messages: vec![Message::user("future transcript".into())],
            spec: Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
        },
        1,
    ));

    assert!(
        !app.state
            .session
            .subagent_messages()
            .contains_key("abandoned-task")
    );
}

#[test]
fn stale_batched_subagent_history_uses_active_root_call() {
    let mut app = test_app();
    app.run_id = 2;
    for item in crate::history_items(&[Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: "batch-call".into(),
            name: "batch".into(),
            input: serde_json::json!({}),
            thought_signature: None,
        }],
        ..Message::default()
    }]) {
        app.state.session_mut().push_message(item);
    }

    app.update(agent_msg_with_run_id(
        AgentEvent::SubagentHistory {
            task_id: "batched-task".into(),
            parent_tool_use_id: "batch-child-call".into(),
            root_tool_use_id: "batch-call".into(),
            name: "batched researcher".into(),
            model: SONNET_SPEC.into(),
            messages: vec![Message::user("partial transcript".into())],
            spec: Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
        },
        1,
    ));

    assert!(
        app.state
            .session
            .subagent_messages()
            .contains_key("batched-task")
    );
    assert!(
        app.state
            .session
            .subagent_messages()
            .contains_key("batch-child-call")
    );
}

#[test]
fn a_subagent_request_stages_the_card_in_its_own_chat() {
    let mut app = app_with_subagent();
    for event in [
        AgentEvent::ToolPending {
            id: STAGED_CALL_ID.into(),
            name: "bash".into(),
        },
        permission_event(STAGED_CALL_ID, STAGED_COMMAND),
    ] {
        app.update(subagent_msg(event, TASK_ID, Some(RESEARCH_NAME)));
    }

    assert_eq!(
        card_stage(&app, 1, STAGED_CALL_ID),
        Some(CallStage::AwaitingApproval),
        "{APPROVAL_STAGED_MSG}"
    );
}

#[test]
fn single_or_stale_esc_in_subagent_flashes() {
    let mut app = app_with_active_subagent();
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text().unwrap(), FLASH_CANCEL);

    app.last_esc = Some(Instant::now().checked_sub(Duration::from_secs(10)).unwrap());
    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(actions.is_empty());
    assert!(!app.chats[1].is_finished());
}

#[test_case(false, Duration::ZERO ; "read_only_without_ordinary_flash")]
#[test_case(false, LONG_FLASH_DURATION ; "read_only_with_long_ordinary_flash")]
#[test_case(true, Duration::ZERO ; "composer_without_ordinary_flash")]
#[test_case(true, LONG_FLASH_DURATION ; "composer_with_long_ordinary_flash")]
fn task_esc_confirmation_uses_fixed_window(steerable: bool, flash_duration: Duration) {
    for (elapsed, confirmed) in CONFIRMATION_TIMINGS {
        let (mut app, _steer_rx) = if steerable {
            let (app, _steer_tx, steer_rx) = focused_task_composer();
            (app, Some(steer_rx))
        } else {
            (app_with_active_subagent(), None)
        };
        assert_eq!(app.active_subagent_has_composer(), steerable);
        app.status_bar.flash_duration = flash_duration;

        assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
        assert_eq!(app.status_bar.clear_expired_hint(), Dirty::NO);
        assert_eq!(app.status_bar.flash_text(), Some(FLASH_CANCEL));

        let pressed_at = Instant::now().checked_sub(elapsed).unwrap();
        app.last_esc = Some(pressed_at);
        let actions = app.update(Msg::Key(key(KeyCode::Esc)));

        assert_eq!(app.chats[1].is_finished(), confirmed);
        if confirmed {
            assert!(matches!(
                actions.as_slice(),
                [Action::CancelSubagent { tool_use_id }] if tool_use_id == TASK_ID
            ));
            assert!(app.last_esc.is_none());
        } else {
            assert!(actions.is_empty());
            assert!(
                app.last_esc
                    .is_some_and(|rearmed_at| rearmed_at > pressed_at)
            );
            assert_eq!(app.status_bar.flash_text(), Some(FLASH_CANCEL));
        }
    }
}

#[test]
fn cancel_subagent_removes_its_auth_waiter() {
    let (mut app, sub_rx, _main_rx) = app_with_subagent_tx(TASK_ID);
    app.update(subagent_msg(
        AgentEvent::AuthRequired {
            request_id: sub_rx.request_id().to_owned(),
            refused: None,
        },
        TASK_ID,
        None,
    ));
    assert!(matches!(app.pending_input, PendingInput::AuthRetry { .. }));
    app.run_builtin(BuiltinAction::NextChat);
    assert_eq!(app.active_chat, 1);
    app.last_esc = Some(Instant::now());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(app.pending_input, PendingInput::None);
}

#[test]
fn subagent_cancel_then_navigate_back_main_unaffected() {
    let mut app = app_with_active_subagent();
    app.last_esc = Some(Instant::now());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(app.chats[1].is_finished());

    app.run_builtin(BuiltinAction::PrevChat);
    assert_eq!(app.active_chat, 0);
    assert_eq!(app.status, Status::Streaming);
    assert!(!app.chats[0].is_finished());
}

#[test_case(false; "restoring")]
#[test_case(true; "subagent_retry")]
fn pane_status_background_lifecycle_work(retrying: bool) {
    let mut app = if retrying {
        app_with_retrying_subagent()
    } else {
        test_app()
    };
    app.status = Status::Idle;
    app.restoring.store(!retrying, Ordering::Relaxed);
    assert_eq!(
        app.pane_status().state,
        PaneState::Working,
        "{PROGRAM_STATUS_AUTOMATIC}"
    );
}

#[test]
fn a_stalled_provider_blocks_the_pane_until_it_answers() {
    let stalled = |provider: &str| {
        AgentEvent::ProviderStall(Some(Box::new(ProviderStall {
            provider: provider.into(),
            model: String::new(),
            cause: StallCause::Spent,
            message: String::new(),
            until_ms: None,
        })))
    };
    let mut app = app_with_active_subagent();
    let status = |app: &App| {
        let status = app.pane_status();
        (status.state, status.label.map(Cow::into_owned))
    };
    let blocked = |label: &str| {
        (
            PaneState::Blocked(Some(BlockKind::Provider)),
            Some(label.to_owned()),
        )
    };

    app.update(subagent_msg(stalled(OTHER_PROVIDER), TASK_ID, None));
    let name = app.chats[1].name.clone();
    let subagent_label = format!("{name}: {OTHER_PROVIDER} has no quota left");
    assert_eq!(status(&app), blocked(&subagent_label));

    app.update(agent_msg(stalled(TEST_PROVIDER)));
    assert_eq!(
        status(&app),
        blocked(&format!("{TEST_PROVIDER} has no quota left"))
    );

    app.update(agent_msg(AgentEvent::ProviderStall(None)));
    assert_eq!(status(&app), blocked(&subagent_label));
    assert_eq!(app.lifecycle_blocker(), None);

    app.last_esc = Some(Instant::now());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(status(&app), (PaneState::Working, None));
}

/// A crash takes the screen without exit's settle: storage holds the last
/// acknowledged save and nothing queued behind it, and the writer the process
/// shares still lands the queued save when it outlives the screen.
#[test]
fn a_screen_dropped_without_settling_reopens_at_its_last_acknowledged_save() {
    let tmp = private_tempdir();
    let dir = StateDir::from_path(tmp.path().to_path_buf());
    let writer = SessionWriter::shared(&dir);
    let mut app = build_app(dir.clone(), Arc::clone(&writer));
    let id = app.state.session.id;
    writer.save_sync(Arc::clone(&app.state.session)).unwrap();
    let pause = writer.pause();
    type_draft_leaving_last_key_waiting(&mut app);
    app.checkpoint_now();

    drop(app);

    assert!(
        AppSession::load(id, &dir)
            .unwrap()
            .meta
            .input_draft
            .is_none()
    );
    drop(pause);
    writer.settle(WRITER_DRAIN_TIMEOUT).unwrap();
    assert_eq!(
        AppSession::load(id, &dir)
            .unwrap()
            .meta
            .input_draft
            .as_deref(),
        Some(TYPED_DRAFT)
    );
}
