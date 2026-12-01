use caudra_storage::id::{CommissionId, SessionId};
use test_case::test_case;

use super::*;

const REPEAT_WORDS_ONE_LEFT: &str = "alpha ";

const TEST_MODEL_SPEC: &str = "anthropic/test-model";

const BASELINE_WRONG: &str = "the baseline must be the model the next turn runs on";

#[test_case(done(), ExitRequest::Success ; "done_exits_success")]
#[test_case(AgentEvent::Error { message: "boom".into() }, ExitRequest::Error ; "error_exits_error")]
fn exit_on_done_flag_triggers_exit(event: AgentEvent, expected: ExitRequest) {
    let mut app = test_app();
    app.exit_on_done = true;
    app.status = Status::Streaming;
    app.run_id = 1;
    let actions = app.update(agent_msg(event));
    assert_eq!(app.exit_request, expected);
    assert!(actions.is_empty());
}

#[test_case(None, false; "processed_before_cancel_stays_exact")]
#[test_case(Some(false), false; "dropped_admission_marks_partial")]
#[test_case(Some(true), false; "dropped_chat_response_marks_partial")]
#[test_case(Some(true), true; "dropped_child_response_marks_partial")]
fn activity_keeps_completed_responses_when_a_run_is_cancelled(
    dropped_model_turn: Option<bool>,
    child: bool,
) {
    let mut app = streaming_app_with_history();
    app.update(agent_msg(AgentEvent::UserExchangeAdmitted {
        group_id: MessageId::generate(),
    }));
    for _ in 0..2 {
        app.update(agent_msg(turn_complete(
            TokenUsage::default(),
            MAIN_MODEL,
            None,
        )));
    }

    app.begin_main_cancel(false, true);
    if let Some(model_turn) = dropped_model_turn {
        let event = if model_turn {
            turn_complete(TokenUsage::default(), MAIN_MODEL, None)
        } else {
            AgentEvent::UserExchangeAdmitted {
                group_id: MessageId::generate(),
            }
        };
        app.update(if child {
            subagent_msg(event, ACTIVITY_TASK, None)
        } else {
            agent_msg(event)
        });
    }
    end_turn(&mut app);
    app.checkpoint();

    let activity = app.state.session.meta.activity.as_ref().unwrap();
    assert_eq!(activity.user_exchanges, 1);
    assert_eq!(activity.main_model_turns, 2);
    assert_eq!(activity.subagent_model_turns, 0);
    assert_eq!(activity.complete, dropped_model_turn.is_none());
}

fn app_with_favorites(favorites: &[&str]) -> App {
    let mut app = test_app();
    app.model_picker
        .set_favorites(favorites.iter().map(|spec| spec.to_string()).collect());
    app
}

#[test]
fn cycling_without_favorites_says_how_to_add_one() {
    let mut app = test_app();

    let actions = app.execute_command(cmd("/model next"), 0);

    assert!(actions.is_empty());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::no_favorites_msg().as_str())
    );
}

#[test]
fn cycling_starts_at_the_first_favorite_and_wraps() {
    let mut app = app_with_favorites(&[FIRST_FAVORITE, SECOND_FAVORITE]);

    assert_eq!(
        asked_for(&press_chord(&mut app, chord::CYCLE_FAVORITE)),
        Some(FIRST_FAVORITE)
    );
    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("{MODEL_SWITCH_PREFIX}{FIRST_FAVORITE}").as_str())
    );

    app.state.model = Model::from_spec(FIRST_FAVORITE).unwrap();
    assert_eq!(
        asked_for(&app.execute_command(cmd("/model next"), 0)),
        Some(SECOND_FAVORITE)
    );

    app.state.model = Model::from_spec(SECOND_FAVORITE).unwrap();
    assert_eq!(
        asked_for(&press_chord(&mut app, chord::CYCLE_FAVORITE)),
        Some(FIRST_FAVORITE)
    );
}

/// The child dispatching for real adopts the chat its brief opened, so the row
/// keeps pointing at the same transcript instead of gaining a second one.
#[test]
fn a_predicted_child_row_survives_adoption_as_the_same_target() {
    let mut app = streaming_app();
    let child_id = format!("{TASK_ID}:1");
    app.update(delegation_msg(vec![delegation(
        &child_id,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    app.update(agent_msg(batch_roster(TASK_ID, 2)));
    click_roster_row(&mut app, &child_id);
    let predicted = app.active_chat;
    app.active_chat = 0;

    app.update(subagent_msg(
        progress_event(SubagentActivity::Responding, 1),
        &child_id,
        Some(SUBAGENT_NAME),
    ));
    click_roster_row(&mut app, &child_id);

    assert_eq!(
        app.active_chat, predicted,
        "the dispatched child reused the chat its brief opened"
    );
    assert_eq!(app.chats.len(), 2, "adoption left no second chat behind");
}

#[test]
fn a_main_switch_asks_the_runtime_to_adopt_its_slot() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    let actions = app.update(agent_msg(AgentEvent::SettingsChanged {
        model: OTHER_MODEL_SPEC.into(),
        thinking: None,
    }));

    assert!(matches!(&actions[..], [Action::AdoptLiveSwitch(spec)] if spec == OTHER_MODEL_SPEC));
}

const RUN_END_PROMPT: &str = "fix the flaky test";

const RUN_END_REPLY: &str = "the fix is in";

const RUN_END_ERROR: &str = "the connection dropped";

const RUN_END_MSG: &str = "the reply a run ends on must be bound to its history";

/// The agent publishes its history before the event that ends the run, so a
/// merge can land while the reply is still streaming and has no row to bind.
#[test_case(done() ; "after_done")]
#[test_case(AgentEvent::Error { message: RUN_END_ERROR.into() } ; "after_error")]
fn the_reply_a_run_ends_on_is_bound_after_an_earlier_merge(end: AgentEvent) {
    let (_temp, _, _, mut app) = tempdir_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.main_chat().push_user_message(RUN_END_PROMPT);
    app.update(agent_msg(AgentEvent::TextDelta {
        text: RUN_END_REPLY.into(),
    }));
    let items = crate::history_items(&[
        Message::user(RUN_END_PROMPT.into()),
        assistant_message(RUN_END_REPLY),
    ]);
    publish_history(&mut app, items.clone());
    app.checkpoint_with(Duration::ZERO);

    app.update(agent_msg(end));

    assert_eq!(
        main_chat_sources(&mut app)[..2],
        [
            Some(DisplaySource::User(items[0].id)),
            Some(DisplaySource::AssistantText(items[1].id)),
        ],
        "{RUN_END_MSG}"
    );
}

/// The whole point of issue 778: a settled session paints nothing at all. Any
/// poller that starts reporting a change on every tick trips this.
#[test]
fn settled_app_owes_no_frame_and_does_not_animate() {
    let mut app = app_without_splash();

    assert_eq!(app.cadence(), Cadence::IDLE);
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
}

/// A session counts the main chat's first snapshot after its tab opens, and no
/// event follows it.
#[test]
fn a_first_context_snapshot_landing_after_attach_owes_one_frame() {
    let mut app = app_without_splash();
    let store = ContextStore::new();
    app.context_store = Some(store.clone());
    app.main_context_pending = true;
    let snapshot = current_context_snapshot(&app);

    assert_owes_one_frame(&mut app, || {
        store.publisher(ContextKey::Main).publish(snapshot);
    });
}

const UPDATE_NOT_STOPPED: &str = "choosing to update must stop every session for the install";

const UPDATE_UNWANTED: &str = "declining must leave the sessions and the banner alone";

const UNAVAILABLE_REASON: &str = "installed by Nix";

fn mid_reply_app() -> App {
    let mut app = streaming_app();
    app.update(agent_msg(AgentEvent::TextDelta { text: "hi".into() }));
    app
}

#[test_case(test_app; "new")]
#[test_case(app_without_splash; "settled")]
#[test_case(mid_reply_app; "streaming")]
fn every_conversation_shows_the_banner(setup: fn() -> App) {
    let (mut app, _notice) = announced(setup);
    assert!(
        rendered(&mut app).contains(UPDATE_HEADLINE),
        "{BANNER_MISSING}"
    );
}

#[test]
fn dismissing_without_a_banner_says_so() {
    let mut app = app_without_splash();
    app.execute_command(cmd(DISMISS_UPDATE_COMMAND), 0);
    assert_eq!(app.status_bar.flash_text(), Some(NO_UPDATE_MSG));
}

#[test]
fn a_press_on_the_banner_text_asks_whether_to_update() {
    let (mut app, _notice) = announced(app_without_splash);
    let _ = rendered(&mut app);
    let text = app.update_text.expect(BANNER_MISSING);
    let actions = app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        text.x,
        text.y,
    ));
    assert!(
        matches!(actions.as_slice(), [Action::OpenUpdatePrompt]),
        "{UPDATE_NOT_ASKED}"
    );
}

#[test_case(UpdateFlow::Restart; "restart")]
#[test_case(UpdateFlow::Exit; "exit")]
fn choosing_to_update_stops_for_the_banners_channel(flow: UpdateFlow) {
    let (mut app, _notice) = announced(app_without_splash);
    app.open_update_prompt(&flow, 0);
    assert!(app.update_prompt.is_open(), "{UPDATE_NOT_ASKED}");
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(
        app.exit_request,
        ExitRequest::Update(UpdateChannel::Preview),
        "{UPDATE_NOT_STOPPED}"
    );
    assert!(
        matches!(actions.as_slice(), [Action::ManualExit]),
        "{UPDATE_NOT_STOPPED}"
    );
}

#[test_case(&[KeyCode::Down, KeyCode::Enter]; "not_now")]
#[test_case(&[KeyCode::Esc]; "escape")]
fn declining_the_update_keeps_everything(keys: &[KeyCode]) {
    let (mut app, notice) = announced(app_without_splash);
    app.open_update_prompt(&UpdateFlow::Restart, 1);
    for &code in keys {
        app.update(Msg::Key(key(code)));
    }
    assert!(!app.update_prompt.is_open(), "{UPDATE_UNWANTED}");
    assert_eq!(app.exit_request, ExitRequest::None, "{UPDATE_UNWANTED}");
    assert!(notice.latest().is_some(), "{UPDATE_UNWANTED}");
}

#[test]
fn an_installation_that_cannot_update_itself_says_why() {
    let (mut app, _notice) = announced(app_without_splash);
    app.open_update_prompt(&UpdateFlow::Unavailable(UNAVAILABLE_REASON.into()), 0);
    assert!(!app.update_prompt.is_open());
    assert_eq!(app.status_bar.flash_text(), Some(UNAVAILABLE_REASON));
}

#[test]
fn pending_copy_not_animating() {
    let mut app = app_without_splash();
    make_pending_copy(&mut app);
    assert_eq!(app.cadence(), Cadence::IDLE);
}

const FOREIGN_CANCEL_UNSHOWN: &str = "a cancel another controller made shows as the tab's own does";

const WITHDRAWN_REPLACEMENT_UNSETTLED: &str =
    "a replacement another controller withdraws leaves the tab as its own withdrawal does";

#[test]
fn a_cancel_another_controller_made_shows_as_the_tab_cancel_does() {
    let mut app = app_with_retrying_subagent();

    app.update(agent_msg(AgentEvent::Done {
        usage: TokenUsage::default(),
        num_turns: 1,
        reason: DoneReason::Cancelled,
    }));

    let chat = &app.chats[0];
    let shown = (0..chat.message_count())
        .filter(|index| chat.message_at(*index).unwrap().text == CANCEL_MSG)
        .count();
    assert_eq!(shown, 1, "{FOREIGN_CANCEL_UNSHOWN}");
    assert_eq!(
        app.chats[1].task_outcome(),
        Some(TaskOutcome::Killed),
        "{FOREIGN_CANCEL_UNSHOWN}"
    );
}

#[test]
fn a_replacement_another_controller_withdraws_settles_the_tab() {
    let mut app = streaming_app();
    let id = caudra_agent::QueueItemId::new();
    app.replacement_item = Some(id);

    app.update(agent_msg_with_run_id(
        AgentEvent::QueueItemRemoved {
            id,
            message_id: None,
            failure: None,
        },
        HOST_EVENT_RUN_ID,
    ));

    assert_eq!(
        (app.replacement_item, app.status.clone()),
        (None, Status::Idle),
        "{WITHDRAWN_REPLACEMENT_UNSETTLED}"
    );
}

#[test]
fn agent_replacement_stops_the_turn_and_supersedes_the_users() {
    let (mut app, _steer_queue, receiver) = running_task_chat();
    let turn = armed_turn(&receiver);
    app.subagent_input_box.set_input(TASK_REPLACEMENT.into());
    press_chord(&mut app, chord::INTERRUPT_PROMPT);
    let id = agent_guides(&mut app, true);
    assert!(turn.is_cancelled());
    assert_eq!(
        task_steers(&app)
            .iter()
            .map(|entry| (entry.id, entry.admission))
            .collect::<Vec<_>>(),
        [(id, caudra_agent::PromptAdmission::Interrupt)]
    );
    assert_eq!(
        task_queue_rows(&app),
        [(
            AGENT_GUIDANCE.to_owned(),
            Some(caudra_agent::PromptAdmission::Interrupt)
        )]
    );
}

#[test]
fn stale_events_ignored_after_run_id_increment() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let receiver = attach_processing_queue(&mut app);

    let cancelled_run = app.run_id;
    cancel_app(&mut app);
    receiver.clear_active_run();
    app.update(agent_msg_with_run_id(
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason: DoneReason::Cancelled,
        },
        1,
    ));
    let actions = type_and_submit(&mut app, "new prompt");
    assert!(matches!(&actions[0], Action::SendMessage(i) if i.message == "new prompt"));
    let active_run = app.run_id;

    app.update(agent_msg_with_run_id(
        AgentEvent::TextDelta {
            text: "stale text".into(),
        },
        cancelled_run,
    ));
    assert_eq!(app.chats[0].last_message_text(), "new prompt");

    app.update(agent_msg_with_run_id(
        AgentEvent::TextDelta {
            text: "new text".into(),
        },
        active_run,
    ));
    app.chats[0].flush();
    assert_eq!(app.chats[0].last_message_text(), "new text");
}

const RUN_CMDLINE_REJECTED: &str = "a rejected cmdline must not run anything";

#[test_case("/new" ; "plain")]
#[test_case("/NEW" ; "uppercase")]
#[test_case("  /new  " ; "surrounding_whitespace")]
#[test_case("new" ; "missing_slash")]
fn run_cmdline_executes_builtin(cmdline: &str) {
    let mut app = test_app();

    let actions = app.run_cmdline(cmdline, 0).unwrap();

    assert!(matches!(&actions[..], [Action::RequestNewSession]));
}

const WATCH_GUIDANCE: &str = "use the release branch";

#[test]
fn a_tab_watching_a_commission_sends_what_is_typed_as_guidance() {
    let mut app = test_app();
    app.commission_watch = Some(Box::new(CommissionWatch {
        commission: CommissionId::generate(),
        assignee: "@builder".into(),
        machine: "laptop".into(),
        opener: SessionId::generate(),
    }));

    let actions = type_and_submit(&mut app, WATCH_GUIDANCE);

    assert!(
        matches!(
            &actions[..],
            [Action::SteerCommission(Steer::Guide { text, interrupt: false })] if text == WATCH_GUIDANCE
        ),
        "{}",
        actions.len()
    );
}

#[test_case(&format!("/watch guide {WATCH_GUIDANCE}"), Steer::Guide { text: WATCH_GUIDANCE.into(), interrupt: false } ; "guide")]
#[test_case(&format!("/watch interrupt {WATCH_GUIDANCE}"), Steer::Guide { text: WATCH_GUIDANCE.into(), interrupt: true } ; "interrupt")]
#[test_case(&format!("/watch cancel {WATCH_GUIDANCE}"), Steer::Cancel { reason: WATCH_GUIDANCE.into() } ; "cancel")]
fn watch_steers_the_commission_the_tab_watches(cmdline: &str, steer: Steer) {
    let mut app = test_app();
    app.features = FeatureFlags::NONE.with(Feature::Serve);

    let actions = app.run_cmdline(cmdline, 0).unwrap();

    assert!(
        matches!(&actions[..], [Action::SteerCommission(steered)] if *steered == steer),
        "{}",
        actions.len()
    );
}

#[test]
fn watch_with_a_commission_id_opens_its_live_view() {
    let mut app = test_app();
    app.features = FeatureFlags::NONE.with(Feature::Serve);
    let commission = CommissionId::generate();

    let actions = app.run_cmdline(&format!("/watch {commission}"), 0).unwrap();

    assert!(
        matches!(&actions[..], [Action::WatchCommission(request)] if request.commission == commission && request.seen.is_none()),
        "{}",
        actions.len()
    );
}

#[test]
fn run_cmdline_unknown_name_errors_without_dispatching() {
    let mut app = test_app();
    let (handle, probe) = caudra_lua::test_support::probed_event_handle();
    app.lua_event_handle = handle;

    let Err(err) = app.run_cmdline("/nope", 0) else {
        panic!("{RUN_CMDLINE_REJECTED}");
    };

    assert!(err.contains("/nope"), "err={err:?}");
    assert!(probe.try_recv_command().is_none(), "{RUN_CMDLINE_REJECTED}");
}

#[test]
fn run_cmdline_rejects_past_max_depth() {
    let mut app = test_app();

    let Err(err) = app.run_cmdline("/new", crate::app::MAX_COMMAND_DEPTH + 1) else {
        panic!("{RUN_CMDLINE_REJECTED}");
    };

    assert_eq!(err, crate::app::COMMAND_DEPTH_MSG);
    assert!(
        app.run_cmdline("/new", crate::app::MAX_COMMAND_DEPTH)
            .is_ok(),
        "the cap itself must still run"
    );
}

#[test_case(Duration::ZERO,          true  ; "keeps_fresh_error")]
#[test_case(Duration::from_secs(60), false ; "clears_stale_error")]
fn tick_error_expiry(age: Duration, expect_error: bool) {
    let mut app = test_app();
    app.status = Status::Error {
        message: "fail".into(),
        since: Instant::now() - age,
    };
    let _ = app.tick_error_expiry();
    assert_eq!(matches!(app.status, Status::Error { .. }), expect_error);
}

#[test_case(false, true; "hidden_reminder_settles_partial_output")]
#[test_case(true, true; "visible_reminder_settles_partial_output")]
#[test_case(false, false; "hidden_reminders_ordinary_retry_discards_partial_output")]
#[test_case(true, false; "visible_reminders_ordinary_retry_discards_partial_output")]
fn retry_preserves_partial_output_only_after_injected_settlement(
    show_reminders: bool,
    settled: bool,
) {
    const TOOL_ID: &str = "completed-before-interruption";
    const OUTPUT: &str = "completed tool output";
    const TEXT: &str = "partial post-tool text";
    const THINKING: &str = "partial post-tool reasoning";
    const INTERRUPTION: &str = "The response was interrupted after tools completed.";

    let mut app = test_app();
    app.ui_config.show_reminders = show_reminders;
    app.chats[0] = Chat::new(
        app.chats[0].name.clone(),
        Path::new(&app.state.session.cwd),
        app.ui_config.clone(),
        EventHandle::disconnected_for_test(),
    );
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(tool_start(TOOL_ID, SHELL_TOOL_NAME)));
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: TOOL_ID.into(),
        tool: SHELL_TOOL_NAME.into(),
        output: ToolOutput::Plain(OUTPUT.into()),
        is_error: false,
        annotation: None,
        written_path: None,
        written_paths: Vec::new(),
        remote_written_paths: false,
        output_ref: None,
        output_limits: None,
        model_suffix: None,
        model_output: None,
        model_output_from_ref: false,
        documents: Vec::new(),
        accounting: ToolAccounting::default(),
    }))));
    app.update(agent_msg(AgentEvent::TextDelta { text: TEXT.into() }));
    app.update(agent_msg(AgentEvent::ThinkingDelta {
        text: THINKING.into(),
    }));
    assert!(!app.chats[0].streaming_text_is_empty());
    assert!(!app.chats[0].streaming_thinking_is_empty());

    if settled {
        app.update(agent_msg(AgentEvent::Injected {
            text: INTERRUPTION.into(),
            message_id: None,
            task_event: None,
            peer_event: None,
            automation_event: None,
            autopilot_event: None,
        }));
    }
    app.update(agent_msg(retry_event()));

    let chat = &app.chats[0];
    assert!(chat.retry().is_some());
    assert!(chat.streaming_text_is_empty());
    assert!(chat.streaming_thinking_is_empty());
    assert_eq!(chat.in_progress_count(), 0);
    assert_eq!(
        chat.message_count(),
        1 + usize::from(settled) * (2 + usize::from(show_reminders)),
    );
    let card = chat.message_at(0).unwrap();
    assert!(matches!(
        &card.role,
        DisplayRole::Tool(tool) if tool.id == TOOL_ID && tool.status == ToolStatus::Success
    ));
    assert!(card.text.contains(OUTPUT));
    assert!(matches!(
        card.tool_output.as_deref(),
        Some(ToolOutput::Plain(output)) if output.text == OUTPUT
    ));
    if settled {
        let thinking = chat.message_at(1).unwrap();
        assert_eq!(thinking.role, DisplayRole::Thinking);
        assert_eq!(thinking.text, THINKING);
        let text = chat.message_at(2).unwrap();
        assert_eq!(text.role, DisplayRole::Assistant);
        assert_eq!(text.text, TEXT);
        if show_reminders {
            let reminder = chat.message_at(3).unwrap();
            assert_eq!(reminder.role, DisplayRole::Injected);
            assert_eq!(reminder.text, INTERRUPTION);
        }
    }
}

#[test_case(false ; "cancel_main_run")]
#[test_case(true ; "cancel_only_the_task")]
fn cancelling_a_long_retry_clears_the_affected_countdowns(cancel_task: bool) {
    let mut app = app_with_retrying_subagent();
    app.update(agent_msg(retry_event()));
    let main_deadline = app.chats[0].retry().unwrap().deadline;

    if cancel_task {
        assert!(matches!(
            &app.cancel_subagent(TASK_ID.into())[..],
            [Action::CancelSubagent { tool_use_id }] if tool_use_id == TASK_ID
        ));
        assert_eq!(app.chats[0].retry().unwrap().deadline, main_deadline);
    } else {
        let cancelled_run = app.run_id;
        assert!(matches!(
            &app.handle_cancel()[..],
            [Action::CancelAgent { run_id }] if *run_id == cancelled_run
        ));
        assert!(app.chats[0].retry().is_none());
    }
    assert!(app.chats[1].retry().is_none());
    assert_eq!(app.chats[1].task_outcome(), Some(TaskOutcome::Killed));
}

#[test]
fn auth_retry_wakes_every_waiting_agent() {
    let (mut app, sub_rx, main_rx) = app_with_subagent_tx("sub1");
    app.update(agent_msg(AgentEvent::AuthRequired {
        request_id: main_rx.request_id().to_owned(),
    }));
    app.update(subagent_msg(
        AgentEvent::AuthRequired {
            request_id: sub_rx.request_id().to_owned(),
        },
        "sub1",
        Some("research"),
    ));

    app.update(Msg::Key(key(KeyCode::Enter)));

    assert_eq!(main_rx.try_recv().unwrap(), "");
    assert_eq!(sub_rx.try_recv().unwrap(), "");
    assert_eq!(app.pending_input, PendingInput::None);
}

#[test]
fn cancelling_one_auth_waiter_does_not_retry_it_as_the_main_agent() {
    let (mut app, sub_rx, main_rx) = app_with_subagent_tx("sub1");
    app.update(agent_msg(AgentEvent::AuthRequired {
        request_id: main_rx.request_id().to_owned(),
    }));
    app.update(subagent_msg(
        AgentEvent::AuthRequired {
            request_id: sub_rx.request_id().to_owned(),
        },
        "sub1",
        Some("research"),
    ));
    app.focus_task("sub1").unwrap();

    let actions = app.handle_subagent_cancel();

    assert!(matches!(
        actions.as_slice(),
        [Action::CancelSubagent { tool_use_id }] if tool_use_id == "sub1"
    ));
    assert_eq!(
        app.pending_input,
        PendingInput::AuthRetry {
            waiters: HashMap::from([(None, main_rx.request_id().to_owned())])
        }
    );
    app.active_chat = 0;
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(main_rx.try_recv().unwrap(), "");
    assert!(sub_rx.try_recv().is_err());
}

#[test]
fn stale_auth_required_after_cancel_is_dropped() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 2;
    let count_before = app.chats[0].message_count();
    app.update(Msg::Agent(Box::new(Envelope {
        task: None,
        event: AgentEvent::AuthRequired {
            request_id: AUTH_REQUEST.into(),
        },
        subagent: None,
        run_id: 1,
    })));
    assert_eq!(app.pending_input, PendingInput::None);
    assert_eq!(app.chats[0].message_count(), count_before);
}

#[test_case("switch"; "directory_lifecycle_replaces_request_and_cancels_old_receiver")]
fn pattern_suggestion_context_switch_cancels_stale_work(_case: &str) {
    let mut app = test_app();
    let (request, requested) = flume::unbounded();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        let (reply, receiver) = flume::bounded(1);
        request.send((project, reply)).unwrap();
        receiver
    })));
    let (original, old_reply) = requested.try_recv().unwrap();
    app.request_pattern_suggestions();
    assert!(requested.is_empty());

    let temp = TempDir::new().unwrap();
    let project = std::fs::canonicalize(temp.path()).unwrap();
    app.install_working_directory(&project, PermissionsConfig::default());
    assert!(old_reply.is_disconnected());
    let (active, reply) = requested.try_recv().unwrap();
    assert_ne!(active, original);
    assert_eq!(active, project);
    reply.send(pattern_suggestion_reply(&active)).unwrap();
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    assert!(app.pending_pattern_suggestions.is_none());
}

#[test_case(false; "manager_root_changed_outside_loader")]
#[test_case(true; "shutdown_cancels_pending_reply")]
fn pattern_suggestion_late_replies_cannot_cross_lifecycle(shutdown: bool) {
    let mut app = test_app();
    let (request, requested) = flume::unbounded();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        let (reply, receiver) = flume::bounded(1);
        request.send((project, reply)).unwrap();
        receiver
    })));
    let (project, reply) = requested.try_recv().unwrap();
    reply.send(pattern_suggestion_reply(&project)).unwrap();
    let temp = TempDir::new().unwrap();
    if shutdown {
        app.prepare_shutdown();
    } else {
        app.permissions.set_project(temp.path());
    }
    assert_eq!(app.poll_pattern_suggestions(), Dirty::NO);
    assert!(app.pending_pattern_suggestions.is_none());
    assert!(reply.is_disconnected());
}

#[test_case(false, ExitRequest::Restart, None; "stops_every_session_to_start_again")]
#[test_case(true, ExitRequest::None, Some(EPHEMERAL_NO_RESTART); "an_ephemeral_run_refuses")]
fn restart_command(ephemeral: bool, exit: ExitRequest, flash: Option<&str>) {
    let mut app = test_app();
    if ephemeral {
        app.storage = StateDir::split(
            app.storage.path().join("volatile"),
            app.storage.path().into(),
        );
    }
    let actions = app.execute_command(cmd("/restart"), 0);
    assert_eq!(app.exit_request, exit);
    assert_eq!(
        matches!(actions.as_slice(), [Action::ManualExit]),
        !ephemeral
    );
    assert_eq!(app.status_bar.flash_text(), flash);
}

#[test_case(false; "remote_sessions_do_not_request_local_history")]
#[test_case(true; "ephemeral_sessions_do_not_request_persistent_history")]
fn pattern_suggestion_lifecycle_respects_privacy(ephemeral: bool) {
    let mut app = test_app();
    if ephemeral {
        app.storage = StateDir::split(
            app.storage.path().join("volatile"),
            app.storage.path().into(),
        );
    } else {
        app.workspace_session = Some(remote_workspace_session());
    }
    let (request, requested) = flume::unbounded();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        request.send(project).unwrap();
        flume::bounded(1).1
    })));
    app.request_pattern_suggestions();
    assert_eq!(app.poll_pattern_suggestions(), Dirty::NO);
    assert!(requested.is_empty());
    assert!(app.pending_pattern_suggestions.is_none());
}

#[test_case("/catchup", "" ; "no_focus")]
#[test_case("/catchup  the migration ", CATCHUP_FOCUS ; "with_focus")]
fn catchup_returns_its_focus(cmdline: &str, expected: &str) {
    let mut app = test_app();

    let actions = app.run_cmdline(cmdline, 0).unwrap();

    assert!(matches!(&actions[..], [Action::Catchup(focus)] if focus == expected));
}

#[test]
fn parent_done_reconciles_unresolved_children_and_tools() {
    let mut app = streaming_app_with_history();
    app.update(agent_msg(AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: "task1".into(),
        effect: ToolEffect::Unknown,
        tool: "task".into(),
        summary: "research".into(),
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
    let buf = Arc::new(caudra_agent::SharedBuf::new());
    app.update(subagent_msg(
        AgentEvent::LiveToolBuf {
            id: "child-tool".into(),
            body: buf,
        },
        "task1",
        None,
    ));

    app.update(done_event());

    assert!(app.chats[1].is_finished());
    assert_eq!(app.chats[0].in_progress_count(), 0);
    assert_eq!(app.chats[1].in_progress_count(), 0);
    assert!(
        app.chats[0]
            .last_message_text()
            .contains(MISSING_TOOL_COMPLETION)
    );
    app.checkpoint();
    assert!(app.state.session.subagents().is_empty());
    assert_eq!(app.state.session.messages().len(), 2);
    assert!(app.state.session.tool_outputs().is_empty());
    assert_eq!(app.cadence(), Cadence::IDLE);
}

#[test]
fn override_shadows_quit_builtin() {
    let mut app = test_app();
    app.status = Status::Idle;
    let probe = install_override(&mut app, kb::QUIT.code, kb::QUIT.modifiers);

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));

    assert!(actions.is_empty());
    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert_eq!(
        app.exit_request,
        ExitRequest::None,
        "override must consume Ctrl+C before the built-in quit handler runs"
    );
}

#[test]
fn builtin_runs_when_no_override() {
    let mut app = test_app();

    app.update(Msg::Key(kb::HELP.to_key_event()));

    assert!(app.help_modal.is_open());
}

#[test]
fn streaming_cancel_wins_over_quit_override() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let _receiver = attach_processing_queue(&mut app);
    let probe = install_override(&mut app, kb::QUIT.code, kb::QUIT.modifiers);

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));

    assert!(
        matches!(&actions[0], Action::CancelAgent { .. }),
        "built-in cancel must win while streaming even when Ctrl+C is overridden"
    );
    assert_eq!(app.status, Status::Streaming);
    assert_eq!(app.cancelling_run, Some(1));
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(probe.try_recv().is_none(), "{OVERRIDE_NOT_DISPATCHED}");
}

#[test]
fn dead_host_override_falls_back_to_builtin() {
    let mut app = test_app();
    let _probe = install_override(&mut app, kb::HELP.code, kb::HELP.modifiers);
    app.lua_event_handle = caudra_lua::EventHandle::disconnected_for_test();

    app.update(Msg::Key(kb::HELP.to_key_event()));

    assert!(
        app.help_modal.is_open(),
        "dead lua host must fall back to the built-in HELP handler"
    );
}

/// A pick made with nothing pending is the model the next turn runs on, so it
/// becomes what a later toggle is measured against. One made mid switch must
/// not move that baseline, or the transition loses the model it started from.
#[test_case(false, OTHER_MODEL_SPEC ; "nothing_pending_moves_the_baseline")]
#[test_case(true, TEST_MODEL_SPEC   ; "a_pending_switch_keeps_it")]
fn a_pick_moves_the_baseline_only_when_nothing_is_pending(pending: bool, expected: &str) {
    let mut app = test_app();
    if pending {
        tab(&mut app);
    }

    app.select_model(&other_model());

    assert_eq!(app.state.applied_model, expected, "{BASELINE_WRONG}");
}

/// A session reconciled to a model the shared slot moved to has not chosen it,
/// so nothing may be recorded: a background session in the other mode would
/// otherwise overwrite that mode's choice.
#[test]
fn reconciling_to_the_shared_slot_records_nothing() {
    let mut app = test_app();

    app.update_model(&other_model());
    prefs::flushed().recv().unwrap();

    assert_eq!(
        caudra_storage::model::read_model(&app.storage, StoredMode::Plan),
        None,
        "{PICK_MISFILED}"
    );
}

#[test]
fn agent_error_creates_synthetic_tool_done_with_message() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: "t1".into(),
        effect: ToolEffect::Unknown,
        tool: "bash".into(),
        summary: "echo hello".into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
        early: false,
    }))));
    assert_eq!(app.main_chat().in_progress_count(), 1);

    let error_msg = "Provider is overloaded";
    app.update(agent_msg(AgentEvent::Error {
        message: error_msg.into(),
    }));

    assert_eq!(app.main_chat().in_progress_count(), 0);
    let text = app.main_chat().last_message_text();
    assert!(
        text.contains(error_msg),
        "tool output should contain error: {text}"
    );
}

#[test_case(KeyCode::Char('a'), KeyModifiers::SHIFT, KeyEventState::NONE, Some("A"); "shift_uppercase")]
#[test_case(KeyCode::Char('1'), KeyModifiers::SHIFT, KeyEventState::NONE, Some("!"); "shift_punctuation")]
#[test_case(KeyCode::Char('a'), KeyModifiers::NONE, KeyEventState::CAPS_LOCK, Some("A"); "caps_lock")]
#[test_case(KeyCode::Char('q'), KeyModifiers::CONTROL.union(KeyModifiers::ALT), KeyEventState::NONE, Some("@"); "altgr")]
#[test_case(KeyCode::Null, KeyModifiers::NONE, KeyEventState::NONE, Some(KEYBOARD_COMMIT); "ime_commit")]
#[test_case(KeyCode::Null, KeyModifiers::CONTROL, KeyEventState::NONE, Some(KEYBOARD_COMMIT); "ime_has_no_shortcut_identity")]
#[test_case(KeyCode::Char('\''), KeyModifiers::NONE, KeyEventState::NONE, None; "dead_key")]
fn associated_text_is_inserted_once_per_press_or_repeat(
    code: KeyCode,
    modifiers: KeyModifiers,
    state: KeyEventState,
    text: Option<&str>,
) {
    let mut app = test_app();
    let mut event = KeyEvent::new(code, modifiers);
    event.state = state;
    app.update(associated_key(event, text));
    assert_eq!(app.input_box.expanded_text(), text.unwrap_or_default());
    event.kind = KeyEventKind::Repeat;
    app.update(associated_key(event, text));
    assert_eq!(
        app.input_box.expanded_text(),
        text.unwrap_or_default().repeat(2)
    );
    event.kind = KeyEventKind::Release;
    app.update(associated_key(event, text));
    assert_eq!(
        app.input_box.expanded_text(),
        text.unwrap_or_default().repeat(2)
    );
    assert!(app.image_paste_rx.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
#[test_case(KeyEventKind::Release; "release")]
fn associated_modifier_events_do_not_consume_a_leader_suffix(kind: KeyEventKind) {
    let mut app = test_app();
    app.update(associated_key(kb::LEADER.to_key_event(), None));
    let modifier = KeyEvent::new_with_kind(
        KeyCode::Modifier(ModifierKeyCode::LeftShift),
        KeyModifiers::SHIFT,
        kind,
    );
    app.update(associated_key(modifier, None));
    assert!(app.which_key.is_armed());
    app.update(associated_key(
        chord::MODEL_PICKER.to_key_event(),
        Some("m"),
    ));
    assert!(app.model_picker.is_open());
    assert!(app.input_box.is_empty());
}

/// A held word delete has to keep deleting. A terminal reporting event types
/// sends every repeat after the first as `Repeat`, so a guard that only knows
/// `Press` leaves the chord good for exactly one word.
#[test_case(KeyEventKind::Press; "legacy_autorepeat")]
#[test_case(KeyEventKind::Repeat; "reported_autorepeat")]
fn a_held_word_delete_keeps_deleting_words(kind: KeyEventKind) {
    let mut app = test_app();
    app.update(Msg::Paste(REPEAT_WORDS.into()));
    dispatch_reported_key(&mut app, kb::DELETE_WORD.to_key_event(), kind);
    assert_eq!(app.input_box.buffer.value(), REPEAT_WORDS_ONE_LEFT);
    dispatch_reported_key(&mut app, kb::DELETE_WORD.to_key_event(), kind);
    assert!(app.input_box.buffer.value().is_empty());
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn workbench_text_and_backspace_repeats_edit_without_repeating_save(kind: KeyEventKind) {
    let (_dir, path, mut app) = workbench_repeat_editor();
    assert!(app.workbench.text_input_active());
    dispatch_reported_key(&mut app, key(KeyCode::End), kind);
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    assert!(rendered(&mut app).contains(&format!("{REPEAT_FIELD_TEXT}X")));
    for _ in 0..2 {
        dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    }
    let save = KeyEvent::new(workbench_keys::SAVE.code, workbench_keys::SAVE.modifiers);
    assert!(dispatch_reported_key(&mut app, save, KeyEventKind::Repeat).is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), REPEAT_FIELD_TEXT);
    assert!(dispatch_reported_key(&mut app, save, KeyEventKind::Press).is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), REPEAT_FIELD_EDITED);
    assert!(app.input_box.is_empty());
}

#[test_case(kb::LEADER.to_key_event(); "leader")]
#[test_case(kb::EXIT.to_key_event(); "exit")]
#[test_case(kb::QUIT.to_key_event(); "quit")]
#[test_case(kb::SEARCH.to_key_event(); "search")]
#[test_case(kb::FILE_PICKER.to_key_event(); "file_picker")]
#[test_case(kb::OPEN_EDITOR.to_key_event(); "open_editor")]
#[test_case(key(KeyCode::Enter); "submit")]
#[test_case(key(KeyCode::Esc); "escape")]
fn reported_repeats_do_not_activate_global_actions(key: KeyEvent) {
    let mut app = test_app();
    app.update(Msg::Paste(REPORTED_PERMISSION_COMMAND.into()));
    for _ in 0..2 {
        assert!(dispatch_reported_key(&mut app, key, KeyEventKind::Repeat).is_empty());
    }
    assert_eq!(app.input_box.buffer.value(), REPORTED_PERMISSION_COMMAND);
    assert!(!app.which_key.is_armed());
    assert!(!app.search_modal.is_open());
    assert!(!app.file_picker.is_open());
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_none());
    assert!(app.last_esc.is_none());
}

/// A call from an MCP server, which starts before it asks.
const STAGED_MCP_TOOL: &str = "mcp_server_lookup";

const APPROVAL_SETTLED_MSG: &str = "an answered request hands the title back to the call";

fn answer_with_a_key(app: &mut App) {
    rendered(app);
    app.update(Msg::Key(key(KeyCode::Char('y'))));
    app.finish_permission_jobs();
}

fn resolve_by_rule(app: &mut App) {
    app.update(agent_msg(AgentEvent::PermissionRequestResolved {
        request_id: STAGED_CALL_ID.into(),
        source_request_id: STAGED_CALL_ID.into(),
        by: None,
    }));
}

/// No start follows the answer for a call that started before it asked, so
/// the answer itself, however it arrives, is what ends the wait.
#[test_case(answer_with_a_key ; "the_reader_answers")]
#[test_case(resolve_by_rule ; "a_rule_answers_for_them")]
fn a_resolved_request_unstages_the_card(resolve: fn(&mut App)) {
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(STAGED_CALL_ID, STAGED_MCP_TOOL)));
    app.update(agent_msg(permission_event(STAGED_CALL_ID, STAGED_COMMAND)));
    assert_eq!(
        card_stage(&app, 0, STAGED_CALL_ID),
        Some(CallStage::AwaitingApproval),
        "{APPROVAL_STAGED_MSG}"
    );

    resolve(&mut app);

    assert!(!app.permission_prompt.is_open(), "{APPROVAL_SETTLED_MSG}");
    assert_eq!(
        card_stage(&app, 0, STAGED_CALL_ID),
        None,
        "{APPROVAL_SETTLED_MSG}"
    );
}

const NOTICE_TEXT: &str = "still working";

#[test]
fn turn_response_normalizes_text_and_truncates_unicode() {
    let long = "界".repeat(201);
    let message = Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Text {
                text: "  first\n\tsecond ".into(),
            },
            ContentBlock::thinking("ignored".into(), None),
            ContentBlock::Text { text: long },
        ],
        ..Default::default()
    };
    let response = turn_response(&message).unwrap();
    assert_eq!(response.chars().count(), 200);
    assert!(response.starts_with("first second 界"));
    assert_eq!(turn_response(&Message::default()), None);
    assert_eq!(turn_response(&tool_use_msg("tool")), None);
}

#[test_case(Notification::TurnComplete { response: Some("answer".into()) }, "answer", false ; "turn_response")]
#[test_case(Notification::TurnComplete { response: None }, "Agent turn complete", false ; "turn_fallback")]
#[test_case(Notification::PermissionRequested { tool: Some("bash".into()) }, "Permission requested: bash", true ; "permission_tool")]
#[test_case(Notification::PermissionRequested { tool: None }, "Permission requested", true ; "permission_fallback")]
#[test_case(Notification::AuthenticationRequired, "Authentication required", true ; "authentication")]
#[test_case(Notification::QuestionRequested, "Question requested", true ; "question")]
#[test_case(Notification::PlanReady, "Plan ready", true ; "plan")]
#[test_case(Notification::error_completion(), "Agent stopped with an error", false ; "error_completion")]
#[test_case(Notification::automation_notice(NOTICE_AUTOMATION, NOTICE_TEXT), &format!("{AUTOMATION_NOTICE_PREFIX} {NOTICE_AUTOMATION}: {NOTICE_TEXT}"), false ; "automation_notice")]
fn notification_message_and_urgency(
    notification: Notification,
    expected_message: &str,
    urgent: bool,
) {
    assert_eq!(notification.message(), expected_message);
    assert_eq!(notification.is_urgent(), urgent);
}

#[test]
fn lifecycle_blocker_reads_like_the_notification() {
    let mut app = test_app();
    app.permission_prompt.open(
        "id".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["execute".into()],
        None,
    );

    assert_eq!(
        app.lifecycle_blocker().as_deref(),
        Some(
            Notification::PermissionRequested {
                tool: Some("bash".into())
            }
            .message()
            .as_str()
        )
    );
}

/// A second `#` while a read is in flight rides on it. Stacking reads would
/// hammer a remote workspace for every keystroke that reopens the popup.
#[test]
fn a_reload_already_in_flight_is_not_started_again() {
    let mut app = test_app();
    app.workspace_session = Some(remote_workspace_session());

    app.update(Msg::Key(key(KeyCode::Char('#'))));
    app.update(Msg::Key(key(KeyCode::Backspace)));
    app.update(Msg::Key(key(KeyCode::Char('#'))));

    assert!(
        matches!(app.commit_reload, CommitReload::Workbench),
        "{COMMIT_READ_LOCALLY}"
    );
}

const NOTHING_TO_COPY: &str = "Nothing to copy";

#[test]
fn copy_message_reports_when_there_is_no_reply() {
    let mut app = test_app();
    app.run_builtin(BuiltinAction::CopyMessage);
    assert_eq!(app.status_bar.flash_text(), Some(NOTHING_TO_COPY));
}

/// The action reads the markdown source, not the rendered lines, so a reply
/// is copyable whether or not the transcript has been drawn.
#[test]
fn copy_message_picks_the_last_assistant_reply() {
    const REPLY: &str = "# Heading\n\n- **bold** item";
    let mut app = test_app();
    let chat = &mut app.chats[app.active_chat];
    chat.push(DisplayMessage::new(DisplayRole::Assistant, "older".into()));
    chat.push(DisplayMessage::new(DisplayRole::Assistant, REPLY.into()));

    assert_eq!(chat.last_reply_source().as_deref(), Some(REPLY));
    app.run_builtin(BuiltinAction::CopyMessage);
    assert_ne!(app.status_bar.flash_text(), Some(NOTHING_TO_COPY));
}

/// AltGr arrives as Ctrl+Alt, so the leader must not answer it and steal a
/// character the user meant to type.
#[test]
fn alt_gr_is_text_not_the_leader() {
    let mut app = test_app();

    app.update(Msg::Key(KeyEvent::new(
        kb::LEADER.code,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    )));

    assert!(!app.which_key.is_armed());
}

#[test]
fn shift_arrows_pan_a_wide_diagram() {
    let mut app = app_with_chart();

    app.update(Msg::Key(kb::PAN_RIGHT.to_key_event()));
    let _ = rendered(&mut app);
    assert_eq!(
        app.chats[0].panned_diagram_count(),
        1,
        "shift+right must pan the visible diagram"
    );

    app.update(Msg::Key(kb::PAN_LEFT.to_key_event()));
    let _ = rendered(&mut app);
    assert_eq!(app.chats[0].panned_diagram_count(), 0, "shift+left returns");
}

#[test]
fn plain_arrows_never_pan_a_diagram() {
    let mut app = app_with_chart();
    app.update(Msg::Key(key(KeyCode::Right)));
    app.update(Msg::Key(key(KeyCode::Left)));
    assert_eq!(
        app.chats[0].panned_diagram_count(),
        0,
        "plain arrows belong to the input box"
    );
}

const LEADER_TRAPPED_MSG: &str =
    "the leader must arm over an open workbench, or its chords are unreachable";

/// End to end for the bug that sent this design back to the drawing board:
/// the workbench used to cut on `Ctrl+X` whenever a selection existed, so the
/// prefix never reached the host and every workbench chord went dead.
#[test]
fn the_leader_arms_over_an_open_workbench() {
    let mut app = open_workbench();

    let actions = app.update(Msg::Key(kb::LEADER.to_key_event()));

    assert!(actions.is_empty());
    assert!(app.which_key.is_armed(), "{LEADER_TRAPPED_MSG}");
}
