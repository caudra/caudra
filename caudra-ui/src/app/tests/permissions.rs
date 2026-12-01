use super::*;
use test_case::test_case;

const LOAD_BENCH_DB: &str = "CAUDRA_BENCH_DB";

const LOAD_BENCH_SESSION: &str = "CAUDRA_BENCH_SESSION";

const LOAD_BENCH_SIZE: (u16, u16) = (120, 34);

#[cfg(unix)]
const PROGRAM_STATUS_SAVE: &str = "Sandbox save must await durable acknowledgment";

const PERMISSION_TEST_TIMEOUT: Duration = Duration::from_secs(10);

const PATTERN_TEST_OTHER_COMMAND: &str = "fixture-second";

const PERMISSIONS_MODE_RULE_COUNT: usize = 240;

const KEYBOARD_MCP_SERVER: &str = "project-srv";

const PERMISSION_ALLOW_HINT: &str = "1. Yes";

const PERMISSION_GUIDANCE_KEY: char = 'n';

const PERMISSION_GUIDANCE_PROMPT: &str = "› ";

/// The instance from the reported bug, named the way `/sandbox` lists it.
const SANDBOX_INSTANCE_NAME: &str = "prowlix-instance";

const UNNAMED_SANDBOX_MSG: &str = "the footer must name the sandbox the runtime attached to";

const MANAGER_LOADED_MSG: &str = "naming the footer must not build the sandbox manager";

const DAEMON_POLLED_MSG: &str = "naming the footer must not start a live instance snapshot";

const GOAL_SPEND_IS_ITS_OWN: &str = "goal evaluation must not be billed as the conversation";

/// Asserted without the seconds, which tick down between the event and the
/// render.
const RETRY_COUNTDOWN_PREFIX: &str = "retrying in";

const COUNTDOWN_DRAWN_FOR_THE_WRONG_CHAT: &str = "the bar draws the backoff of the chat on screen";

const MAIN_SWITCH_MISROUTED: &str = "only a running main turn on the replaced slot takes a pick";

const RETRY_CONTROL_MISPLACED: &str = "only the main chat's countdown can be clicked";

#[test]
#[ignore = "requires CAUDRA_BENCH_DB snapshot and CAUDRA_BENCH_SESSION; copies the database before writing"]
fn benchmark_stored_session_restore() {
    let source = std::env::var_os(LOAD_BENCH_DB).expect(LOAD_BENCH_DB);
    let id = std::env::var(LOAD_BENCH_SESSION)
        .expect(LOAD_BENCH_SESSION)
        .parse()
        .unwrap();
    let tmp = private_tempdir();
    fs::copy(source, tmp.path().join(SESSIONS_DB_FILE)).unwrap();
    let dir = StateDir::from_path(tmp.path().to_owned());
    let writer = Arc::new(test_writer(dir.clone()));
    let mut app = build_app(dir.clone(), Arc::clone(&writer));
    let started = Instant::now();
    let (mut session, cursor) = SessionDatabase::open(&dir)
        .unwrap()
        .load_with_cursor(id)
        .unwrap();
    let read_ms = started.elapsed().as_millis();
    writer.adopt_cursor(cursor);
    let started = Instant::now();
    let published = super::permission_editor::attach_session_permissions(
        &dir,
        &writer,
        super::permission_editor::GrantRow::Tab,
        &mut session,
        &app.permissions,
    )
    .unwrap();
    app.state.session = Arc::new(session);
    app.conversation_permissions = published;
    let permissions_ms = started.elapsed().as_millis();
    let started = Instant::now();
    app.restore_display();
    let restore_ms = started.elapsed().as_millis();
    let mut terminal =
        Terminal::new(TestBackend::new(LOAD_BENCH_SIZE.0, LOAD_BENCH_SIZE.1)).unwrap();
    let started = Instant::now();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let first_frame_ms = started.elapsed().as_millis();
    let started = Instant::now();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let second_frame_ms = started.elapsed().as_millis();
    let mut rendered = DefaultHasher::new();
    buffer_text(terminal.backend().buffer()).hash(&mut rendered);
    let rendered = rendered.finish();
    let chats = app.chats.len();
    eprintln!(
        "session={id} read_ms={read_ms} permissions_ms={permissions_ms} restore_ms={restore_ms} first_frame_ms={first_frame_ms} second_frame_ms={second_frame_ms} chats={chats} rendered={rendered:x}"
    );
    drop(app);
    Arc::try_unwrap(writer)
        .ok()
        .unwrap()
        .shutdown_checked(WRITER_DRAIN_TIMEOUT)
        .unwrap();
}

#[test_case(false; "finished_run")]
#[test_case(true; "deferred_goal")]
fn activity_counts_admission_and_each_chat_response_not_done(deferred: bool) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.goal_deferred = deferred;
    let group_id = MessageId::generate();

    for _ in 0..2 {
        app.update(agent_msg(AgentEvent::UserExchangeAdmitted { group_id }));
    }
    for _ in 0..3 {
        app.update(agent_msg(turn_complete(
            TokenUsage::default(),
            MAIN_MODEL,
            None,
        )));
    }
    app.update(subagent_msg(
        turn_complete(TokenUsage::default(), MAIN_MODEL, None),
        ACTIVITY_TASK,
        None,
    ));

    end_turn(&mut app);
    end_turn(&mut app);
    app.checkpoint();

    let activity = app.state.session.meta.activity.as_ref().unwrap();
    assert_eq!(activity.user_exchanges, 1);
    assert_eq!(activity.main_model_turns, 3);
    assert_eq!(activity.subagent_model_turns, 1);
    assert_eq!(activity.model_turns(), 4);
    assert!(activity.complete);
    assert_eq!(app.state.session.meta.turns, 0);
}

#[test]
fn summarized_paste_can_be_edited_in_modal() {
    let mut app = test_app();
    app.update(Msg::Paste("a\nb\nc".into()));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.paste_editor.is_open());

    app.update(Msg::Key(key(KeyCode::End)));
    app.update(Msg::Key(key(KeyCode::Char('!'))));
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    )));

    assert!(!app.paste_editor.is_open());
    assert_eq!(app.input_box.buffer.display_text(), "[Pasted 3 lines] ");
    assert_eq!(app.input_box.buffer.expanded_text(), "a!\nb\nc ");
}

/// The subagent's own work goes to its transcript; only the digest of it
/// belongs on the parent header, and only on the header it came from.
#[test]
fn subagent_progress_lands_on_its_own_parent_header() {
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(agent_msg(tool_start("task2", "task")));

    app.update(subagent_msg(
        progress_event(
            SubagentActivity::tool(Arc::from("shell"), "cargo nextest run"),
            3,
        ),
        TASK_ID,
        Some(SUBAGENT_NAME),
    ));

    assert_eq!(
        parent_progress(&app, 0),
        Some(("shell", Some("cargo nextest run"), 3))
    );
    assert_eq!(parent_progress(&app, 1), None);
}

const DISPATCHED_TOOL: &str = "file_grep";

/// The verb the row shows for `DISPATCHED_TOOL`, which names itself nowhere.
const DISPATCHED_LABEL: &str = "Grepping";

/// The reported regression. A dispatched child's id is the batch's own with an
/// index appended, so the report named a header that does not exist and was
/// dropped, leaving three subagents on the roster saying only that they had
/// been dispatched. It belongs to the row the batch drew for that child.
#[test]
fn a_dispatched_subagents_progress_lands_on_its_row() {
    let mut app = streaming_app();
    app.update(agent_msg(batch_roster(TASK_ID, 2)));

    app.update(subagent_msg(
        progress_event(
            SubagentActivity::tool(Arc::from(DISPATCHED_TOOL), "in src"),
            4,
        ),
        &format!("{TASK_ID}:1"),
        Some(SUBAGENT_NAME),
    ));

    // Never the batch's own header: the card reports that it ran a roster,
    // not what one member of it is doing.
    assert_eq!(parent_progress(&app, 0), None);
    let rendered = rendered(&mut app);
    assert!(
        rendered.contains(DISPATCHED_LABEL),
        "a dispatched child says what it is doing: {rendered}"
    );
}

/// A pick reaches a running main turn only while it runs on the slot the
/// pick replaces: a Plan job's route keeps its model until the turn ends.
#[test_case(Status::Streaming, true, true   ; "running_on_the_replaced_slot")]
#[test_case(Status::Streaming, false, false ; "running_on_another_route")]
#[test_case(Status::Idle, true, false       ; "idle")]
fn a_main_model_pick_reaches_only_the_turn_it_replaces(
    status: Status,
    on_replaced: bool,
    forwarded: bool,
) {
    let mut app = test_app();
    let control = ConversationControl::default();
    app.main_control = Some(control.clone());
    app.status = status;
    let mut running = if on_replaced {
        app.state.model.clone()
    } else {
        other_model()
    };
    let provider: Arc<dyn caudra_providers::provider::Provider> =
        Arc::from(caudra_providers::provider::from_model_fallback(
            &mut running,
            caudra_providers::Timeouts::default(),
        ));
    app.effective_model_slot = Some(Arc::new(ArcSwap::from_pointee(crate::agent::ModelSlot {
        model: running,
        provider: Arc::clone(&provider),
        home: None,
    })));

    app.forward_main_model(
        &app.state.model.spec(),
        SettingsChange::model(provider, other_model()),
    );

    assert_eq!(
        control.live.is_pending(),
        forwarded,
        "{MAIN_SWITCH_MISROUTED}"
    );
}

/// A mode toggle made during a turn applies when the turn ends and brings its model then, so
/// the model it picks must not retarget the turn under way.
#[test]
fn a_model_picked_by_a_waiting_mode_toggle_leaves_the_running_turn_alone() {
    let mut app = test_app();
    let control = ConversationControl::default();
    app.main_control = Some(control.clone());
    app.status = Status::Streaming;
    app.state.applied_mode = Mode::Plan;
    app.state.mode = Mode::Build;
    let mut running = app.state.model.clone();
    let provider: Arc<dyn caudra_providers::provider::Provider> =
        Arc::from(caudra_providers::provider::from_model_fallback(
            &mut running,
            caudra_providers::Timeouts::default(),
        ));
    app.effective_model_slot = Some(Arc::new(ArcSwap::from_pointee(crate::agent::ModelSlot {
        model: running,
        provider: Arc::clone(&provider),
        home: None,
    })));

    app.forward_main_model(
        &app.state.model.spec(),
        SettingsChange::model(provider, other_model()),
    );

    assert!(!control.live.is_pending(), "{MAIN_SWITCH_MISROUTED}");
}

const EXPECT_NO_REPLY: &str = "a withdrawn form has nobody waiting for its answer";

#[test]
fn a_withdrawn_request_closes_its_form_without_a_reply() {
    let (mut app, answers) = server_request_app();

    app.update(agent_msg(AgentEvent::QuestionClosed {
        request_id: answers.request_id().to_owned(),
    }));

    assert!(!app.question_form.is_open());
    assert_eq!(
        answers.try_recv(),
        Err(TryRecvError::Empty),
        "{EXPECT_NO_REPLY}"
    );
}

/// What `caudra --sandbox NAME` hands the runtime: a session attached to the
/// named instance, with nothing having opened `/sandbox`.
fn attached_at_startup() -> App {
    let mut app = sandboxed_app(true);
    app.sandbox_live.name = Some(SandboxName::parse(SANDBOX_INSTANCE_NAME).unwrap());
    app
}

/// The reported bug. `caudra --sandbox prowlix-instance --sandbox-resume`
/// attaches before anything opens `/sandbox`, and the footer still has to name
/// the instance rather than the opaque server id the session is bound by.
#[test]
fn a_session_attached_at_startup_names_its_sandbox_without_opening_the_manager() {
    let mut app = attached_at_startup();

    let frame = rendered(&mut app);

    assert!(!app.sandbox_manager.allocated(), "{MANAGER_LOADED_MSG}");
    assert_eq!(footer_sandbox(&app), Some(SANDBOX_INSTANCE_NAME));
    assert!(
        frame.contains(&format!("[sandbox: {SANDBOX_INSTANCE_NAME}]")),
        "{UNNAMED_SANDBOX_MSG}"
    );
}

/// The name is local: it came from the selection that built the runtime. The
/// live instance state is a daemon query, and naming the footer must not start
/// one, so the snapshot poll stays gated on the manager being open.
#[test]
fn naming_the_sandbox_never_queries_the_daemon() {
    let mut app = attached_at_startup();

    let frame = rendered(&mut app);

    assert_eq!(app.poll_sandbox(), Dirty::NO);
    assert!(
        frame.contains(SANDBOX_INSTANCE_NAME),
        "{UNNAMED_SANDBOX_MSG}"
    );
    assert!(!app.sandbox_manager.is_open());
    assert!(app.sandbox_live.snapshot.is_none(), "{DAEMON_POLLED_MSG}");
    assert!(app.sandbox_live.scope.is_none(), "{DAEMON_POLLED_MSG}");
}

/// The bar is the fast way down a long transcript, and it has to beat the
/// selection to the press or dragging it would sweep text instead.
#[test]
fn dragging_the_transcript_bar_scrolls_and_selects_nothing() {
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
    let bar = area.right() - 1;
    app.active_chat().scroll_to_top();

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        bar,
        area.y + 1,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        bar,
        area.bottom() - 1,
    ));

    assert!(app.chats[0].scroll_top() > 0, "{BAR_IGNORED}");
    assert!(app.selection_state.is_none(), "{BAR_IGNORED}");
}

/// An admitted job opens its chat before the subagent has resolved a model,
/// so the model it later reports must still reach the footer and the card.
#[test_case(false ; "foreground_task")]
#[test_case(true ; "admitted_job")]
fn a_task_chat_takes_the_model_its_subagent_reports(admitted: bool) {
    const MODEL: &str = "openai/gpt-6.1-sol";
    const THINKING: &str = "low";
    const LABEL: &str = "research";

    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    if admitted {
        let card = serde_json::from_value(serde_json::json!({
            "task_id": TASK_ID, "invocation_id": "invocation", "call_id": TASK_ID,
            "root_call_id": TASK_ID, "label": LABEL, "state": "queued",
            "background": true, "mode": "plan", "generation": 1,
            "created_at": 1, "updated_at": 1
        }))
        .unwrap();
        app.update(agent_msg(AgentEvent::TaskAdmitted(card)));
    }
    let mut info = subagent_info(TASK_ID, LABEL);
    info.model = Some(MODEL.into());
    info.thinking = Some(THINKING.into());
    for text in ["4", "2"] {
        app.update(subagent_msg_with_info(
            AgentEvent::TextDelta { text: text.into() },
            info.clone(),
        ));
    }

    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[1].model_id.as_deref(), Some(MODEL));
    assert_eq!(app.chats[1].thinking.as_deref(), Some(THINKING));
    assert_eq!(app.chats[0].tool_model(TASK_ID), Some(MODEL));
}

#[test_case(false, PermissionMode::Ask; "main_ask")]
#[test_case(false, PermissionMode::Yolo; "main_yolo")]
#[test_case(true, PermissionMode::Ask; "task_ask")]
#[test_case(true, PermissionMode::Yolo; "task_yolo")]
fn decisions_command_opens_the_modal_without_changing_permissions(
    task: bool,
    mode: PermissionMode,
) {
    let mut app = if task {
        read_only_task_app()
    } else {
        test_app()
    };
    app.permissions.set_session_mode(Some(mode.clone()));
    assert!(app.run_cmdline("decisions", 0).unwrap().is_empty());
    assert!(app.decisions_modal.is_open());
    assert_eq!(app.permissions.mode(), mode);
}

#[test_case(DECISIONS_COMMAND, None; "status")]
#[test_case("/DECISIONS", None; "uppercase")]
#[test_case("/decisions unexpected", Some(DECISIONS_USAGE); "argument")]
fn decisions_command_submission_stays_local(command: &str, expected_flash: Option<&str>) {
    let (task, _steer_rx) = steerable_task_app();
    for mut app in [test_app(), task] {
        let actions = type_and_submit(&mut app, command);
        assert!(actions.is_empty());
        assert_eq!(app.status_bar.flash_text(), expected_flash);
        assert_eq!(app.decisions_modal.is_open(), expected_flash.is_none());
        assert!(app.queue.is_empty());
        assert!(task_steers(&app).is_empty());
    }
}

/// Starting Caudra and quitting must leave nothing behind, which it only does
/// while the conversation permissions have yet to publish.
#[test]
fn a_pristine_session_reaches_shutdown_without_a_row() {
    let (_tmp, dir, writer, mut app) = pending_app();
    app.checkpoint_now();
    let cwd = app.state.session.cwd.clone();
    drain_writer(app, writer);

    assert!(AppSession::list(&cwd, &dir).unwrap().is_empty());
}

/// A draft is worth a row of its own, and clearing it takes that row back. The
/// delete is only reachable while nothing has published against the session.
#[test]
fn a_cleared_draft_removes_the_row_it_created() {
    let (_tmp, dir, writer, mut app) = pending_app();
    app.update(Msg::Key(key(KeyCode::Char('x'))));
    app.checkpoint_now();
    writer.save_sync(Arc::clone(&app.state.session)).unwrap();
    assert_eq!(saved_sessions(&app, &dir), 1);

    app.update(Msg::Key(key(KeyCode::Backspace)));
    app.checkpoint_now();
    let cwd = app.state.session.cwd.clone();
    drain_writer(app, writer);

    assert!(AppSession::list(&cwd, &dir).unwrap().is_empty());
}

/// A grant made before the first turn is persisted by the ordinary checkpoint,
/// so the attach has to adopt it instead of reading it as a conflict.
#[test]
fn a_grant_made_before_the_first_run_survives_publication() {
    let (_tmp, _dir, writer, mut app) = pending_app();
    let record = conversation_permission_record();
    app.permissions
        .load_structured_conversation_rules(vec![record.clone()]);
    app.checkpoint_now();

    app.publish_conversation_permissions().unwrap();

    let published = app.conversation_permissions.published().unwrap().load();
    assert_eq!(published.records.len(), 1);
    assert_eq!(published.records[0].id, record.id);
    drain_writer(app, writer);
}

/// `/new` hands the tab a fresh session, which owes a row no sooner than the
/// one it replaced did.
#[test]
fn reset_session_writes_no_row_until_its_first_run() {
    let (_tmp, dir, writer, mut app) = pending_app();
    app.submit_prompt(queued_msg(FIRST_TURN_PROMPT));
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(FIRST_TURN_PROMPT.into()),
    );
    let retired = app.state.session.id;

    app.reset_session();
    app.checkpoint_now();

    assert!(matches!(
        app.conversation_permissions,
        ConversationPermissions::Pending
    ));
    assert_ne!(app.state.session.id, retired);
    let saved = AppSession::list(&app.state.session.cwd, &dir).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, retired);
    drain_writer(app, writer);
}

/// The evaluator can be served by a provider this session never chose. Billing
/// that to the chat provider would make `--group-by provider` describe a
/// session that never happened.
#[test]
fn goal_evaluation_is_billed_to_its_own_provider_and_purpose() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::GoalEvaluation {
        seq: 1,
        goal: 1,
        started_at_ms: 0,
        at_ms: 0,
        verdict: GoalVerdict::NotMet,
        reason: GOAL_REASON.into(),
        evaluation: 1,
        applied: true,
        outcome: GoalEvaluationOutcome::Applied,
        usage: TokenUsage {
            input: GOAL_INPUT,
            output: GOAL_OUTPUT,
            ..Default::default()
        },
        cost: Some(GOAL_COST),
        billing: Billing::Api,
        model: format!("{OTHER_PROVIDER}/{LEDGER_MODEL}"),
    }));
    drain_writer(app, writer);

    let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
    assert_eq!(rows.len(), 1, "{GOAL_SPEND_IS_ITS_OWN}");
    assert_eq!(rows[0].provider, OTHER_PROVIDER, "{GOAL_SPEND_IS_ITS_OWN}");
    assert_eq!(rows[0].model, LEDGER_MODEL, "{GOAL_SPEND_IS_ITS_OWN}");
    assert_eq!(
        rows[0].purpose,
        LedgerPurpose::Goal.storage_name(),
        "{GOAL_SPEND_IS_ITS_OWN}"
    );
    assert_eq!(rows[0].cost, GOAL_COST, "{GOAL_SPEND_IS_ITS_OWN}");
}

/// A live skill-pack flip reaches a remote tab, whose commands come from its own project
/// rather than the ones the event loop rediscovers locally.
#[test_case(SkillPacks::default() ; "all_off")]
#[test_case(SkillPacks { pstack: true, ..SkillPacks::default() } ; "pstack_on")]
#[test_case(SkillPacks { mattpocock: true, ..SkillPacks::default() } ; "mattpocock_on")]
#[test_case(SkillPacks { emil: true, ..SkillPacks::default() } ; "emil_on")]
#[test_case(SkillPacks { knowledge_work: true, ..SkillPacks::default() } ; "knowledge_work_on")]
#[test_case(SkillPacks { pstack: true, mattpocock: true, emil: true, knowledge_work: true } ; "all_on")]
fn a_remote_tab_follows_the_skill_pack_switches(packs: SkillPacks) {
    let mut app = test_app();
    let original = remote_workspace_session();
    let workspace = WorkspaceSession::new(
        WorkspaceHandle::new(
            original.binding().authority().clone(),
            WorkspaceCapabilities::default(),
            WorkspaceServices {
                assets: Some(Arc::new(EmptyRemoteAssets)),
                ..Default::default()
            },
        )
        .unwrap(),
        original.binding().clone(),
        original.cursor().clone(),
    )
    .unwrap();
    app.remote_project_context = Some(
        smol::block_on(
            caudra_agent::remote_project_context::load_remote_project_context(&workspace),
        )
        .unwrap(),
    );
    app.workspace_session = Some(workspace);
    let poteto = caudra_agent::pstack::commands(true)[0].display_name();
    let grill = caudra_agent::skill_pack::commands_of(&caudra_agent::skill_pack::MATTPOCOCK, true)
        [0]
    .display_name();
    let animate = caudra_agent::skill_pack::commands_of(&caudra_agent::skill_pack::EMIL, true)[0]
        .display_name();
    let brief =
        caudra_agent::skill_pack::commands_of(&caudra_agent::skill_pack::KNOWLEDGE_WORK, true)[0]
            .display_name();

    app.set_skill_packs(SkillPacks {
        pstack: !packs.pstack,
        mattpocock: !packs.mattpocock,
        emil: !packs.emil,
        knowledge_work: !packs.knowledge_work,
    });
    app.set_skill_packs(packs.clone());

    let listed = |name: &str| app.command_palette.find_custom_command(name).is_some();
    assert_eq!(
        (
            listed(&poteto),
            listed(&grill),
            listed(&animate),
            listed(&brief)
        ),
        (packs.pstack, packs.mattpocock, packs.emil, packs.knowledge_work)
    );
}

#[test]
fn permission_request_closes_context_modal_before_taking_input() {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, CONTEXT_COMMAND);
    assert!(actions.is_empty());
    assert!(app.context_modal.is_open());
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(permission_event("request", "cargo check")));

    assert!(!app.context_modal.is_open());
    assert!(app.permission_prompt.is_open());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.permission_prompt.is_open());
}

/// A goal that is over cannot be stopped, so the footer offers no way to try.
#[test]
fn a_finished_goal_footer_has_no_clear() {
    let mut app = test_app();
    open_goal_panel(&mut app);
    let _ = rendered(&mut app);

    assert!(
        app.goal_panel
            .footer_hit(FooterCommand::Panel(PanelCommand::Run(GOAL_CLEAR)))
            .is_empty()
    );
    assert!(
        !app.goal_panel
            .footer_hit(FooterCommand::Panel(PanelCommand::Run(GOAL_MODEL)))
            .is_empty()
    );
}

const LUA_COMMAND_RAN: &str = "lua command with args must reach the plugin";

const LUA_COMMAND_NOT_SENT: &str = "lua command with args must not reach the model";

/// The palette hides a lua command once the typed words pass its `max_args`,
/// and a hidden command falls through to `handle_submit`, so a multi word
/// `nargs` command must still be routed to its plugin.
#[test]
fn typed_lua_command_with_args_executes() {
    let dir = test_state_dir();
    let mut app = build_app_with_lua(
        dir.clone(),
        Arc::new(test_writer(dir)),
        LuaCommandReader::from_commands(vec![LuaCommandInfo {
            name: "/deploy".into(),
            description: "Deploy the project".into(),
            plugin: "deploy_plugin".into(),
            max_args: usize::MAX,
            ..LuaCommandInfo::default()
        }]),
    );
    let (handle, probe) = caudra_lua::test_support::probed_event_handle();
    app.lua_event_handle = handle;

    let actions = type_and_submit(&mut app, "/deploy staging now");

    assert!(actions.is_empty(), "{LUA_COMMAND_NOT_SENT}");
    assert!(probe.try_recv().is_some(), "{LUA_COMMAND_RAN}");
}

/// A Lua command reached through an alias carries the hop count onward, or a
/// cycle of Lua aliases would never trip the cap. It goes out spelled as
/// registered, since only that spelling dispatches.
#[test]
fn run_cmdline_forwards_depth_to_lua_command() {
    let dir = test_state_dir();
    let mut app = build_app_with_lua(
        dir.clone(),
        Arc::new(test_writer(dir)),
        LuaCommandReader::from_commands(vec![LuaCommandInfo {
            name: "/Deploy".into(),
            description: "Deploy the project".into(),
            plugin: "deploy_plugin".into(),
            max_args: 0,
            ..LuaCommandInfo::default()
        }]),
    );
    let (handle, probe) = caudra_lua::test_support::probed_event_handle();
    app.lua_event_handle = handle;

    app.run_cmdline("/deploy", 3).unwrap();

    assert_eq!(
        probe.try_recv_command(),
        Some(("/Deploy".to_string(), String::new(), 3))
    );
}

/// The bar is drawn for whichever chat is on screen, so it must read that
/// chat's backoff and no other's, and its countdown cuts that chat's short.
#[test_case(0, 0, true, true   ; "the_main_chat_is_waiting_it_out")]
#[test_case(1, 0, false, false ; "the_main_chat_is_not_the_one_retrying")]
#[test_case(1, 1, true, true   ; "the_retrying_task_is_on_screen")]
fn the_focused_chats_countdown_is_drawn_and_clickable(
    retrying: usize,
    focused: usize,
    expect_chip: bool,
    expect_control: bool,
) {
    let mut app = app_with_retrying_subagent();
    if retrying == 0 {
        app.chats[1].clear_retry();
        app.chats[0].set_retry(retry_info());
    }
    app.active_chat = focused;

    let bar = rendered_wide(&mut app, SIGMA_BAR_WIDTH);

    assert_eq!(
        bar.contains(RETRY_COUNTDOWN_PREFIX),
        expect_chip,
        "{COUNTDOWN_DRAWN_FOR_THE_WRONG_CHAT}"
    );
    assert_eq!(
        app.status_hits
            .iter()
            .any(|hit| hit.target == StatusBarHitTarget::Retry),
        expect_control,
        "{RETRY_CONTROL_MISPLACED}"
    );
}

#[test]
fn permissions_command_lists_current_conversation_rules() {
    let mut app = test_app();
    app.permissions
        .load_structured_conversation_rules(vec![conversation_permission_record()]);

    app.execute_command(cmd("/permissions"), 0);
    app.finish_permission_jobs();

    assert!(app.permissions_picker.is_open());
}

#[test]
fn mcp_trust_once_dispatches_action_without_toggle() {
    let mut app = test_app();
    app.mcp_picker = awaiting_mcp_picker();
    app.execute_command(cmd("/mcp"), 0);

    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    let actions = app.update(Msg::Key(key(KeyCode::Char('o'))));
    assert!(matches!(
        actions.as_slice(),
        [Action::TrustMcpOnce(server)] if server == "project-srv"
    ));
}

#[test_case(false, true ; "opens_without_login")]
#[test_case(true, false ; "does_not_disrupt_login")]
fn awaiting_mcp_trust_startup_behavior(needs_login: bool, opens: bool) {
    let mut app = test_app();
    app.mcp_picker = awaiting_mcp_picker();

    app.open_awaiting_mcp_trust(needs_login);

    assert_eq!(app.mcp_picker.is_open(), opens);
}

#[test_case(false, false, true  ; "opens_when_unblocked")]
#[test_case(true,  false, false ; "does_not_disrupt_login")]
#[test_case(false, true,  false ; "does_not_stack_over_mcp_trust")]
fn awaiting_permission_config_trust_startup_behavior(
    needs_login: bool,
    open_mcp_trust: bool,
    opens: bool,
) {
    let mut app = app_awaiting_permission_config_trust();
    if open_mcp_trust {
        app.mcp_picker = awaiting_mcp_picker();
        app.open_awaiting_mcp_trust(false);
    }

    app.open_awaiting_permission_config_trust(needs_login);
    app.finish_permission_jobs();

    assert_eq!(app.permissions_picker.is_open(), opens);
}

#[test]
fn deferred_permission_config_trust_opens_after_mcp_trust_settles() {
    let mut app = app_awaiting_permission_config_trust();
    app.mcp_picker = awaiting_mcp_picker();
    app.open_awaiting_mcp_trust(false);
    app.open_awaiting_permission_config_trust(false);
    assert!(!app.permissions_picker.is_open());

    app.mcp_picker = McpPicker::new(
        McpSnapshotReader::empty(),
        McpConfigErrors::new(PathBuf::new()),
    );
    let _ = app.tick();
    app.finish_permission_jobs();

    assert!(app.permissions_picker.is_open());
}

#[test]
fn deferred_permission_config_trust_does_not_close_a_manual_mcp_picker() {
    let mut app = app_awaiting_permission_config_trust();
    app.mcp_picker = awaiting_mcp_picker();
    app.open_awaiting_mcp_trust(false);
    app.open_awaiting_permission_config_trust(false);
    app.mcp_picker = McpPicker::new(
        McpSnapshotReader::empty(),
        McpConfigErrors::new(PathBuf::new()),
    );
    app.mcp_picker.open();

    let _ = app.tick();

    assert!(app.mcp_picker.is_open());
    assert!(!app.permissions_picker.is_open());
    assert!(app.permission_job_pending());
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.mcp_picker.is_open());
    assert!(!app.permissions_picker.is_open());
    assert!(app.permission_config_trust_deferred);
    assert_eq!(app.tick_permission_config_trust(), Dirty::NO);
    app.finish_permission_jobs();
    assert!(app.permission_config_trust_deferred);
    assert_eq!(app.tick_permission_config_trust(), Dirty::YES);
    app.finish_permission_jobs();
    assert!(!app.permission_config_trust_deferred);
    assert!(app.permissions_picker.is_open());
}

#[test]
fn closing_login_advances_mcp_then_project_trust() {
    let mut app = app_awaiting_permission_config_trust();
    app.mcp_picker = awaiting_mcp_picker();
    app.login_picker.open(app.storage.clone());
    app.open_awaiting_mcp_trust(true);
    app.open_awaiting_permission_config_trust(true);

    let actions = app.handle_login_picker_action(LoginPickerAction::Close);

    assert!(actions.is_empty());
    assert!(!app.login_picker.is_open());
    assert!(app.mcp_picker.is_open());
    assert!(!app.permissions_picker.is_open());
    app.update(Msg::Key(key(KeyCode::Esc)));
    app.finish_permission_jobs();
    assert!(app.permissions_picker.is_open());
}

#[test]
fn permission_request_suspends_and_then_restores_project_trust() {
    let mut app = app_awaiting_permission_config_trust();
    app.open_awaiting_permission_config_trust(false);
    app.finish_permission_jobs();
    app.status = Status::Streaming;
    app.run_id = 1;
    assert!(app.permissions_picker.is_open());

    app.update(agent_msg(permission_event("request", "cargo check")));

    assert!(!app.permissions_picker.is_open());
    assert!(app.permission_prompt.is_open());
    app.update(Msg::Key(key(KeyCode::Esc)));
    let _ = app.tick();
    app.finish_permission_jobs();
    assert!(!app.permission_prompt.is_open());
    assert!(app.permissions_picker.is_open());
}

#[test_case("discover", true; "discover_opens_proposals_directly")]
#[test_case("suggested", true; "suggested_alias_opens_proposals_directly")]
#[test_case("", false; "plain_permissions_opens_rules")]
fn permissions_command_selects_the_requested_mode_with_large_rule_inventory(
    argument: &str,
    discover: bool,
) {
    let mut app = test_app();
    let rules = (0..PERMISSIONS_MODE_RULE_COUNT)
        .map(|index| {
            let mut rule = conversation_permission_record().rule;
            rule.resources[0].selector = PermissionResourceSelector::CommandPattern {
                pattern: format!("opsctl inspect task-{index:03}"),
            };
            PermissionRuleRecord::conversation(rule).unwrap()
        })
        .collect::<Vec<_>>();
    app.permissions
        .load_structured_conversation_rules(rules.clone());
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        let first = pattern_suggestion_candidate(&project);
        let mut second = first.clone();
        second.definition.name = PATTERN_TEST_OTHER_COMMAND.into();
        second.definition.context.executable_identity = PATTERN_TEST_OTHER_COMMAND.into();
        second.definition.argv[0] = PatternToken::Exact {
            value: PATTERN_TEST_OTHER_COMMAND.into(),
            role: ArgumentRole::Executable,
        };
        let (reply, receiver) = flume::bounded(1);
        reply
            .send(Arc::new(PatternDiscoveryOutcome::Ready(
                test_pattern_discovery_report(vec![first, second]),
            )))
            .unwrap();
        receiver
    })));
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    app.run_cmdline(&format!("/permissions {argument}"), 0)
        .unwrap();
    app.finish_permission_jobs();
    assert!(app.permissions_picker.is_open());
    assert_eq!(app.permissions_picker.discovery_mode(), discover);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            app.permissions_picker.view(frame, frame.area());
        })
        .unwrap();
    let screen = buffer_text(terminal.backend().buffer());
    for command in [PATTERN_TEST_COMMAND, PATTERN_TEST_OTHER_COMMAND] {
        assert_eq!(screen.contains(command), discover, "{screen}");
    }
    assert_eq!(screen.contains("Grants & policies"), !discover, "{screen}");
    assert_eq!(
        app.permissions.structured_rule_inventory().unwrap().len(),
        rules.len()
    );
}

#[test_case(false; "refresh_cancelled_before_completion")]
#[test_case(true; "ready_reply_cancelled_before_poll")]
fn permissions_discovery_refresh_and_cancel_are_explicit_single_requests(
    ready_before_cancel: bool,
) {
    let mut app = test_app();
    let (request, requested) = flume::unbounded();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, mode| {
        let (reply, receiver) = flume::bounded(1);
        request.send((project, mode, reply)).unwrap();
        receiver
    })));
    let (project, mode, first) = requested.try_recv().unwrap();
    assert_eq!(mode, PatternDiscoveryMode::Cached);
    first.send(pattern_suggestion_reply(&project)).unwrap();
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    let before = app.permissions.structured_rule_inventory().unwrap();
    app.run_cmdline("/permissions discover", 0).unwrap();
    app.finish_permission_jobs();
    for _ in 0..3 {
        app.update(Msg::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
        )));
    }
    let (project, mode, cancelled) = requested.try_recv().unwrap();
    assert_eq!(mode, PatternDiscoveryMode::Refresh);
    assert!(requested.is_empty());
    assert!(matches!(
        app.permissions_picker.discovery_state(),
        DiscoveryState::Loading
    ));
    if ready_before_cancel {
        cancelled.send(pattern_suggestion_reply(&project)).unwrap();
    }
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('x'),
        KeyModifiers::CONTROL,
    )));
    assert!(cancelled.is_disconnected());
    assert!(app.permissions_picker.discovery_cancelled());
    assert_eq!(app.poll_pattern_suggestions(), Dirty::NO);
    app.request_pattern_suggestions();
    assert!(requested.is_empty());
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('r'),
        KeyModifiers::CONTROL,
    )));
    let (project, mode, reply) = requested.try_recv().unwrap();
    assert_eq!(mode, PatternDiscoveryMode::Refresh);
    reply.send(pattern_suggestion_reply(&project)).unwrap();
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    for code in ['g', 'r', 'x'] {
        app.update(Msg::Key(KeyEvent::new_with_kind(
            KeyCode::Char(code),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        )));
    }
    assert!(requested.is_empty());
    assert!(app.pending_pattern_suggestions.is_none());
    assert_eq!(app.permissions.structured_rule_inventory().unwrap(), before);
}

#[test_case(false; "worker_reports_failure")]
#[test_case(true; "worker_channel_disconnects")]
fn permissions_discovery_failures_remain_visible_and_retryable(disconnected: bool) {
    let mut app = test_app();
    let (request, requested) = flume::unbounded();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |_, _| {
        request.send(()).unwrap();
        let (reply, receiver) = flume::bounded(1);
        if !disconnected {
            reply
                .send(Arc::new(PatternDiscoveryOutcome::Unavailable(
                    PATTERN_WORKER_UNAVAILABLE,
                )))
                .unwrap();
        }
        receiver
    })));
    requested.try_recv().unwrap();
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    let DiscoveryState::Complete(outcome) = app.permissions_picker.discovery_state() else {
        panic!("missing discovery failure")
    };
    let expected = if disconnected {
        PATTERN_WORKER_DISCONNECTED
    } else {
        PATTERN_WORKER_UNAVAILABLE
    };
    assert!(
        matches!(outcome.as_ref(), PatternDiscoveryOutcome::Unavailable(reason) if *reason == expected)
    );
    app.run_cmdline("/permissions discover", 0).unwrap();
    app.finish_permission_jobs();
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('r'),
        KeyModifiers::CONTROL,
    )));
    requested.try_recv().unwrap();
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    assert!(
        app.permissions
            .structured_rule_inventory()
            .unwrap()
            .is_empty()
    );
}

#[test_case(false; "project_revision_changed")]
#[test_case(true; "manager_replaced_at_same_project")]
fn completed_discovery_status_is_not_reused_across_permission_contexts(replace: bool) {
    let mut app = test_app();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        let (reply, receiver) = flume::bounded(1);
        reply.send(pattern_suggestion_reply(&project)).unwrap();
        receiver
    })));
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    app.open_permissions_picker().unwrap();
    app.finish_permission_jobs();
    let project = app.permissions.project_cwd();
    if replace {
        app.permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            project,
            Arc::default(),
        ));
    } else {
        app.permissions.set_project(&project);
    }
    assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    assert!(!app.permissions_picker.is_open());
    assert!(matches!(
        app.permissions_picker.discovery_state(),
        DiscoveryState::Idle
    ));
    assert!(app.pending_pattern_suggestions.is_none());
}

#[test]
fn changing_projects_closes_stale_permission_config_actions() {
    let mut app = app_awaiting_permission_config_trust();
    app.open_awaiting_permission_config_trust(false);
    app.finish_permission_jobs();
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("destination");
    std::fs::create_dir(&project).unwrap();
    assert!(app.permissions_picker.is_open());

    app.install_working_directory(&project, PermissionsConfig::default());

    assert!(!app.permissions_picker.is_open());
    assert!(!app.permission_config_trust_deferred);
}

#[test]
fn closing_mcp_trust_opens_deferred_permission_config_trust() {
    let mut app = app_awaiting_permission_config_trust();
    app.mcp_picker = awaiting_mcp_picker();
    app.open_awaiting_mcp_trust(false);
    app.open_awaiting_permission_config_trust(false);

    let actions = app.update(Msg::Key(key(KeyCode::Esc)));
    app.finish_permission_jobs();

    assert!(actions.is_empty());
    assert!(!app.mcp_picker.is_open());
    assert!(app.permissions_picker.is_open());
}

#[test]
fn trusting_project_permission_config_refreshes_picker() {
    let mut app = app_awaiting_permission_config_trust();
    app.execute_command(cmd("/permissions"), 0);
    app.finish_permission_jobs();
    assert_eq!(
        app.lifecycle_blocker().as_deref(),
        Some(PROJECT_PERMISSION_CONFIG_TRUST_BLOCKER)
    );

    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    app.finish_permission_jobs();

    assert!(!app.permissions.needs_project_permission_config_trust());
    assert!(app.permissions_picker.is_open());
    assert!(!app.permissions_picker.discovery_mode());
    assert!(app.permissions.active_policy().iter().any(|policy| {
        policy.origin == RuleOrigin::Config
            && policy.rule.tool == ToolKey::native("bash")
            && policy.rule.effect == Effect::Allow
            && policy.rule.scope.as_deref() == Some(PROJECT_PERMISSION_TEST_SCOPE)
    }));
    assert_eq!(app.lifecycle_blocker(), None);
    assert_eq!(
        app.status_bar.flash_text(),
        Some("Project permission config trusted")
    );
    let backend = ratatui::backend::TestBackend::new(120, 18);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            app.permissions_picker.view(frame, frame.area());
        })
        .unwrap();
    let screen = buffer_text(terminal.backend().buffer());
    assert!(!screen.contains("no authority has been granted"));
    assert!(screen.contains("Shell allow patterns are active"));
    assert!(screen.contains("Trust or revoke"));
    assert!(!screen.contains("needs review"));

    assert!(app.update(Msg::Key(key(KeyCode::Down))).is_empty());
    terminal
        .draw(|frame| {
            app.permissions_picker.view(frame, frame.area());
        })
        .unwrap();
    let screen = buffer_text(terminal.backend().buffer());
    for visible in ["Allow  bash:", "configuration", "read-only"] {
        assert!(screen.contains(visible), "{visible}: {screen}");
    }
    for word in PROJECT_PERMISSION_TEST_SCOPE.split_whitespace() {
        assert!(screen.contains(word), "{word}: {screen}");
    }
    assert!(app.permissions.project_permission_config_trusted());
    assert!(
        app.update(Msg::Key(workbench_keys::LIST_FIRST.to_key_event()))
            .is_empty()
    );

    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    app.finish_permission_jobs();
    assert!(app.permissions.needs_project_permission_config_trust());
    assert_eq!(
        app.status_bar.flash_text(),
        Some("Project permission config trust revoked")
    );
}

#[test]
fn project_permission_config_trust_blocks_only_while_picker_is_open() {
    let mut app = app_awaiting_permission_config_trust();
    assert_eq!(app.lifecycle_blocker(), None);

    app.execute_command(cmd("/permissions"), 0);
    app.finish_permission_jobs();
    assert_eq!(
        app.lifecycle_blocker().as_deref(),
        Some(PROJECT_PERMISSION_CONFIG_TRUST_BLOCKER)
    );
    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.permissions_picker.is_open());
    assert!(app.permissions.needs_project_permission_config_trust());
    assert_eq!(app.lifecycle_blocker(), None);
}

/// A held `Backspace` keeps deleting in the follow-up, as it does in the
/// composer, rather than stopping after the first character.
#[test_case(KeyEventKind::Press; "legacy_autorepeat")]
#[test_case(KeyEventKind::Repeat; "reported_autorepeat")]
fn a_held_backspace_keeps_deleting_the_btw_follow_up(kind: KeyEventKind) {
    let (mut app, _script) = btw_awaiting_follow_up();
    for _ in 0..2 {
        dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    }
    assert_eq!(btw_input(&app), BTW_FOLLOW_UP_TRIMMED);
}

#[test]
fn a_stopped_task_aside_tells_clients_it_was_cancelled() {
    let (mut app, _steer_rx) = focused_task_btw_app();
    let _live = task_btw_source(&mut app, TaskSource::Live, true);
    let received = attach_aside_client(&app);
    let AsideAdmission::Started { run_id, .. } = controlled_aside(
        &mut app,
        Some(TASK_ID.into()),
        AsidePrompt::Question(BTW_QUESTION.into()),
    ) else {
        panic!("{BTW_NOT_SENT}")
    };
    assert!(stop_controlled_aside(&mut app, run_id));

    let published = published_asides(&received);
    assert!(published.iter().all(|event| event.aside_id == run_id
        && event.task_id.as_deref() == Some(TASK_ID)
        && event.controller.is_none()));
    assert_eq!(
        published.last().map(|event| &event.change),
        Some(&AsideChange::Ended {
            end: AsideEnd::cancelled()
        })
    );
}

#[test]
fn a_clarification_reaches_clients_marked_as_one() {
    let (mut app, _answers) = question_btw_app();
    let received = attach_aside_client(&app);
    question_btw_streaming(&mut app);
    let published = published_asides(&received);
    assert!(published.iter().all(|event| event.clarifying));
    assert_eq!(started_by(&published), [None]);
}

const BTW_FOLLOW_UP_TRIMMED: &str = "and postgre";

/// What the side run's read handed back to the model.
fn btw_read_result(requests: &[BtwRequest]) -> Option<(String, bool)> {
    requests
        .iter()
        .flat_map(|request| &request.messages)
        .flat_map(|message| &message.content)
        .find_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } if tool_use_id == BTW_CALL => Some((content.clone(), *is_error)),
            _ => None,
        })
}

#[test_case(PermissionAnswer::AllowOnce, false ; "approve_runs_the_read")]
#[test_case(PermissionAnswer::Deny, true ; "deny_fails_the_read")]
fn the_btw_run_goes_on_after_its_approval_is_answered(answer: PermissionAnswer, refused: bool) {
    let (mut app, script, request_id) = btw_awaiting_approval();

    app.apply_permission_decision(PermissionDecision { request_id, answer });
    app.finish_permission_jobs();
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();

    assert!(app.btw.is_open());
    assert!(!app.permission_prompt.is_open());
    assert_eq!(
        app.btw.window().and_then(SideTranscript::text).as_deref(),
        Some(BTW_ANSWER)
    );
    let requests: Vec<BtwRequest> = script.requests.try_iter().collect();
    let (content, is_error) = btw_read_result(&requests).expect("the read reached the model");
    assert_eq!(is_error, refused);
    assert_eq!(content == MOCK_TOOL_OUTPUT, !refused, "{content}");
}

#[test]
fn a_press_leaves_the_permission_prompt_standing() {
    let mut app = streaming_app();
    app.update(agent_msg(permission_event("request", "cargo check")));
    let _ = rendered(&mut app);
    assert!(app.permission_prompt.is_open());

    let (column, row) = OUTSIDE_MODAL;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.permission_prompt.is_open(), "{FORM_STANDING}");
}

#[test]
fn associated_ime_text_cannot_choose_a_permission() {
    let mut app = test_app();
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    rendered(&mut app);
    app.update(associated_key(key(KeyCode::Null), Some("y")));
    assert!(app.permission_prompt.is_open());
    assert!(app.input_box.is_empty());
    app.update(associated_key(key(KeyCode::Char('n')), Some("n")));
    assert!(app.permission_prompt.is_open());
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    assert!(rendered_visible_text(&mut app).contains(KEYBOARD_COMMIT));
    assert!(app.input_box.is_empty());
}

#[test_case(None; "missing_text")]
#[test_case(Some(""); "empty_text")]
#[test_case(Some(KEYBOARD_COMMIT); "multiple_scalars")]
fn associated_invalid_approval_text_cannot_choose_a_permission(text: Option<&str>) {
    let mut app = test_app();
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    rendered(&mut app);
    assert!(
        app.update(associated_key(key(KeyCode::Char('y')), text))
            .is_empty()
    );
    assert_eq!(
        app.permission_prompt.request_id(),
        Some(REPORTED_PERMISSION_FIRST)
    );
    assert!(app.input_box.is_empty());
}

#[test_case(None, false; "missing_text")]
#[test_case(Some(""), false; "empty_text")]
#[test_case(Some(KEYBOARD_COMMIT), false; "multiple_scalars")]
#[test_case(Some("o"), true; "generated_trust_once")]
fn associated_mcp_trust_once_requires_its_logical_character(text: Option<&str>, trusts: bool) {
    let mut app = test_app();
    app.mcp_picker = awaiting_mcp_picker();
    app.execute_command(cmd("/mcp"), 0);
    let actions = app.update(associated_key(key(KeyCode::Char('o')), text));
    if trusts {
        assert!(matches!(
            actions.as_slice(),
            [Action::TrustMcpOnce(server)] if server == KEYBOARD_MCP_SERVER
        ));
    } else {
        assert!(actions.is_empty());
        assert!(app.mcp_picker.is_open());
        if text == Some(KEYBOARD_COMMIT) {
            assert!(rendered_visible_text(&mut app).contains(KEYBOARD_COMMIT));
        }
    }
    assert!(app.input_box.is_empty());
}

#[test_case(None; "missing_text")]
#[test_case(Some(""); "empty_text")]
#[test_case(Some(KEYBOARD_COMMIT); "multiple_scalars")]
#[test_case(Some("x"); "different_character")]
fn associated_mcp_project_trust_requires_a_logical_confirmation(text: Option<&str>) {
    let mut app = test_app();
    app.mcp_picker = awaiting_mcp_picker();
    app.execute_command(cmd("/mcp"), 0);
    assert!(
        app.update(associated_key(key(KeyCode::Char('p')), Some("p")))
            .is_empty()
    );
    assert!(
        app.update(associated_key(key(KeyCode::Char('y')), text))
            .is_empty()
    );
    assert!(app.mcp_picker.is_open());
    let actions = app.update(associated_key(key(KeyCode::Char('y')), Some("y")));
    assert!(matches!(
        actions.as_slice(),
        [Action::TrustMcpProject(server)] if server == KEYBOARD_MCP_SERVER
    ));
    assert!(app.input_box.is_empty());
}

#[test_case(open_help_modal; "help")]
#[test_case(open_usage_modal; "usage")]
#[test_case(open_logs_modal; "logs")]
#[test_case(open_docs_modal; "docs")]
#[test_case(open_context_modal; "context")]
#[test_case(open_tools_modal; "tools")]
#[test_case(open_decisions_modal; "decisions")]
#[test_case(open_skills_modal; "skills")]
#[test_case(open_storage_modal; "storage")]
#[test_case(open_system_prompt_modal; "system_prompt")]
#[test_case(open_projection_modal; "projection")]
#[test_case(open_goal_panel; "goal")]
#[test_case(open_model_picker; "model_picker")]
#[test_case(open_command_modal; "command_modal")]
#[test_case(open_relocation_picker; "relocation_picker")]
#[test_case(open_permission_test_editor; "paste_editor")]
#[test_case(open_permission_test_leader; "leader")]
#[test_case(|app| app.mcp_picker.open(); "mcp_picker")]
#[test_case(|app| { app.execute_command(cmd("/permissions"), 0); app.finish_permission_jobs(); }; "permissions_picker")]
fn permission_ownership_survives_overlays_before_and_after_arrival(open: fn(&mut App)) {
    for workbench in [false, true] {
        for overlay_first in [false, true] {
            let mut app = if workbench {
                open_workbench()
            } else {
                test_app()
            };
            if overlay_first {
                open(&mut app);
                rendered(&mut app);
            }
            app.status = Status::Streaming;
            app.run_id = 1;
            app.update(agent_msg(permission_event(
                REPORTED_PERMISSION_FIRST,
                REPORTED_PERMISSION_COMMAND,
            )));
            if !overlay_first {
                open(&mut app);
            }
            assert!(app.update(Msg::Key(key(KeyCode::Char('y')))).is_empty());
            assert_eq!(
                app.permission_prompt.request_id(),
                Some(REPORTED_PERMISSION_FIRST)
            );
            let screen = rendered(&mut app);
            for visible in [
                PERMISSION_TITLE,
                REPORTED_PERMISSION_COMMAND,
                PERMISSION_ALLOW_HINT,
            ] {
                assert!(screen.contains(visible), "{visible}: {screen}");
            }
            app.update(Msg::Key(key(KeyCode::Tab)));
            rendered(&mut app);
            assert!(app.update(Msg::Key(key(KeyCode::Char('y')))).is_empty());
            assert!(!app.permission_prompt.is_open());
            assert_eq!(app.exit_request, ExitRequest::None);
        }
    }
}

#[test_case(open_help_modal; "help")]
#[test_case(open_logs_modal; "logs")]
#[test_case(open_docs_modal; "docs")]
#[test_case(open_permission_test_editor; "paste_editor")]
#[test_case(|app| { app.run_builtin(BuiltinAction::Workbench); }; "workbench")]
fn visible_permission_buttons_own_the_pointer_over_other_overlays(open: fn(&mut App)) {
    let mut app = test_app();
    open(&mut app);
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    let (row, column) = screen_hit(&mut app, PERMISSION_ALLOW_HINT);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(app.update(mouse_event(kind, column, row)).is_empty());
    }
    assert!(!app.permission_prompt.is_open());
}

#[test_case(false; "paste_editor")]
#[test_case(true; "workbench")]
fn permission_guidance_owns_paste_instead_of_the_hidden_editor(workbench: bool) {
    let mut app = test_app();
    open_permission_test_editor(&mut app);
    if workbench {
        app.run_builtin(BuiltinAction::Workbench);
    }
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    app.update(Msg::Key(key(KeyCode::Char(PERMISSION_GUIDANCE_KEY))));
    app.update(Msg::Paste(REPORTED_PERMISSION_COMMAND.into()));
    assert!(rendered(&mut app).contains(&format!(
        "{PERMISSION_GUIDANCE_PROMPT}{REPORTED_PERMISSION_COMMAND}"
    )));
    assert_eq!(
        app.input_box.expanded_text(),
        format!("{PERMISSION_EDITOR_DRAFT} ")
    );
    assert!(app.paste_editor.is_open());
}

#[test_case(true; "release_before_permission_arrives")]
#[test_case(false; "release_after_permission_arrives")]
fn fresh_enter_accepts_initial_permission_after_submitting_a_message(release_before: bool) {
    let mut app = test_app();
    app.update(Msg::Paste(REPORTED_PERMISSION_COMMAND.into()));
    let actions = dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Press);
    assert!(matches!(actions.as_slice(), [Action::SendMessage(input)]
        if input.message == REPORTED_PERMISSION_COMMAND));
    assert_eq!(app.status, Status::Streaming);
    assert!(app.input_box.is_empty());
    if release_before {
        assert!(
            dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Release).is_empty()
        );
    }
    app.update(agent_msg(permission_event(
        REPORTED_PERMISSION_FIRST,
        REPORTED_PERMISSION_COMMAND,
    )));
    if !release_before {
        assert!(
            dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Release).is_empty()
        );
    }
    assert_eq!(
        app.permission_prompt.request_id(),
        Some(REPORTED_PERMISSION_FIRST)
    );
    let screen = rendered(&mut app);
    assert!(screen.contains(PERMISSION_TITLE));
    assert!(screen.contains(PERMISSION_ALLOW_HINT));
    assert!(dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Press).is_empty());
    assert!(!app.permission_prompt.is_open());
    assert!(app.input_box.is_empty());
    assert_eq!(app.exit_request, ExitRequest::None);
}

#[test_case('y', KeyEventKind::Press; "legacy_once")]
#[test_case('a', KeyEventKind::Press; "legacy_project")]
#[test_case('y', KeyEventKind::Repeat; "reported_once")]
#[test_case('a', KeyEventKind::Repeat; "reported_project")]
fn a_key_held_before_the_first_permission_needs_rearming(shortcut: char, kind: KeyEventKind) {
    for release in [false, true] {
        let mut app = streaming_app();
        app.run_id = 1;
        let held = key(KeyCode::Char(shortcut));
        assert!(dispatch_reported_key(&mut app, held, kind).is_empty());
        assert_eq!(app.input_box.buffer.value(), shortcut.to_string());
        let mut request = Box::new(PermissionRequest::from_legacy(
            REPORTED_PERMISSION_FIRST.into(),
            ToolKey::native("bash"),
            vec![REPORTED_PERMISSION_COMMAND.into()],
            serde_json::json!({"command": REPORTED_PERMISSION_COMMAND}),
            Path::new("/project"),
            false,
        ));
        request.presentation.project = Some("/project".into());
        app.update(agent_msg(AgentEvent::PermissionRequest(request)));
        assert!(rendered(&mut app).contains(PERMISSION_TITLE));
        assert!(dispatch_reported_key(&mut app, held, KeyEventKind::Press).is_empty());
        assert_eq!(
            app.permission_prompt.request_id(),
            Some(REPORTED_PERMISSION_FIRST)
        );
        if release {
            dispatch_reported_key(&mut app, held, KeyEventKind::Release);
        } else {
            app.update(Msg::Key(key(KeyCode::Tab)));
        }
        rendered(&mut app);
        assert!(dispatch_reported_key(&mut app, held, KeyEventKind::Press).is_empty());
        assert!(!app.permission_prompt.is_open());
        assert_eq!(app.input_box.buffer.value(), shortcut.to_string());
    }
}

#[test_case(KeyEventKind::Repeat; "repeat_cannot_quit_or_run_a_leader_action")]
#[test_case(KeyEventKind::Release; "release_cannot_quit_or_run_a_leader_action")]
fn reported_permission_key_kinds_never_activate_global_shortcuts(kind: KeyEventKind) {
    let mut app = test_app();
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    app.which_key.arm();
    for key in [kb::QUIT.to_key_event(), chord::HELP.to_key_event()] {
        assert!(dispatch_reported_key(&mut app, key, kind).is_empty());
        assert!(app.permission_prompt.is_open());
        assert!(app.which_key.is_armed());
        assert_eq!(app.exit_request, ExitRequest::None);
    }
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn reported_key_routing_preserves_paste_editor_editing(kind: KeyEventKind) {
    let mut app = test_app();
    open_permission_test_editor(&mut app);
    dispatch_reported_key(&mut app, key(KeyCode::End), kind);
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    assert!(rendered(&mut app).contains(&format!("{PERMISSION_EDITOR_DRAFT}X")));
    dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    assert!(rendered(&mut app).contains(PERMISSION_EDITOR_DRAFT));
    assert!(app.paste_editor.is_open());
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn custom_question_answer_preserves_edit_repeats_without_repeating_decisions(kind: KeyEventKind) {
    let mut app = streaming_app();
    let answers = pending_answer(&mut app);
    open_question(&mut app);
    bind_answer(&mut app, &answers);
    app.update(Msg::Key(key(KeyCode::Down)));
    assert!(dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Repeat).is_empty());
    assert!(!app.question_form.text_input_active());
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.question_form.text_input_active());
    app.update(Msg::Paste(REPEAT_FIELD_TEXT.into()));
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    assert!(rendered(&mut app).contains(&format!("{REPEAT_FIELD_TEXT}X")));
    for _ in 0..2 {
        dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    }
    for event in [
        key(KeyCode::Enter),
        key(KeyCode::Esc),
        kb::QUIT.to_key_event(),
    ] {
        assert!(dispatch_reported_key(&mut app, event, KeyEventKind::Repeat).is_empty());
        assert!(app.question_form.text_input_active());
        assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(app.status, Status::Streaming);
    }
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(!app.question_form.is_open());
    assert!(!app.question_form.text_input_active());
    let submitted: Vec<Vec<String>> = serde_json::from_str(&answers.try_recv().unwrap()).unwrap();
    assert_eq!(submitted, vec![vec![REPEAT_FIELD_EDITED.to_owned()]]);
    assert!(app.input_box.is_empty());
}

#[test_case(KeyCode::Enter; "enter")]
#[test_case(KeyCode::Char('y'); "yes")]
fn reported_repeats_cannot_accept_project_trust_confirmation(code: KeyCode) {
    let mut app = app_awaiting_permission_config_trust();
    app.open_awaiting_permission_config_trust(false);
    app.finish_permission_jobs();
    app.update(Msg::Key(key(KeyCode::Enter)));
    rendered(&mut app);
    assert!(dispatch_reported_key(&mut app, key(code), KeyEventKind::Repeat).is_empty());
    assert!(app.permissions.needs_project_permission_config_trust());
    assert!(app.permissions_picker.is_open());
}

#[test]
fn ctrl_c_denies_permission_prompt() {
    let mut app = test_app();
    app.permission_prompt.open(
        "id".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["execute".into()],
        None,
    );
    assert!(app.permission_prompt.is_open());

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(!app.permission_prompt.is_open());
    assert!(actions.is_empty());
}

#[test]
fn subagent_permission_requests_remain_in_fifo_order() {
    let mut app = app_with_subagent_id("sub1");
    app.update(subagent_msg(
        permission_event("subagent-request", "cargo test"),
        "sub1",
        Some("research"),
    ));
    app.update(agent_msg(permission_event("main-request", "cargo check")));

    assert_eq!(app.permission_prompt.pending_count(), 2);
    assert_eq!(app.permission_prompt.request_id(), Some("subagent-request"));
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert_eq!(app.permission_prompt.request_id(), Some("main-request"));
}

#[test]
fn covered_permission_event_removes_the_matching_queued_prompt() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.permission_prompt.open(
        "first".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["cargo test".into()],
        None,
    );
    app.permission_prompt.open(
        "covered".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["cargo test".into()],
        None,
    );

    app.update(agent_msg(AgentEvent::PermissionRequestResolved {
        request_id: "covered".into(),
        source_request_id: "first".into(),
        by: None,
    }));

    assert_eq!(app.permission_prompt.pending_count(), 1);
    assert_eq!(app.permission_prompt.request_id(), Some("first"));
}

#[test]
fn permission_decision_answers_manager_request_id_directly() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let manager = Arc::clone(&app.permissions);
    let (event_tx, event_rx) = flume::unbounded();
    let event_sender = caudra_agent::EventSender::new(event_tx, 1);
    let (_cancel_trigger, cancel) = caudra_agent::CancelToken::new();
    let task = smol::spawn(async move {
        let legacy_rx = caudra_agent::AnswerBroker::default();
        manager
            .enforce(
                &ToolKey::native("bash"),
                &caudra_agent::tools::PermissionScopes::single("cargo test".into()),
                &serde_json::json!({"command": "cargo test"}),
                &event_sender,
                Some(&legacy_rx),
                "request-by-id",
                &cancel,
                None,
            )
            .await
    });
    let envelope = event_rx.recv_timeout(PERMISSION_TEST_TIMEOUT).unwrap();
    assert_eq!(app.permissions.pending_count(), 1);
    app.update(Msg::Agent(Box::new(envelope)));
    rendered(&mut app);

    app.update(Msg::Key(key(KeyCode::Char('y'))));
    app.finish_permission_jobs();

    assert!(smol::block_on(futures_lite::future::or(
        async { task.await.is_ok() },
        async {
            smol::Timer::after(PERMISSION_TEST_TIMEOUT).await;
            false
        },
    )));
    assert_eq!(app.permissions.pending_count(), 0);
    assert!(app.permission_prompt.request_id().is_none());
}

#[test_case(false; "current_request")]
#[test_case(true; "queued_request")]
fn permission_updates_refresh_existing_requests_without_enqueuing(queued: bool) {
    const REQUEST_ID: &str = "updated-request";
    const ORIGINAL: &str = "cargo test";
    const UPDATED: &str = "cargo check";
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    if queued {
        app.update(agent_msg(permission_event("first", "cargo build")));
    }
    app.update(agent_msg(permission_event(REQUEST_ID, ORIGINAL)));
    rendered(&mut app);
    let AgentEvent::PermissionRequest(request) = permission_event(REQUEST_ID, UPDATED) else {
        unreachable!()
    };
    app.update(agent_msg(AgentEvent::PermissionRequestUpdated(request)));
    assert_eq!(
        app.permission_prompt.pending_count(),
        1 + usize::from(queued)
    );
    if queued {
        app.update(Msg::Key(key(KeyCode::Esc)));
    }
    assert_eq!(app.permission_prompt.request_id(), Some(REQUEST_ID));
    app.update(Msg::Key(key(KeyCode::Char('y'))));
    assert_eq!(app.permission_prompt.request_id(), Some(REQUEST_ID));
    let text = rendered(&mut app);
    assert!(text.contains(UPDATED));
    assert!(!text.contains(ORIGINAL));
}

const MID_BATCH_RESULT: &str = "file contents";

#[test]
fn attention_prioritizes_permission_and_normalizes_tool() {
    let mut app = test_app();
    app.pending_input = PendingInput::AuthRetry {
        waiters: HashMap::from([(None, AUTH_REQUEST.into())]),
    };
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(PathBuf::from("plan.md"));
    app.plan_form.on_plan_ready();
    app.permission_prompt.open(
        "id".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["execute".into()],
        None,
    );
    assert_eq!(
        app.attention(),
        Some(Notification::PermissionRequested {
            tool: Some("bash".into())
        })
    );

    app.permission_prompt.close();
    app.permission_prompt
        .open("id".into(), caudra_config::ToolKey::Wildcard, vec![], None);
    assert_eq!(
        app.attention(),
        Some(Notification::PermissionRequested { tool: None })
    );
}

#[test_case(Status::Idle, PaneState::Idle; "idle")]
#[test_case(Status::Streaming, PaneState::Working; "streaming")]
fn pane_status_without_user_decisions(status: Status, expected: PaneState) {
    let mut app = test_app();
    app.status = status;
    assert_eq!(
        app.pane_status().state,
        expected,
        "{PROGRAM_STATUS_AUTOMATIC}"
    );
}

#[test_case(ToolKey::native(SHELL_TOOL_NAME); "named_tool")]
#[test_case(ToolKey::Wildcard; "wildcard_tool")]
fn pane_status_permission_outranks_auth_and_streaming(tool: ToolKey) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.pending_input = PendingInput::AuthRetry {
        waiters: HashMap::from([(None, AUTH_REQUEST.into())]),
    };
    app.permission_prompt.open(
        PREVIEW_PERMISSION_ID.into(),
        tool,
        vec![PREVIEW_PERMISSION_COMMAND.into()],
        None,
    );
    assert_eq!(
        app.pane_status().state,
        PaneState::Blocked(Some(BlockKind::Permission)),
        "{PROGRAM_STATUS_DECISION}"
    );
    app.permission_prompt.close();
    assert_eq!(
        app.pane_status().state,
        PaneState::Blocked(Some(BlockKind::Auth)),
        "{PROGRAM_STATUS_DECISION}"
    );
    app.pending_input = PendingInput::None;
    assert_eq!(app.pane_status().state, PaneState::Working);
}

#[test_case(false; "mcp_trust")]
#[test_case(true; "project_permission_trust")]
fn pane_status_trust_requires_an_open_decision(project_permissions: bool) {
    let mut app = if project_permissions {
        app_awaiting_permission_config_trust()
    } else {
        let mut app = test_app();
        app.mcp_picker = awaiting_mcp_picker();
        app
    };
    assert_eq!(app.pane_status().state, PaneState::Idle);
    if project_permissions {
        app.open_awaiting_permission_config_trust(false);
        app.finish_permission_jobs();
    } else {
        app.open_awaiting_mcp_trust(false);
    }
    assert_eq!(
        app.pane_status().state,
        PaneState::Blocked(Some(BlockKind::Permission)),
        "{PROGRAM_STATUS_DECISION}"
    );
    app.permissions_picker.close();
    app.mcp_picker.close();
    assert_eq!(app.pane_status().state, PaneState::Idle);
}

#[test]
fn pane_status_names_the_tool_waiting_for_permission() {
    let mut app = test_app();
    app.permission_prompt.open(
        PREVIEW_PERMISSION_ID.into(),
        ToolKey::native(SHELL_TOOL_NAME),
        vec![PREVIEW_PERMISSION_COMMAND.into()],
        None,
    );

    assert_eq!(
        app.pane_status().label.as_deref(),
        app.attention()
            .map(|attention| attention.message())
            .as_deref()
    );
}

#[test_case(false; "visible_picker")]
#[test_case(true; "closed_picker")]
fn pane_status_permission_persistence_is_automatic(closed: bool) {
    let mut app = test_app();
    app.permissions = Arc::new(PermissionManager::new_persistent_in(
        PermissionsConfig::default(),
        app.permissions.project_cwd(),
        Arc::default(),
        app.storage.clone(),
    ));
    app.open_permissions_picker().unwrap();
    app.finish_permission_jobs();
    let manager = Arc::clone(&app.permissions);
    let (event_tx, event_rx) = flume::unbounded();
    let event_sender = EventSender::new(event_tx, app.run_id);
    let (_cancel_trigger, cancel) = CancelToken::new();
    let task = smol::spawn(async move {
        let responses = caudra_agent::AnswerBroker::default();
        manager
            .enforce(
                &ToolKey::native(SHELL_TOOL_NAME),
                &PermissionScopes::single(STAGED_COMMAND.into()),
                &serde_json::json!({"command": STAGED_COMMAND}),
                &event_sender,
                Some(&responses),
                PREVIEW_PERMISSION_ID,
                &cancel,
                None,
            )
            .await
    });
    let envelope = event_rx.recv_timeout(PERMISSION_TEST_TIMEOUT).unwrap();
    assert!(matches!(envelope.event, AgentEvent::PermissionRequest(_)));
    app.permission_prompt.open(
        PREVIEW_PERMISSION_ID.into(),
        ToolKey::native(SHELL_TOOL_NAME),
        vec![STAGED_COMMAND.into()],
        None,
    );
    assert_eq!(
        app.pane_status().state,
        PaneState::Blocked(Some(BlockKind::Permission))
    );
    app.request_permission_answer(PermissionDecision {
        request_id: PREVIEW_PERMISSION_ID.into(),
        answer: PermissionAnswer::AllowAlwaysLocal,
    });
    assert!(app.permission_mutation_pending());
    assert!(app.permissions_picker.is_open());
    assert!(app.permission_prompt.is_open());
    if closed {
        app.permissions_picker.close();
    }
    assert_eq!(
        app.pane_status().state,
        PaneState::Working,
        "{PROGRAM_STATUS_AUTOMATIC}"
    );
    app.finish_permission_jobs();
    assert_eq!(app.permissions.pending_count(), 0);
    assert!(smol::block_on(task).is_ok());
    assert!(
        app.permissions
            .structured_rule_inventory()
            .unwrap()
            .iter()
            .any(|record| record.rule.lifetime == PermissionLifetime::Project)
    );
    assert_eq!(app.pane_status().state, PaneState::Idle);
}

#[cfg(unix)]
#[test_case(false, PaneState::Blocked(None); "unsaved_draft")]
#[test_case(true, PaneState::Working; "draft_awaiting_persistence")]
fn pane_status_sandbox_draft_and_save(pending: bool, expected: PaneState) {
    let (_directory, _store, manager) = sandbox_manager_fixture();
    let mut app = test_app();
    app.sandbox_manager = manager;
    app.sandbox_manager.handle_key(key(KeyCode::Delete));
    app.sandbox_manager.handle_key(key(KeyCode::Char('s')));
    assert!(app.sandbox_manager.dirty());
    if pending {
        assert!(
            matches!(
                app.sandbox_manager.handle_key(kb::SAVE.to_key_event()),
                SandboxAction::Store { .. }
            ),
            "{PROGRAM_STATUS_SAVE}"
        );
    }
    assert_eq!(app.sandbox_manager.pending(), pending);
    assert_eq!(
        app.pane_status().state,
        expected,
        "{PROGRAM_STATUS_DECISION}"
    );
}

/// Checkpointing mid-batch used to freeze the tools as failed forever. The
/// synthetic closing message made the snapshot as long as the real results that
/// followed, so the append cursor never saw them.
#[test]
fn mid_batch_checkpoint_does_not_shadow_the_real_tool_results() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let mut history = attach_live_history(
        &mut app,
        vec![Message::user("go".into()), tool_use_msg("t1")],
    );
    app.checkpoint();

    history.push(tool_result_msg("t1", MID_BATCH_RESULT));
    app.checkpoint();

    let id = app.state.session.id;
    drain_writer(app, writer);

    let loaded = AppSession::load(id, &dir).unwrap();
    assert_eq!(loaded.messages().len(), 4);
    let Some(HistoryItemKind::ToolResult {
        content, is_error, ..
    }) = loaded.messages().iter().find_map(|item| match &item.kind {
        result @ HistoryItemKind::ToolResult { .. } => Some(result),
        _ => None,
    })
    else {
        panic!("expected one real tool result: {:?}", loaded.messages());
    };
    assert_eq!((content.as_str(), *is_error), (MID_BATCH_RESULT, false));
}

#[test]
fn a_sideways_wheel_pans_the_diagram_under_the_pointer() {
    let mut app = app_with_chart();
    let reachable: Vec<u16> = (0..24)
        .filter(|&row| {
            app.update(mouse_event(MouseEventKind::ScrollRight, 5, row));
            let panned = app.chats[0].panned_diagram_count() > 0;
            if panned {
                app.update(mouse_event(MouseEventKind::ScrollLeft, 5, row));
                assert_eq!(app.chats[0].panned_diagram_count(), 0, "row {row} resets");
            }
            panned
        })
        .collect();

    assert!(
        !reachable.is_empty(),
        "the wheel must reach the diagram rows"
    );
    assert!(
        reachable.len() < 24,
        "rows outside the diagram must not pan: {reachable:?}"
    );
}

const PROMPT_UNANSWERABLE: &str =
    "the prompt must answer before the workbench, or the session hangs on it";

/// The severe one: an invisible prompt that still owns the keyboard cannot be
/// answered, so the agent waits on it forever.
#[test]
fn a_permission_prompt_is_visible_and_answerable_over_the_workbench() {
    let mut app = open_workbench();
    app.permission_prompt.open(
        "id".into(),
        caudra_config::ToolKey::native("bash"),
        vec!["execute".into()],
        None,
    );

    assert!(
        rendered(&mut app).contains(PERMISSION_TITLE),
        "{OVERLAY_HIDDEN}"
    );

    app.update(Msg::Key(kb::QUIT.to_key_event()));

    assert!(!app.permission_prompt.is_open(), "{PROMPT_UNANSWERABLE}");
    assert!(app.workbench.is_open(), "{PROMPT_UNANSWERABLE}");
}
