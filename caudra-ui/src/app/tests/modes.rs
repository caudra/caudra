use super::*;
use test_case::test_case;

const SELECTED_PLAN_TOOLS: &str = "Selected Plan · next user message";

const EXECUTING_BUILD_TOOLS: &str = "Executing Build · Selected Plan pending";

const EXECUTING_PLAN_TOOLS: &str = "Executing Plan · Selected Build pending";

const PREVIEW_QUEUED_TEXT: &str = "leave this queued request unchanged";

const IMPLEMENT_REVISION: &str = "revision";

const COMMITTED_PLAN_PATH: &str = "/unreadable/committed-plan.md";

const STALE_PLAN_PATH: &str = "/unreadable/stale-plan.md";

const STALE_PLAN_REF: &str = "plan-stale";

const COMMITTED_PLAN_CALL: &str = "committed-plan-write";

const VIEW_DEFAULT_MSG: &str = "an app with no recognized stored mode opens every card";

const VIEW_PERSIST_MSG: &str = "a chosen mode must survive the app that chose it";

const VIEW_CYCLE_MSG: &str = "the shortcut must reach every mode and come back";

const VIEW_STATE_KEY: StateKey = StateKey {
    name: "ui.view",
    class: StateClass::Persistent,
};

const UNKNOWN_VIEW_MODE: &str = "unknown-view";

const OPUS_SPEC: &str = "anthropic/claude-opus-4-8";

const PLAIN_MODEL_SPEC: &str = "ollama/qwen3";

const MAIN_CONTEXT_SPEC: &str = "test/main-context";

const PLAN_CONTEXT_SPEC: &str = "anthropic/plan-context";

const PLAN_CONTEXT_MODEL_ID: &str = "plan-context";

const PLAN_CONTEXT_WINDOW_LABEL: &str = "128k";

const PLAN_STATUS_MODEL_MISSING: &str = "status bar must show the running Plan model";

const PLAN_STATUS_WINDOW_MISSING: &str = "status bar must show the running Plan context window";

const MODEL_CHURNED: &str = "a toggle must not ask for the model already selected";

const BINDING_OVERRIDDEN: &str = "a bound Plan job must decide what a plan run uses";

const POLICY_IGNORED: &str = "a model the policy refuses must not be asked for";

#[test_case(false; "local")]
#[test_case(true; "remote")]
fn tools_preview_same_model_toggles_are_isolated_and_cached(remote: bool) {
    let mut app = tools_preview_app();
    if remote {
        app.state.plan = PlanState::RemoteDrafting(PlanRef::new(COMMITTED_PLAN_REF).unwrap());
    }
    let plan_before = app.state.plan.clone();
    let mode_before = app.execution_mode.as_ref().unwrap().load_full();
    let applied_before = (app.state.applied_mode, app.state.applied_model.clone());
    let history_before = app.shared_history.as_ref().unwrap().load_full();
    let store = ContextStore::new();
    let mut committed = current_context_snapshot(&app);
    committed.measured = Some(CHAT_CONTEXT_WINDOW);
    store.publisher(ContextKey::Main).publish(committed.clone());
    app.context_store = Some(store.clone());
    assert!(app.queue_and_notify(queued_msg(PREVIEW_QUEUED_TEXT)));
    let queued = app.queue.pending_prompts();
    for (mode, basis) in [
        (Mode::Build, SELECTED_BUILD_TOOLS),
        (Mode::Plan, SELECTED_PLAN_TOOLS),
        (Mode::Build, SELECTED_BUILD_TOOLS),
        (Mode::Plan, SELECTED_PLAN_TOOLS),
    ] {
        app.state.mode = mode;
        app.execute_tools();
        assert_eq!(app.tools_basis, basis);
        let snapshot = app.tools_snapshot.held().unwrap();
        assert_eq!(snapshot.mode, app.agent_mode());
        assert_eq!(
            snapshot.inventory.builtins.tools[0].state,
            ContextBuiltinState::Declared
        );
        assert_eq!(
            snapshot.inventory.builtins.request_tokens(),
            snapshot.usage.system_tools
        );
        assert_eq!(snapshot.measured, None);
        assert_eq!(app.poll_tools_snapshot(), Dirty::NO);
        assert!(Arc::ptr_eq(&snapshot, &app.tools_snapshot.held().unwrap()));
        app.tools_modal.close();
        app.execute_tools();
        assert!(Arc::ptr_eq(&snapshot, &app.tools_snapshot.held().unwrap()));
        assert_eq!(
            store.latest(&ContextKey::Main).unwrap().as_ref(),
            &committed
        );
        assert!(Arc::ptr_eq(
            &mode_before,
            &app.execution_mode.as_ref().unwrap().load_full()
        ));
        assert!(Arc::ptr_eq(
            &history_before,
            &app.shared_history.as_ref().unwrap().load_full()
        ));
        assert_eq!(
            (app.state.applied_mode, app.state.applied_model.clone()),
            applied_before
        );
        assert_eq!(app.state.plan, plan_before);
        assert_eq!(app.queue.pending_prompts(), queued);
        assert_eq!(app.continuation_input().mode, AgentMode::Build);
    }
    if let Some(path) = app.state.plan.path() {
        assert!(!path.exists());
    }
}

#[test_case(Mode::Build, Mode::Plan, false, EXECUTING_BUILD_TOOLS; "running_build")]
#[test_case(Mode::Plan, Mode::Build, false, EXECUTING_PLAN_TOOLS; "running_plan")]
#[test_case(Mode::Build, Mode::Plan, true, EXECUTING_BUILD_TOOLS; "permission_build")]
#[test_case(Mode::Plan, Mode::Build, true, EXECUTING_PLAN_TOOLS; "permission_plan")]
fn tools_preview_active_turn_uses_committed_mode(
    executing: Mode,
    selected: Mode,
    permission: bool,
    basis: &str,
) {
    let mut app = tools_preview_app();
    app.state.mode = executing;
    app.execution_mode
        .as_ref()
        .unwrap()
        .store(Arc::new(app.agent_mode()));
    app.state.applied_mode = executing;
    app.status = Status::Streaming;
    app.run_id = 1;
    let snapshot = app.tools_preview_source.as_ref().unwrap().snapshot(
        &app.state.model,
        &app.state.model,
        &app.state.thinking,
        &app.execution_agent_mode(),
        true,
        &app.state.session.cwd,
    );
    let store = ContextStore::new();
    store.publisher(ContextKey::Main).publish(snapshot);
    app.context_store = Some(store.clone());
    let committed = store.latest(&ContextKey::Main).unwrap();
    app.state.mode = selected;
    if permission {
        app.update(agent_msg(permission_event(
            PREVIEW_PERMISSION_ID,
            PREVIEW_PERMISSION_COMMAND,
        )));
        assert!(app.permission_prompt.is_open());
    }
    app.execute_tools();
    assert_eq!(app.tools_basis, basis);
    assert!(Arc::ptr_eq(&app.tools_snapshot.held().unwrap(), &committed));
    assert!(app.tools_preview_cache.snapshot.is_none());
    app.state.mode = executing;
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert!(!app.tools_basis.contains("pending"));
    assert!(Arc::ptr_eq(&app.tools_snapshot.held().unwrap(), &committed));
    app.state.mode = selected;
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert_eq!(app.tools_basis, basis);
}

#[test]
fn tools_preview_missing_target_stays_readonly_without_allocating() {
    let mut app = tools_preview_app();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::None;
    app.execute_tools();
    let snapshot = app.tools_snapshot.get().unwrap();
    assert_eq!(app.tools_basis, SELECTED_PLAN_TOOLS);
    assert_eq!(snapshot.mode, AgentMode::ReadOnly);
    assert_eq!(
        snapshot.inventory.builtins.tools[0].state,
        ContextBuiltinState::Disabled
    );
    assert_eq!(
        snapshot.inventory.builtins.tools[0].reason,
        Some(PLAN_REQUIRED)
    );
    assert_eq!(app.state.plan, PlanState::None);
    assert_eq!(app.execution_agent_mode(), AgentMode::Build);
}

#[test]
fn tools_preview_refreshes_selection_model_and_policy_source() {
    let mut app = tools_preview_app();
    app.execute_tools();
    app.state.mode = Mode::Plan;
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert_eq!(app.tools_basis, SELECTED_PLAN_TOOLS);
    app.state.model = Model::from_spec("openai/gpt-6-astra").unwrap();
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert_eq!(
        app.tools_snapshot.get().unwrap().model.spec,
        app.state.model.spec()
    );
    assert_eq!(app.poll_tools_snapshot(), Dirty::NO);
    let policy =
        serde_json::from_value(serde_json::json!({"overrides":{"plan":"disabled"}})).unwrap();
    app.tools_preview_source = Some(Arc::new(tools_preview_source(Default::default(), policy)));
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert_eq!(
        app.tools_snapshot.get().unwrap().inventory.builtins.tools[0].state,
        ContextBuiltinState::Disabled
    );
    assert_eq!(app.poll_tools_snapshot(), Dirty::NO);
}

#[test]
fn tools_preview_bound_plan_model_uses_provider_capabilities() {
    let mut app = tools_preview_app();
    app.state.mode = Mode::Plan;
    let selected = app.state.model.spec();
    let applied = app.state.applied_model.clone();
    let execution = app.execution_mode.as_ref().unwrap().load_full();
    let source = Arc::get_mut(app.tools_preview_source.as_mut().unwrap()).unwrap();
    source.registry = Arc::new(ToolRegistry::new());
    native::register(&source.registry, FeatureFlags::default()).unwrap();
    let previous = model_registry::binding(ModelPurpose::Plan);
    model_registry::set_binding_and_persist(
        ModelPurpose::Plan,
        Binding::Exact(PREVIEW_VISION_MODEL.into()),
        &app.storage,
    )
    .unwrap();
    app.execute_tools();
    restore_plan_binding(previous, &app.storage);

    let snapshot = app.tools_snapshot.get().unwrap();
    assert_eq!(snapshot.model.spec, PREVIEW_VISION_MODEL);
    let image = snapshot
        .inventory
        .builtins
        .tools
        .iter()
        .find(|tool| tool.name == VIEW_IMAGE_TOOL_NAME)
        .unwrap();
    assert_ne!(image.state, ContextBuiltinState::Disabled);
    assert!(image.tokens > 0);
    assert_eq!(app.state.model.spec(), selected);
    assert_eq!(app.state.applied_model, applied);
    assert!(Arc::ptr_eq(
        &execution,
        &app.execution_mode.as_ref().unwrap().load_full()
    ));
    assert!(!app.state.plan.path().unwrap().exists());
}

#[test]
fn tools_preview_rejects_same_model_stale_admission_snapshot() {
    let mut app = tools_preview_app();
    let store = ContextStore::new();
    store
        .publisher(ContextKey::Main)
        .publish(current_context_snapshot(&app));
    app.context_store = Some(store.clone());
    app.status = Status::Streaming;
    app.state.mode = Mode::Plan;
    app.execution_mode
        .as_ref()
        .unwrap()
        .store(Arc::new(app.agent_mode()));
    app.execute_tools();
    assert!(app.tools_snapshot.get().is_none());
    assert!(app.main_context_snapshot().is_none());
    store
        .publisher(ContextKey::Main)
        .publish(current_context_snapshot(&app));
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert_eq!(app.tools_snapshot.get().unwrap().mode, app.agent_mode());
}

#[test]
fn toggle_mode_state_machine() {
    let tab = |app: &mut App| app.update(Msg::Key(key(KeyCode::Tab)));

    let mut app = test_app();
    assert_eq!(app.state.mode, Mode::Plan);
    let first_path = app.state.plan.path().unwrap().to_path_buf();
    assert!(first_path.to_str().unwrap().contains("plans"));

    tab(&mut app);
    assert_eq!(app.state.mode, Mode::Build);
    assert!(!app.state.plan.is_ready());

    tab(&mut app);
    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(app.state.plan.path().unwrap(), first_path);

    app.state.plan.mark_ready();
    tab(&mut app);
    assert_eq!(app.state.mode, Mode::Build);
    assert!(app.state.plan.is_ready());
    assert_eq!(app.state.plan.path().unwrap(), first_path);

    app.state.mode = Mode::Build;
    app.status = Status::Streaming;
    app.run_id = 1;
    tab(&mut app);
    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(app.state.plan.path().unwrap(), first_path);
}

#[test]
fn fresh_session_uses_local_plan_until_matching_tool_completion() {
    const PLAN_NOT_LOCAL: &str = "a fresh plan must be allocated under local persistent storage";
    const PLAN_NOT_FORWARDED: &str = "the agent plan path must be the one handed to the agent";
    const PLAN_NOT_COMPLETED: &str = "a successful write to the plan path must complete the plan";

    let (_temp, storage, _writer, mut app) = tempdir_app();
    let plan_path = app
        .state
        .plan
        .path()
        .expect("fresh plan path")
        .to_path_buf();

    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(
        app.state.plan,
        PlanState::Drafting(plan_path.clone()),
        "{PLAN_NOT_LOCAL}"
    );
    assert!(
        plan_path.starts_with(storage.persistent_path()),
        "{PLAN_NOT_LOCAL}"
    );
    assert!(!plan_path.exists());
    assert!(
        matches!(app.agent_mode(), AgentMode::Plan(ref path) if path == &plan_path),
        "{PLAN_NOT_FORWARDED}"
    );

    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "plan-write".into(),
        tool: "file_write".into(),
        output: ToolOutput::Plain("wrote plan".into()),
        is_error: false,
        annotation: None,
        written_path: None,
        written_paths: vec![plan_path.to_string_lossy().into_owned()],
        remote_written_paths: false,
        output_ref: None,
        output_limits: None,
        model_suffix: None,
        model_output: None,
        model_output_from_ref: false,
        documents: Vec::new(),
        accounting: ToolAccounting::default(),
    }))));

    assert_eq!(
        app.state.plan,
        PlanState::Ready(plan_path),
        "{PLAN_NOT_COMPLETED}"
    );
    assert!(app.plan_form.is_visible(), "{PLAN_NOT_COMPLETED}");
}

#[test]
fn the_model_chord_opens_the_model_picker() {
    let mut app = test_app();

    let actions = press_chord(&mut app, chord::MODEL_PICKER);

    assert!(app.model_picker.is_open());
    assert!(matches!(&actions[..], [Action::RefreshModels]));
}

const FAVORITE_REACHES_AGENT: &str =
    "a toggled favorite must reach the list the agent reads on its next turn";

#[test]
fn a_toggled_favorite_is_saved_and_reaches_the_picker() {
    let (_tmp, dir, _writer, mut app) = tempdir_app();

    let actions =
        app.handle_model_picker_action(ModelPickerAction::ToggleFavorite(FIRST_FAVORITE.into()));
    prefs::flushed().recv().unwrap();

    assert!(actions.is_empty());
    assert_eq!(app.model_picker.favorites(), [FIRST_FAVORITE]);
    assert_eq!(
        caudra_storage::model::read_favorites(&dir),
        [FIRST_FAVORITE]
    );
    assert_eq!(
        model_registry::favorites(),
        [FIRST_FAVORITE],
        "{FAVORITE_REACHES_AGENT}"
    );

    app.handle_model_picker_action(ModelPickerAction::ToggleFavorite(FIRST_FAVORITE.into()));
    prefs::flushed().recv().unwrap();
    assert!(app.model_picker.favorites().is_empty());
    assert!(caudra_storage::model::read_favorites(&dir).is_empty());
    assert!(
        model_registry::favorites().is_empty(),
        "{FAVORITE_REACHES_AGENT}"
    );
}

#[test]
fn a_favorite_the_policy_excludes_is_saved_but_never_offered() {
    let (_tmp, dir, _writer, mut app) = tempdir_app();
    app.model_policy = Arc::new(ModelPolicy::new(&[], &[FIRST_FAVORITE.to_string()]).unwrap());

    for spec in [FIRST_FAVORITE, SECOND_FAVORITE] {
        app.handle_model_picker_action(ModelPickerAction::ToggleFavorite(spec.into()));
    }
    prefs::flushed().recv().unwrap();

    assert_eq!(
        caudra_storage::model::read_favorites(&dir),
        [SECOND_FAVORITE, FIRST_FAVORITE]
    );
    assert_eq!(app.model_picker.favorites(), [SECOND_FAVORITE]);
    assert_eq!(
        asked_for(&app.execute_command(cmd("/model next"), 0)),
        Some(SECOND_FAVORITE)
    );
}

#[test]
fn the_model_chord_reaches_through_a_visible_plan_form() {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.plan_form.toggle();

    let actions = press_chord(&mut app, chord::MODEL_PICKER);

    assert!(app.model_picker.is_open());
    assert!(matches!(&actions[..], [Action::RefreshModels]));
}

#[test_case(ToolOutput::Plain("wrote 100 bytes to /tmp/plans/test.md".into()), Some("/tmp/plans/test.md".into()), true  ; "write_matching")]
#[test_case(ToolOutput::Diff { path: "/tmp/plans/test.md".into(), before: String::new(), after: String::new(), summary: String::new() }, None, true  ; "edit_matching")]
#[test_case(ToolOutput::Plain("wrote 100 bytes to /tmp/other.rs".into()), Some("/tmp/other.rs".into()), false ; "write_non_matching")]
fn tool_done_transitions_plan_to_ready(
    output: ToolOutput,
    written_path: Option<String>,
    expect_ready: bool,
) {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Drafting(PathBuf::from("/tmp/plans/test.md"));
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "t1".into(),
        tool: "write".into(),
        output,
        is_error: false,
        annotation: None,
        written_path,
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

    assert_eq!(app.state.plan.is_ready(), expect_ready);
}

#[test]
fn tool_done_completes_only_the_matching_remote_plan() {
    let expected =
        caudra_workspace::PlanRef::new(format!("plan-{}", "a".repeat(32))).expect("plan ref");
    let other =
        caudra_workspace::PlanRef::new(format!("plan-{}", "b".repeat(32))).expect("plan ref");
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::RemoteDrafting(expected.clone());
    app.state.applied_mode = Mode::Plan;
    app.status = Status::Streaming;
    app.run_id = 1;

    let event = |reference: &caudra_workspace::PlanRef| {
        agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            id: reference.as_str().into(),
            tool: plan::NAME.into(),
            output: ToolOutput::Plain("wrote plan".into()),
            is_error: false,
            annotation: Some(
                PlanWriteResult::new(
                    PlanTarget::Remote(reference.clone()),
                    HANDOFF_PLAN_CONTENT.into(),
                )
                .annotation()
                .unwrap(),
            ),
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
        })))
    };

    app.update(event(&other));
    assert_eq!(app.state.plan, PlanState::RemoteDrafting(expected.clone()));
    app.update(event(&expected));
    assert_eq!(app.state.plan, PlanState::RemoteReady(expected));
}

#[test]
fn shell_paste_expands_before_execution() {
    let mut app = test_app();
    app.update(Msg::Paste("! printf test\na\nb".into()));
    assert!(app.is_bash_input());

    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(!app.input_box.has_pastes());
    assert_eq!(app.input_box.buffer.display_text(), "! printf test\na\nb ");

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(matches!(actions.as_slice(), [Action::ShellCommand { .. }]));
}

#[test]
fn a_queued_prompt_keeps_its_pictures_when_the_agent_picks_it_up() {
    const QUEUED_PROMPT: &str = "look at this";
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    let image = ImageSource::new(ImageMediaType::Png, Arc::from("aW1hZ2U="));

    app.update(agent_msg_with_run_id(
        AgentEvent::QueueItemConsumed {
            id: caudra_agent::QueueItemId::new(),
            message_id: None,
            text: QUEUED_PROMPT.into(),
            images: vec![image.clone()],
            replaced: false,
        },
        app.run_id,
    ));

    let chat = app.main_chat();
    let bubble = chat
        .message_at(chat.message_count() - 1)
        .expect("queued bubble missing");
    assert_eq!(bubble.text, format_with_images(QUEUED_PROMPT, 1));
    assert_eq!(&*bubble.images, [image]);
}

#[test]
fn reset_session_assigns_new_plan_path_in_plan_mode() {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Drafting(PathBuf::from("old-plan.md"));
    app.reset_session();
    assert_eq!(app.state.mode, Mode::Plan);
    assert!(app.state.plan.path().is_some());
    assert_ne!(app.state.plan.path(), Some(Path::new("old-plan.md")));
}

#[test]
fn load_session_clears_plan() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    crate::push_history_message(app.state.session_mut(), Message::user("test".into()));
    app.state.session_mut().meta.mode = Some(StoredMode::Build);
    app.state.session_mut().save(&app.storage).unwrap();
    let id = app.state.session.id;
    app.state.mode = Mode::Build;
    app.state.plan = PlanState::Ready(PathBuf::from("old-plan.md"));
    app.load_session(id);
    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(app.state.plan.path(), None);
}

#[test]
fn active_context_snapshot_rejects_stale_main_model() {
    let mut app = test_app();
    let mut snapshot = current_context_snapshot(&app);
    snapshot.model.spec = MAIN_CONTEXT_SPEC.into();
    let store = ContextStore::new();
    store.publisher(ContextKey::Main).publish(snapshot);
    app.context_store = Some(store);

    assert!(app.active_context_snapshot().is_none());
}

#[test]
fn active_context_snapshot_accepts_the_running_plan_model() {
    let mut app = test_app();
    let mut model = test_model();
    model.id = PLAN_CONTEXT_MODEL_ID.into();
    model.context_window = CHAT_CONTEXT_WINDOW;
    let provider = caudra_providers::provider::from_model_fallback(
        &mut model,
        caudra_providers::Timeouts::default(),
    );
    app.effective_model_slot = Some(Arc::new(ArcSwap::from_pointee(crate::agent::ModelSlot {
        model,
        provider: Arc::from(provider),
        home: None,
    })));
    app.status = Status::Streaming;
    let store = ContextStore::new();
    let mut snapshot = context_snapshot(PLAN_CONTEXT_SPEC, CHAT_CONTEXT_WINDOW);
    snapshot.mode = app.execution_agent_mode();
    store.publisher(ContextKey::Main).publish(snapshot);
    app.context_store = Some(store);

    let snapshot = app.active_context_snapshot().unwrap();
    assert_ne!(app.state.model.spec(), PLAN_CONTEXT_SPEC);
    assert_eq!(snapshot.model.spec, PLAN_CONTEXT_SPEC);
    assert_eq!(snapshot.window.tokens, CHAT_CONTEXT_WINDOW);
    let screen = rendered_wide(&mut app, 160);
    assert!(
        screen.contains(PLAN_CONTEXT_SPEC),
        "{PLAN_STATUS_MODEL_MISSING}"
    );
    assert!(
        screen.contains(PLAN_CONTEXT_WINDOW_LABEL),
        "{PLAN_STATUS_WINDOW_MISSING}"
    );
}

#[test]
fn idle_plan_status_uses_the_last_validated_effective_snapshot() {
    let mut app = test_app();
    let previous = model_registry::binding(ModelPurpose::Plan);
    model_registry::set_binding_and_persist(
        ModelPurpose::Plan,
        Binding::Exact(PLAN_CONTEXT_SPEC.into()),
        &app.storage,
    )
    .unwrap();
    let mut model = test_model();
    model.id = PLAN_CONTEXT_MODEL_ID.into();
    model.context_window = CHAT_CONTEXT_WINDOW;
    let provider = caudra_providers::provider::from_model_fallback(
        &mut model,
        caudra_providers::Timeouts::default(),
    );
    app.effective_model_slot = Some(Arc::new(ArcSwap::from_pointee(crate::agent::ModelSlot {
        model,
        provider: Arc::from(provider),
        home: None,
    })));
    app.state.mode = Mode::Plan;
    app.state.applied_mode = Mode::Plan;
    let store = ContextStore::new();
    let mut snapshot = context_snapshot(PLAN_CONTEXT_SPEC, CHAT_CONTEXT_WINDOW);
    snapshot.mode = app.execution_agent_mode();
    store.publisher(ContextKey::Main).publish(snapshot);
    app.context_store = Some(store);

    let snapshot = app.active_context_snapshot();
    let screen = rendered_wide(&mut app, 160);
    match previous {
        Some(binding) => {
            model_registry::set_binding_and_persist(ModelPurpose::Plan, binding, &app.storage)
        }
        None => model_registry::clear_binding_and_persist(ModelPurpose::Plan, &app.storage),
    }
    .unwrap();

    assert_eq!(
        snapshot
            .as_ref()
            .map(|snapshot| snapshot.model.spec.as_str()),
        Some(PLAN_CONTEXT_SPEC)
    );
    assert!(
        screen.contains(PLAN_CONTEXT_SPEC),
        "{PLAN_STATUS_MODEL_MISSING}"
    );
    assert!(
        screen.contains(PLAN_CONTEXT_WINDOW_LABEL),
        "{PLAN_STATUS_WINDOW_MISSING}"
    );
}

#[test]
fn goal_panel_adjusts_the_session_continuation_limit() {
    let mut app = test_app();
    let initial = app.state.goal.continuation_limit();
    open_goal_panel(&mut app);

    app.update(Msg::Key(key(KeyCode::Right)));

    assert_eq!(app.state.goal.continuation_limit(), initial + 1);
}

const FOREIGN_GOAL_UNSHOWN: &str = "a goal another controller sets shows once in the tab";

#[test_case(false; "idle")]
#[test_case(true; "busy")]
fn a_goal_another_controller_sets_shows_once(busy: bool) {
    let mut app = test_app();
    if busy {
        app.state.goal.set_pending_kickoff(GOAL_CONDITION).unwrap();
    } else {
        app.state.goal.set(GOAL_CONDITION).unwrap();
    }

    app.update(goal_announced(Some(GOAL_CONDITION)));

    assert_eq!(
        (app.status_bar.flash_text(), kickoff_notices(&app)),
        (Some(queue::GOAL_SET), usize::from(busy)),
        "{FOREIGN_GOAL_UNSHOWN}"
    );
}

#[test_case(None ; "missing")]
#[test_case(Some(UNKNOWN_VIEW_MODE) ; "unknown")]
fn an_unrecognized_view_defaults_to_expanded(stored: Option<&str>) {
    let tmp = private_tempdir();
    let dir = StateDir::from_path(tmp.path().to_path_buf());
    if let Some(mode) = stored {
        stored_state::set(&dir, SCOPE_GLOBAL, VIEW_STATE_KEY, &mode).unwrap();
    }

    let app = build_app(dir.clone(), Arc::new(test_writer(dir)));

    assert_eq!(app.view, ViewMode::Expanded, "{VIEW_DEFAULT_MSG}");
}

#[test]
fn the_view_shortcut_cycles_every_mode() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    assert_eq!(app.view, ViewMode::Expanded, "{VIEW_DEFAULT_MSG}");

    let mut seen = Vec::new();
    for _ in 0..3 {
        press_chord(&mut app, chord::VIEW_TOGGLE);
        seen.push(app.view);
    }

    assert_eq!(
        seen,
        vec![ViewMode::Auto, ViewMode::Compact, ViewMode::Expanded],
        "{VIEW_CYCLE_MSG}"
    );
}

/// The mode is a reading preference, not a per-session one, so it is picked
/// once and then stays picked. Its own state dir, because the shared one
/// would carry the choice into every other app built on this thread.
#[test_case(1, ViewMode::Auto ; "auto")]
#[test_case(2, ViewMode::Compact ; "compact")]
#[test_case(3, ViewMode::Expanded ; "expanded")]
fn a_view_mode_outlives_the_app_that_chose_it(toggles: usize, expected: ViewMode) {
    let tmp = TempDir::new().expect("state dir");
    let dir = StateDir::from_path(tmp.path().to_path_buf());

    let mut app = build_app(dir.clone(), Arc::new(test_writer(dir.clone())));
    assert_eq!(app.view, ViewMode::Expanded, "{VIEW_DEFAULT_MSG}");
    for _ in 0..toggles {
        app.run_builtin(BuiltinAction::ViewToggle);
    }

    let restarted = build_app(dir.clone(), Arc::new(test_writer(dir)));
    assert_eq!(restarted.view, expected, "{VIEW_PERSIST_MSG}");
}

#[test]
fn an_idle_goal_starts_at_once() {
    let mut app = test_app();

    let actions = app
        .run_cmdline(&format!("/goal {GOAL_CONDITION}"), 0)
        .unwrap();

    assert!(actions.iter().any(
        |action| matches!(action, Action::SendMessage(input) if input.message == GOAL_CONDITION)
    ));
    assert!(!app.state.goal.kickoff_pending());
    assert!(app.queue.is_empty());
}

#[test]
fn goal_command_sets_condition_and_starts_work() {
    let mut app = test_app();
    let actions = app.run_cmdline("/goal all focused tests pass", 0).unwrap();

    assert_eq!(
        app.state.goal.snapshot().unwrap().condition.as_ref(),
        "all focused tests pass"
    );
    assert_eq!(app.status_bar.flash_text(), Some(queue::GOAL_SET));
    assert!(actions.iter().any(|action| matches!(
        action,
        Action::SendMessage(input) if input.message == "all focused tests pass"
    )));
}

#[test_case("clear")]
#[test_case("STOP")]
#[test_case("off")]
#[test_case("reset")]
#[test_case("none")]
#[test_case("cancel")]
fn goal_clear_aliases_leave_no_active_goal(alias: &str) {
    let mut app = test_app();
    app.state.goal.set("ship it").unwrap();

    let actions = app.run_cmdline(&format!("/goal {alias}"), 0).unwrap();

    assert!(actions.is_empty());
    assert!(app.state.goal.snapshot().is_none());
    assert_eq!(app.status_bar.flash_text(), Some("Goal cleared: ship it"));
}

#[test]
fn goal_clear_subcommand_stops_active_goal() {
    let mut app = test_app();
    app.state.goal.set("ship it").unwrap();

    let actions = app.run_cmdline("/goal clear", 0).unwrap();

    assert!(actions.is_empty());
    assert!(app.state.goal.snapshot().is_none());
    assert_eq!(app.status_bar.flash_text(), Some("Goal cleared: ship it"));
}

#[test]
fn goal_without_arguments_opens_status_modal() {
    let mut app = test_app();
    assert!(!app.goal_panel.is_open());
    assert!(app.run_cmdline("/goal", 0).unwrap().is_empty());
    assert!(app.goal_panel.is_open());
}

#[test]
fn goal_loop_cap_notice_separates_run_continuations_from_total_evaluations() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::GoalLoopCap {
        evaluations: 23,
        continuations: 16,
        limit: 16,
        autopilot_owned: false,
    }));

    assert_eq!(
        app.main_chat().last_message_role(),
        Some(&DisplayRole::Notice)
    );
    assert_eq!(
        app.main_chat().last_message_text(),
        "Goal remains active after 16 automatic continuations in this run (23 total evaluations); the session limit is 16. Send another message to resume."
    );
}

#[test_case("/goal model"; "subcommand")]
#[test_case("/goal MODEL"; "ignoring_case")]
fn goal_model_opens_dedicated_picker_without_starting_goal(command: &str) {
    let mut app = test_app();

    let actions = app.run_cmdline(command, 0).unwrap();

    assert!(app.model_picker.is_open());
    assert!(app.state.goal.snapshot().is_none());
    assert!(matches!(&actions[..], [Action::RefreshModels]));
}

#[test]
fn a_deferred_goal_owes_its_checkin() {
    let mut app = test_app();
    app.state.goal.set("background result reviewed").unwrap();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::GoalDeferred {
        active_background_tasks: 1,
    }));
    app.update(done_event());

    assert!(app.goal_checkin_due());
}

fn click_goal_footer(app: &mut App, command: &'static str) -> Vec<Action> {
    let _ = rendered(app);
    let hit = app
        .goal_panel
        .footer_hit(FooterCommand::Panel(PanelCommand::Run(command)));
    assert!(!hit.is_empty(), "command={command}");
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.x,
        hit.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.x,
        hit.y,
    ))
}

/// The picker is drawn under the goal modal and outranks it in `dismiss_at`, so
/// a footer click that left the modal standing would hide the very thing it
/// opened.
#[test]
fn goal_footer_click_opens_the_model_picker() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    open_goal_panel(&mut app);

    let actions = click_goal_footer(&mut app, GOAL_MODEL);

    assert!(app.model_picker.is_open());
    assert!(!app.goal_panel.is_open());
    assert!(matches!(&actions[..], [Action::RefreshModels]));
}

#[test]
fn goal_footer_click_clears_the_goal() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    open_goal_panel(&mut app);

    let actions = click_goal_footer(&mut app, GOAL_CLEAR);

    assert!(actions.is_empty());
    assert!(app.state.goal.snapshot().is_none());
    assert!(!app.goal_panel.is_open());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(format!("Goal cleared: {GOAL_CONDITION}").as_str())
    );
}

#[test]
fn user_revert_restores_display_text_and_images_as_draft() {
    let mut app = test_app();
    let image = ImageSource::new(ImageMediaType::Png, Arc::from("dGVzdA=="));
    let items = crate::history_items(&[Message::user_display_with_images(
        "expanded prompt".into(),
        "typed prompt".into(),
        vec![image.clone()],
    )]);
    let user_id = items[0].id;
    app.state.session_mut().replace_messages(items);

    app.revert_to(user_id, RestoreMode::Conversation);
    app.restored_actions();
    let submission = app.input_box.submit().unwrap();

    assert_eq!(submission.text, "typed prompt");
    assert_eq!(submission.images, [image]);
}

#[test]
fn top_modal_blocks_stale_plan_row_clicks() {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.plan_form.on_plan_ready();
    let _ = rendered(&mut app);
    let row = app.plan_form.row_area(2).unwrap();
    app.help_modal.toggle();
    let _ = rendered(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        row.x,
        row.y,
    ));
    let actions = app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        row.x,
        row.y,
    ));

    assert!(actions.is_empty());
    assert!(app.plan_form.is_visible());
    assert_eq!(app.state.mode, Mode::Plan);
}

#[test]
fn picker_overlay_blocks_plan_row_clicks() {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.plan_form.on_plan_ready();
    let _ = rendered(&mut app);
    let row = app.plan_form.row_area(2).unwrap();
    app.model_picker
        .open(&app.state.model, &app.model_policy, None);
    let _ = rendered(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        row.x,
        row.y,
    ));
    let actions = app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        row.x,
        row.y,
    ));

    assert!(actions.is_empty());
    assert!(app.plan_form.is_visible());
    assert_eq!(app.state.mode, Mode::Plan);
}

#[test]
fn a_press_leaves_the_plan_form_standing() {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.plan_form.on_plan_ready();
    let _ = rendered(&mut app);

    let (column, row) = OUTSIDE_MODAL;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.plan_form.is_visible(), "{FORM_STANDING}");
}

// --- Plan form integration tests ---

fn implement_msg(app: &App, remote: bool, parallel: bool) -> String {
    let header = if remote {
        format!("{} {}.", plan::IMPLEMENT_VERB, plan::SESSION_PLAN_LABEL)
    } else {
        let path = Path::new(&app.state.session.cwd).join(HANDOFF_PLAN_FILE);
        format!("{} from `{}`.", plan::IMPLEMENT_PLAN_PREFIX, path.display())
    };
    let hint = if parallel {
        format!(" {IMPLEMENT_PARALLEL_HINT}")
    } else {
        String::new()
    };
    format!("{header}{hint}\n\n{HANDOFF_PLAN_CONTENT}")
}

#[test_case(Mode::Plan,  true  ; "plan_mode_tooldone_opens_form")]
#[test_case(Mode::Build, false ; "build_mode_tooldone_no_form")]
fn tool_done_write_opens_plan_form(mode: Mode, expect_form: bool) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.state.mode = mode;
    app.state.applied_mode = mode;
    app.state.plan = PlanState::Drafting(PathBuf::from("/tmp/plans/test.md"));
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "t1".into(),
        tool: "write".into(),
        output: ToolOutput::Plain("wrote 42 bytes to /tmp/plans/test.md".into()),
        is_error: false,
        annotation: None,
        written_path: Some("/tmp/plans/test.md".into()),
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
    assert_eq!(app.plan_form.is_visible(), expect_form);
    if expect_form {
        assert!(app.state.plan.is_ready());
    }
}

#[test]
fn done_event_does_not_open_plan_form() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(PathBuf::from("test-plan.md"));
    app.update(done_event());
    assert!(!app.plan_form.is_visible());
}

#[test]
fn re_edit_keeps_plan_form_visible() {
    let mut app = plan_app();
    assert!(app.state.plan.is_ready());
    assert!(app.plan_form.is_visible());

    // Agent edits the plan again (second write to same path) — idempotent, stays Ready
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "t2".into(),
        tool: "write".into(),
        output: ToolOutput::Plain("wrote 50 bytes to test-plan.md".into()),
        is_error: false,
        annotation: None,
        written_path: Some("test-plan.md".into()),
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
    assert!(matches!(app.state.plan, PlanState::Ready(_)));
    assert!(app.plan_form.is_visible());
}

#[test_case(1, Mode::Build, true,  true  ; "clear_and_implement")]
#[test_case(2, Mode::Build, false, true  ; "implement_keeps_context")]
fn plan_form_menu_options(
    downs: usize,
    expected_mode: Mode,
    has_new_session: bool,
    has_send_message: bool,
) {
    let mut app = plan_app();
    assert!(app.plan_form.is_visible());

    for _ in 0..downs {
        app.update(Msg::Key(key(KeyCode::Down)));
    }
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    if has_new_session {
        assert!(app.plan_form.is_visible());
        assert_eq!(app.state.mode, Mode::Plan);
        assert!(app.state.plan.is_ready());
        assert!(
            matches!(&actions[..], [Action::ClearAndImplement(handoff)] if handoff.input.message == implement_msg(&app, false, false))
        );
        return;
    }
    assert!(!app.plan_form.is_visible());
    assert_eq!(app.state.mode, expected_mode);
    assert_eq!(
        app.state.plan,
        PlanState::Drafting(PathBuf::from(HANDOFF_PLAN_FILE))
    );
    assert_eq!(
        actions
            .iter()
            .any(|a| matches!(a, Action::RequestNewSession)),
        has_new_session
    );
    let expected_msg = implement_msg(&app, false, PlanForm::new().parallel());
    assert_eq!(
        actions
            .iter()
            .any(|a| matches!(a, Action::SendMessage(i) if i.message == expected_msg)),
        has_send_message
    );
}

#[test]
fn plan_form_implement_toggled_parallel() {
    let mut app = plan_app();
    app.update(Msg::Key(key(KeyCode::Char(' '))));
    app.update(Msg::Key(key(KeyCode::Down)));
    app.update(Msg::Key(key(KeyCode::Down)));
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    let expected_msg = implement_msg(&app, false, !PlanForm::new().parallel());
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::SendMessage(i) if i.message == expected_msg))
    );
}

#[test_case(false, false ; "local")]
#[test_case(false, true ; "local_parallel")]
#[test_case(true, false ; "remote")]
#[test_case(true, true ; "remote_parallel")]
fn implement_message_names_the_plan_and_never_a_revision(remote: bool, parallel: bool) {
    let mut app = if remote {
        remote_plan_app()
    } else {
        plan_app()
    };
    if parallel {
        app.update(Msg::Key(key(KeyCode::Char(' '))));
    }
    let expected = implement_msg(&app, remote, parallel);
    let actions = app.implement_plan(false);
    let message = actions
        .iter()
        .find_map(|action| match action {
            Action::SendMessage(input) => Some(&input.message),
            _ => None,
        })
        .unwrap();
    assert_eq!(*message, expected);
    assert!(!message.contains(IMPLEMENT_REVISION));
}

#[test_case(false ; "implement")]
#[test_case(true ; "clear_and_implement")]
fn plan_handoff_captures_content_before_consumption(clear: bool) {
    let mut app = plan_app();
    let expected = implement_msg(&app, false, false);
    let actions = app.implement_plan(clear);
    let path = Path::new(&app.state.session.cwd).join(HANDOFF_PLAN_FILE);
    PlanFile::new(path.clone())
        .unwrap()
        .write(HANDOFF_PLAN_CHANGED)
        .unwrap();
    let actions = if clear {
        let Action::ClearAndImplement(handoff) = actions.into_iter().next().unwrap() else {
            panic!("expected captured plan handoff");
        };
        assert!(app.plan_form.is_visible());
        assert!(app.state.plan.is_ready());
        app.reset_session_for_plan().unwrap();
        app.adopt_plan(&handoff);
        app.finish_plan_handoff(*handoff)
    } else {
        actions
    };
    let input = actions
        .iter()
        .find_map(|action| match action {
            Action::SendMessage(input) => Some(input),
            _ => None,
        })
        .unwrap();
    assert_eq!(input.message, expected);
    assert_eq!(input.mode, AgentMode::Build);
    let plan = PlanState::Drafting(if clear {
        path
    } else {
        PathBuf::from(HANDOFF_PLAN_FILE)
    });
    assert_eq!(input.plan, plan.target());
    assert_eq!(app.state.plan, plan);
}

/// Implement leaves the session bound to its plan, drafting again, so a
/// return to Plan revises the same document rather than starting another.
#[test_case(false; "local")]
#[test_case(true; "remote")]
fn implement_keeps_the_session_plan_for_a_return_to_plan(remote: bool) {
    let mut app = if remote {
        remote_plan_app()
    } else {
        plan_app()
    };
    let planning = app.agent_mode();
    let bound = app.state.plan.target();

    let actions = app.implement_plan(false);

    assert_eq!(sent_input(&actions).plan, bound);
    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(app.state.plan.target(), bound);
    assert!(!app.state.plan.is_ready());
    app.checkpoint();
    assert!(app.state.session.meta.plan_target.is_some());
    assert!(!app.state.session.meta.plan_written);

    app.toggle_mode();

    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(app.agent_mode(), planning);
    assert_eq!(app.state.plan.target(), bound);
}

#[test_case(true, false; "reservation")]
#[test_case(false, false; "retirement")]
#[test_case(false, true; "admission")]
fn failed_clear_plan_transaction_preserves_source(reservation: bool, admission: bool) {
    let mut app = plan_app();
    app.status = Status::Idle;
    let plan = app.state.plan.clone();
    let session = app.state.session.id;
    let run = app.run_id;
    let messages = app.main_chat().message_count();
    let actions = app.implement_plan(true);
    assert!(matches!(&actions[..], [Action::ClearAndImplement(_)]));
    assert_eq!(app.run_id, run);
    assert_eq!(app.status, Status::Idle);
    let tmp = private_tempdir();
    let blocked = tmp.path().join("not-a-directory");
    fs::write(&blocked, b"blocked").unwrap();
    if reservation {
        app.storage = StateDir::from_path(blocked);
    } else {
        app.storage_writer = Arc::new(test_writer(StateDir::from_path(blocked)));
    }
    if admission {
        app.conversation_permissions = permission_editor::ConversationPermissions::Pending;
    }
    let error = app.reset_session_for_plan().err().unwrap();
    if reservation {
        assert!(error.starts_with("Failed to reserve new session:"));
    } else if !admission {
        assert!(error.starts_with("Failed to retire current session:"));
    }
    assert_eq!(app.state.session.id, session);
    assert_eq!(app.state.plan, plan);
    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(app.run_id, run);
    assert_eq!(app.status, Status::Idle);
    assert_eq!(app.main_chat().message_count(), messages);
    assert!(app.plan_form.is_visible());
}

#[test_case(false, None ; "implement_missing")]
#[test_case(true, None ; "clear_missing")]
#[test_case(false, Some("") ; "implement_empty")]
#[test_case(true, Some(" \n") ; "clear_blank")]
fn failed_plan_capture_preserves_state(clear: bool, content: Option<&str>) {
    let mut app = plan_app();
    let path = Path::new(&app.state.session.cwd).join(HANDOFF_PLAN_FILE);
    match content {
        Some(content) => {
            PlanFile::new(path).unwrap().write(content).unwrap();
        }
        None => fs::remove_file(path).unwrap(),
    }
    let plan = app.state.plan.clone();
    let session = app.state.session.id;
    let messages = app.main_chat().message_count();
    let run = app.run_id;
    let actions = app.implement_plan(clear);
    assert!(actions.is_empty());
    assert_eq!(app.state.plan, plan);
    assert_eq!(app.state.session.id, session);
    assert_eq!(app.state.mode, Mode::Plan);
    assert_eq!(app.run_id, run);
    assert_eq!(app.main_chat().message_count(), messages);
    assert!(app.plan_form.is_visible());
    assert!(
        app.status_bar
            .flash_text()
            .unwrap()
            .starts_with(IMPLEMENT_CAPTURE_FAILED)
    );
}

#[test]
fn a_child_plan_write_cannot_complete_the_main_plan() {
    let mut app = plan_app();
    app.state.plan.mark_drafting();
    app.plan_form.on_plan_drafting();
    let messages = app.main_chat().message_count();
    let mut done = ToolDoneEvent::error("child-plan".into(), HANDOFF_PLAN_CONTENT);
    done.is_error = false;
    done.written_path = Some(HANDOFF_PLAN_FILE.into());
    app.update(subagent_msg(
        AgentEvent::ToolDone(Box::new(done)),
        "child",
        None,
    ));
    assert!(!app.state.plan.is_ready());
    assert!(!app.plan_form.is_visible());
    assert_eq!(app.main_chat().message_count(), messages);
    assert!(!app.chats[1].last_message_is_plan());
}

#[test_case(Mode::Build, Mode::Plan, false, false, false, true ; "selected_build_executing_plan")]
#[test_case(Mode::Plan, Mode::Build, false, false, false, false ; "selected_plan_executing_build")]
#[test_case(Mode::Plan, Mode::Plan, true, false, false, false ; "old_target")]
#[test_case(Mode::Plan, Mode::Plan, false, true, false, false ; "child")]
#[test_case(Mode::Plan, Mode::Plan, false, false, true, false ; "failed")]
fn native_plan_completion_uses_committed_authority(
    selected: Mode,
    execution: Mode,
    stale: bool,
    child: bool,
    error: bool,
    expected: bool,
) {
    for remote in [false, true] {
        let mut app = test_app();
        app.state.mode = selected;
        app.state.plan = if remote {
            PlanState::RemoteDrafting(PlanRef::new(COMMITTED_PLAN_REF).unwrap())
        } else {
            PlanState::Drafting(COMMITTED_PLAN_PATH.into())
        };
        app.execution_mode = Some(Arc::new(ArcSwap::from_pointee(
            app.agent_mode_for(execution),
        )));
        app.status = Status::Streaming;
        app.run_id = 1;
        let target = if remote {
            PlanTarget::Remote(
                PlanRef::new(if stale {
                    STALE_PLAN_REF
                } else {
                    COMMITTED_PLAN_REF
                })
                .unwrap(),
            )
        } else {
            PlanTarget::Local(
                if stale {
                    STALE_PLAN_PATH
                } else {
                    COMMITTED_PLAN_PATH
                }
                .into(),
            )
        };
        let written = PlanWriteResult::new(target, HANDOFF_PLAN_CONTENT.into());
        let mut done = ToolDoneEvent::error(COMMITTED_PLAN_CALL.into(), HANDOFF_PLAN_CONTENT);
        done.tool = plan::NAME.into();
        done.is_error = error;
        done.output = ToolOutput::Markdown(HANDOFF_PLAN_CONTENT.into());
        done.annotation = Some(written.annotation().unwrap());
        let event = AgentEvent::ToolDone(Box::new(done));
        app.update(if child {
            subagent_msg(event, "child", None)
        } else {
            agent_msg(event)
        });
        assert_eq!(app.state.plan.is_ready(), expected);
        assert_eq!(app.plan_form.is_visible(), expected);
        assert_eq!(app.main_chat().last_message_is_plan(), expected);
        if expected {
            assert_eq!(app.main_chat().last_message_text(), HANDOFF_PLAN_CONTENT);
            let stored = &app.state.session.tool_outputs()[COMMITTED_PLAN_CALL];
            let restored: ToolOutput =
                serde_json::from_str(&serde_json::to_string(stored).unwrap()).unwrap();
            assert_eq!(restored.plan_write_result(), Some(written.clone()));
            let messages = app.main_chat().message_count();
            let mut duplicate =
                ToolDoneEvent::error(COMMITTED_PLAN_CALL.into(), HANDOFF_PLAN_CHANGED);
            duplicate.tool = plan::NAME.into();
            app.update(agent_msg(AgentEvent::ToolDone(Box::new(duplicate))));
            assert_eq!(app.main_chat().message_count(), messages);
            assert_eq!(
                app.state.session.tool_outputs()[COMMITTED_PLAN_CALL].plan_write_result(),
                Some(written)
            );
        }
        if child {
            assert!(!app.chats[1].last_message_is_plan());
        }
    }
}

#[test_case(Mode::Build, Mode::Plan, true ; "pending_build")]
#[test_case(Mode::Plan, Mode::Build, false ; "pending_plan")]
fn plan_handoff_uses_execution_not_selection(selected: Mode, execution: Mode, expected: bool) {
    let mut app = plan_app();
    app.state.mode = selected;
    app.execution_mode = Some(Arc::new(ArcSwap::from_pointee(
        app.agent_mode_for(execution),
    )));
    let plan = app.state.plan.clone();
    let actions = app.implement_plan(false);
    assert_eq!(!actions.is_empty(), expected);
    if !expected {
        assert_eq!(app.state.plan, plan);
        assert!(app.plan_form.is_visible());
    }
}

#[test_case(false, false, false, false, true; "local")]
#[test_case(true, false, false, false, true; "remote")]
#[test_case(true, true, false, false, false; "subagent")]
#[test_case(false, false, true, false, false; "error")]
#[test_case(false, false, false, true, false; "stale_target")]
fn batch_plan_completion_checks_authority(
    remote: bool,
    child: bool,
    error: bool,
    stale: bool,
    expected: bool,
) {
    let mut app = streaming_app();
    app.state.mode = Mode::Plan;
    app.state.applied_mode = Mode::Plan;
    app.state.plan = if remote {
        PlanState::RemoteDrafting(PlanRef::new(COMMITTED_PLAN_REF).unwrap())
    } else {
        PlanState::Drafting(COMMITTED_PLAN_PATH.into())
    };
    let target = if remote {
        PlanTarget::Remote(PlanRef::new(COMMITTED_PLAN_REF).unwrap())
    } else {
        PlanTarget::Local(
            if stale {
                STALE_PLAN_PATH
            } else {
                COMMITTED_PLAN_PATH
            }
            .into(),
        )
    };
    let written = PlanWriteResult::new(target, HANDOFF_PLAN_CONTENT.into());
    let event = || {
        AgentEvent::BatchProgress(Box::new(BatchProgressEvent {
            id: COMMITTED_PLAN_CALL.into(),
            index: 0,
            entry: BatchToolEntry {
                tool: plan::NAME.into(),
                effect: ToolEffect::Mutating,
                summary: String::new(),
                status: if error {
                    BatchToolStatus::Error
                } else {
                    BatchToolStatus::Success
                },
                input: None,
                raw_input: None,
                output: Some(ToolOutput::Markdown(TextOutput {
                    state: Some(written.annotation().unwrap().into()),
                    ..HANDOFF_PLAN_CONTENT.into()
                })),
                annotation: None,
                model_suffix: None,
                refused: false,
                accounting: ToolAccounting::default(),
                provenance: None,
                revised: false,
            },
        }))
    };
    let wrap = |event| {
        if child {
            subagent_msg(event, "child", None)
        } else {
            agent_msg(event)
        }
    };
    app.update(wrap(batch_roster(COMMITTED_PLAN_CALL, 1)));
    app.update(wrap(event()));
    assert_eq!(app.state.plan.is_ready(), expected);
    assert_eq!(app.plan_form.is_visible(), expected);
    assert!(!app.main_chat().last_message_is_plan());
    app.state.plan.mark_drafting();
    app.plan_form.on_plan_drafting();
    app.update(wrap(event()));
    assert!(!app.state.plan.is_ready());
    assert!(!app.plan_form.is_visible());
}

fn rewrite_plan(app: &mut App) {
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "t2".into(),
        tool: "write".into(),
        output: ToolOutput::Plain("wrote 99 bytes to test-plan.md".into()),
        is_error: false,
        annotation: None,
        written_path: Some("test-plan.md".into()),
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
}

fn dismiss_plan_esc(app: &mut App) {
    app.update(Msg::Key(key(KeyCode::Esc)));
}

#[test]
fn rewrite_does_not_reopen_after_dismiss() {
    let mut app = plan_app();
    assert!(app.plan_form.is_visible());

    dismiss_plan_esc(&mut app);
    assert!(!app.plan_form.is_visible());
    assert!(app.state.plan.is_ready());

    rewrite_plan(&mut app);
    assert!(!app.plan_form.is_visible());
    assert!(app.state.plan.is_ready());
}

#[test]
fn the_plan_chord_toggles_the_plan_form_in_plan_mode() {
    let mut app = plan_app();
    assert!(app.plan_form.is_visible());

    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(!app.plan_form.is_visible());

    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(app.plan_form.is_visible());
}

#[test]
fn the_plan_chord_is_a_noop_when_no_plan_is_ready() {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Drafting(PathBuf::from("test-plan.md"));
    assert!(!app.plan_form.is_visible());

    press_chord(&mut app, chord::PLAN_TOGGLE);
    assert!(!app.plan_form.is_visible());
}

const FORM_TRAPPED: &str = "Esc must close the plan form whatever Lua bound the chord to";

const PLAN_STOLE_THINKING: &str = "Ctrl+T cycles the reasoning ladder, it no longer moves panels";

/// The plan toggle is a leader chord now, and leader chords are overridable
/// like every other one. It used to be the form's own close key, which put it
/// ahead of an override. Carving out a single unoverridable chord would be
/// worse than the rule it breaks, and it is safe to drop because `Esc` closes
/// the form whatever Lua binds.
#[test]
fn an_override_takes_the_plan_chord_even_while_the_form_is_open() {
    let mut app = plan_app();
    let probe = install_override_at(
        &mut app,
        chord::PLAN_TOGGLE.code,
        chord::PLAN_TOGGLE.modifiers,
        true,
    );
    assert!(app.plan_form.is_visible());

    press_chord(&mut app, chord::PLAN_TOGGLE);

    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert!(app.plan_form.is_visible(), "{OVERRIDE_DISPATCHED}");
}

/// Which is only safe because a rebind cannot trap the form open.
#[test]
fn esc_still_closes_the_plan_form_under_an_override() {
    let mut app = plan_app();
    install_override_at(
        &mut app,
        chord::PLAN_TOGGLE.code,
        chord::PLAN_TOGGLE.modifiers,
        true,
    );

    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.plan_form.is_visible(), "{FORM_TRAPPED}");
}

#[test]
fn bash_prefix_overrides_mode() {
    let mut app = test_app();

    app.input_box.set_input("! ls".into());
    assert_eq!(&*app.mode_label().full, "[BASH]");

    app.update(Msg::Key(key(KeyCode::Tab)));
    assert_eq!(
        app.state.mode,
        Mode::Plan,
        "tab must not toggle while bash prefix present"
    );

    app.input_box.set_input("ls".into());
    assert_eq!(&*app.mode_label().full, "[PLAN]");
}

/// A toggle only reaches the agent on the next message, so claiming the new
/// mode straight away would promise a switch that has not happened.
#[test]
fn a_toggled_mode_reads_as_pending_until_a_message_carries_it() {
    let mut app = test_app();
    assert_eq!(&*app.mode_label().full, "[PLAN]");

    app.update(Msg::Key(key(KeyCode::Tab)));
    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(&*app.mode_label().full, "[PLAN\u{2192}BUILD]");
    assert_eq!(&*app.mode_label().short, "[P\u{2192}B]");

    app.build_agent_input(&QueuedMessage {
        text: "go".into(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    });
    assert_eq!(&*app.mode_label().full, "[PLAN\u{2192}BUILD]");
    assert_eq!(&*app.mode_label().short, "[P\u{2192}B]");
}

fn restore_plan_binding(previous: Option<Binding>, storage: &StateDir) {
    match previous {
        Some(binding) => {
            model_registry::set_binding_and_persist(ModelPurpose::Plan, binding, storage)
        }
        None => model_registry::clear_binding_and_persist(ModelPurpose::Plan, storage),
    }
    .unwrap();
}

/// Plan and build each keep the model they were left on, so a toggle asks for
/// the other one rather than planning on whatever last wrote code.
#[test]
fn toggling_modes_asks_for_the_model_that_mode_remembers() {
    let mut app = test_app();
    app.prefs.select_model(StoredMode::Build, OTHER_MODEL_SPEC);

    let actions = tab(&mut app);

    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(
        asked_for(&actions),
        Some(OTHER_MODEL_SPEC),
        "{MODEL_UNASKED}"
    );
}

/// A mode that was never used on its own inherits the other's, which is the
/// same model already selected, so nothing is asked for.
#[test]
fn a_mode_with_no_remembered_model_asks_for_nothing() {
    let mut app = test_app();

    let actions = tab(&mut app);

    assert_eq!(asked_for(&actions), None, "{MODEL_CHURNED}");
}

/// A bound Plan job already decides what a plan run uses, whatever the
/// selection says, so moving the selection would only make the bar name a model
/// the run ignores.
#[test_case(Mode::Plan ; "entering_build")]
#[test_case(Mode::Build ; "entering_plan")]
fn a_bound_plan_job_leaves_the_selection_alone(from: Mode) {
    let mut app = test_app();
    app.state.mode = from;
    app.state.applied_mode = from;
    app.prefs.select_model(StoredMode::Build, OTHER_MODEL_SPEC);
    app.prefs.select_model(StoredMode::Plan, PLAN_CONTEXT_SPEC);
    let previous = model_registry::binding(ModelPurpose::Plan);
    model_registry::set_binding_and_persist(
        ModelPurpose::Plan,
        Binding::Exact(PLAN_CONTEXT_SPEC.into()),
        &app.storage,
    )
    .unwrap();

    let actions = tab(&mut app);

    restore_plan_binding(previous, &app.storage);
    assert_eq!(asked_for(&actions), None, "{BINDING_OVERRIDDEN}");
}

/// The remembered model outlives the policy that allowed it, so a toggle must
/// not flash a rejection on every press.
#[test]
fn a_disallowed_remembered_model_is_not_asked_for() {
    let mut app = test_app();
    app.prefs.select_model(StoredMode::Build, OTHER_MODEL_SPEC);
    let raw: caudra_config::RawConfig = serde_json::from_value(serde_json::json!({
        "provider": {"allowed_models": [app.state.model.spec()]}
    }))
    .unwrap();
    app.model_policy = Arc::new(raw.into_config(false).unwrap().provider.model_policy);

    let actions = tab(&mut app);

    assert_eq!(asked_for(&actions), None, "{POLICY_IGNORED}");
}

/// While a switch is pending the mode on screen is the one the pick is for, so
/// that is the mode it is remembered against.
#[test]
fn a_pick_is_remembered_against_the_mode_on_screen() {
    let mut app = test_app();
    tab(&mut app);

    app.select_model(&other_model());
    prefs::flushed().recv().unwrap();

    assert_eq!(
        caudra_storage::model::read_model(&app.storage, StoredMode::Build).as_deref(),
        Some(OTHER_MODEL_SPEC),
        "{PICK_MISFILED}"
    );
}

#[test_case(SETUP_OFF ; "off")]
#[test_case(SETUP_HIGH_EFFORT ; "high")]
fn openai_setup_preserves_live_explicit_thinking(effort: &str) {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let model = Model::from_spec(OPENAI_SETUP_MODEL).unwrap();
    app.set_thinking(effort).unwrap();
    app.checkpoint();

    app.select_setup_model(&model);

    assert_eq!(
        app.state.thinking,
        StoredThinking::parse_setting(effort).unwrap().into(),
    );
}

#[test_case(false ; "cancelled_login")]
#[test_case(true ; "oauth_not_yet_successful")]
fn unfinished_openai_setup_does_not_seed_thinking(oauth: bool) {
    let (_tmp, dir, _writer, mut app) = tempdir_app();
    let action = if oauth {
        LoginPickerAction::AuthenticateProvider {
            provider: SubscriptionProvider::OpenAi,
            model_spec: OPENAI_SETUP_MODEL.into(),
            account: None,
        }
    } else {
        LoginPickerAction::Close
    };

    let actions = app.handle_login_picker_action(action);
    prefs::flushed().recv().unwrap();

    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::CompleteProviderSetup(_)))
    );
    assert_eq!(
        caudra_storage::thinking::read(&dir, OPENAI_SETUP_MODEL),
        None
    );
}

/// `Ctrl+T` is the mnemonic spelling, and the key opencode spends on the same
/// operation. `Shift+Tab` stays because that is where the muscle memory is.
#[test_case(kb::THINKING.to_key_event() ; "ctrl_t")]
#[test_case(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT) ; "shift_tab")]
fn both_thinking_keys_cycle_the_reasoning_effort(pressed: KeyEvent) {
    let mut app = test_app();

    app.update(Msg::Key(pressed));

    assert_eq!(app.state.thinking, ThinkingConfig::Effort("minimal".into()));
}

/// `Ctrl+T` used to toggle the plan panel, which answers to the chord now.
#[test]
fn the_thinking_key_no_longer_toggles_the_plan_form() {
    let mut app = plan_app();
    assert!(app.plan_form.is_visible());

    app.update(Msg::Key(kb::THINKING.to_key_event()));

    assert!(app.plan_form.is_visible(), "{PLAN_STOLE_THINKING}");
}

fn set_opus_model(app: &mut App) {
    app.state.model = caudra_providers::Model::from_spec(OPUS_SPEC).unwrap();
}

#[test]
fn fast_toggle_on_off_on_opus() {
    let mut app = test_app();
    set_opus_model(&mut app);
    assert!(!app.state.fast);

    app.execute_command(cmd("/fast"), 0);
    assert!(app.state.fast);
    assert_eq!(app.status_bar.flash_text(), Some(FAST_ON_MSG));

    app.execute_command(cmd("/fast"), 0);
    assert!(!app.state.fast);
    assert_eq!(app.status_bar.flash_text(), Some(FAST_OFF_MSG));
}

#[test]
fn clicking_the_fast_chip_turns_it_off() {
    let mut app = test_app();
    set_opus_model(&mut app);
    app.execute_command(cmd("/fast"), 0);
    let hit = status_hit(&mut app, StatusBarHitTarget::Fast);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Fast));

    assert!(click_status(&mut app, StatusBarHitTarget::Fast).is_empty());

    assert!(!app.state.fast);
    assert_eq!(app.status_bar.flash_text(), Some(FAST_OFF_MSG));
    assert_eq!(app.status_hover, None);
    let _ = rendered(&mut app);
    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::Fast)
    );
}

#[test]
fn model_state_reports_the_model_and_what_it_supports() {
    let mut app = test_app();
    app.state.model = caudra_providers::Model::from_spec(PLAIN_MODEL_SPEC).unwrap();
    assert_eq!(
        app.model_state(),
        serde_json::json!({
            "spec": PLAIN_MODEL_SPEC,
            "id": "qwen3",
            "provider": "ollama",
            "thinking": "off",
            "fast": false,
            "supports_thinking": false,
            "supports_fast": false,
        })
    );

    set_opus_model(&mut app);
    app.set_thinking("high").unwrap();
    app.set_fast(true).unwrap();
    assert_eq!(
        app.model_state(),
        serde_json::json!({
            "spec": OPUS_SPEC,
            "id": "claude-opus-4-8",
            "provider": "anthropic",
            "thinking": "high",
            "fast": true,
            "supports_thinking": true,
            "supports_fast": true,
        })
    );
}

/// What `model_state` reports has to parse back into the same state, or a
/// `caudra.model.get` -> `caudra.model.set` hop would silently change it.
#[test_case(ThinkingConfig::Off, "off" ; "off")]
#[test_case(ThinkingConfig::Adaptive, "adaptive" ; "adaptive")]
#[test_case(ThinkingConfig::Effort("high".into()), "high" ; "effort")]
#[test_case(ThinkingConfig::Budget(8192), "8192" ; "budget")]
fn model_state_thinking_round_trips_into_set_thinking(thinking: ThinkingConfig, expected: &str) {
    let mut app = test_app();
    app.state.thinking = thinking.clone();

    let reported = app.model_state()["thinking"].as_str().unwrap().to_owned();
    assert_eq!(reported, expected);
    assert_eq!(app.set_thinking(&reported).unwrap(), thinking);
    assert_eq!(app.set_thinking(&reported).unwrap(), thinking);
}

#[test]
fn set_thinking_toggles_on_blank_input() {
    let mut app = test_app();
    assert_eq!(app.set_thinking("").unwrap(), ThinkingConfig::Adaptive);
    assert_eq!(app.set_thinking("").unwrap(), ThinkingConfig::Off);
}

/// Fast must never get stuck on: after switching to a model without fast mode,
/// you still have to be able to turn it off.
#[test]
fn fast_turns_off_on_a_model_that_lost_fast_support() {
    let mut app = test_app();
    set_opus_model(&mut app);
    app.execute_command(cmd("/fast"), 0);
    assert!(app.state.fast);

    app.state.model = caudra_providers::Model::from_spec(SONNET_SPEC).unwrap();
    app.execute_command(cmd("/fast"), 0);
    assert!(!app.state.fast);
    assert_eq!(app.status_bar.flash_text(), Some(FAST_OFF_MSG));
}

#[test]
fn update_model_to_ineligible_resets_fast() {
    let mut app = test_app();
    set_opus_model(&mut app);
    app.state.fast = true;

    let sonnet = caudra_providers::Model::from_spec(SONNET_SPEC).unwrap();
    app.state.update_model(&sonnet);
    assert!(!app.state.fast);
}

#[test_case(open_help_modal; "help")]
#[test_case(open_goal_panel; "goal")]
#[test_case(open_context_modal; "context")]
#[test_case(open_model_picker; "model_filter")]
#[test_case(open_command_modal; "command_filter")]
#[test_case(open_docs_modal; "docs")]
#[test_case(open_logs_modal; "logs")]
fn associated_text_never_leaks_through_an_overlay(open: fn(&mut App)) {
    let mut app = test_app();
    open(&mut app);
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    assert!(app.input_box.is_empty());
}

#[test]
fn associated_altgr_characters_do_not_run_selection_shortcuts() {
    let mut app = test_app();
    open_question(&mut app);
    app.update(associated_key(
        KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ),
        Some(KEYBOARD_COMMIT),
    ));
    assert!(app.question_form.is_open());
    assert!(app.input_box.is_empty());
    app.question_form.close();
    open_goal_panel(&mut app);
    app.update(associated_key(
        KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ),
        Some("@"),
    ));
    assert!(app.goal_panel.is_open());
    assert!(app.input_box.is_empty());
}

#[test]
fn associated_composed_text_over_a_model_reset_key_edits_the_filter() {
    let mut app = test_app();
    app.model_picker.open_purpose(
        &app.state.model,
        &ModelPolicy::default(),
        None,
        ModelPurpose::Plan,
    );
    assert!(
        app.update(associated_key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::SHIFT),
            Some(KEYBOARD_COMMIT),
        ))
        .is_empty()
    );
    assert!(rendered_visible_text(&mut app).contains(KEYBOARD_COMMIT));
    assert!(app.input_box.is_empty());
}

#[test_case(Status::Idle, true, PaneState::Blocked(Some(BlockKind::Plan)); "ready_plan")]
#[test_case(Status::Streaming, true, PaneState::Working; "plan_still_running")]
#[test_case(Status::Idle, false, PaneState::Idle; "hidden_plan")]
fn pane_status_plan_decision(status: Status, visible: bool, expected: PaneState) {
    let mut app = test_app();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(PathBuf::from(HANDOFF_PLAN_FILE));
    app.plan_form.on_plan_ready();
    if !visible {
        app.plan_form.hide();
    }
    app.status = status;
    assert_eq!(
        app.pane_status().state,
        expected,
        "{PROGRAM_STATUS_DECISION}"
    );
}

#[test]
fn attention_classifies_auth_and_ready_plan() {
    let mut app = test_app();
    app.pending_input = PendingInput::AuthRetry {
        waiters: HashMap::from([(None, AUTH_REQUEST.into())]),
    };
    assert_eq!(app.attention(), Some(Notification::AuthenticationRequired));

    app.pending_input = PendingInput::None;
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(PathBuf::from("plan.md"));
    app.plan_form.on_plan_ready();
    app.status = Status::Streaming;
    assert_eq!(app.attention(), None);
    app.status = Status::Idle;
    assert_eq!(app.attention(), Some(Notification::PlanReady));
    assert!(!app.awaiting_input());

    app.plan_form.hide();
    assert_eq!(app.attention(), None);
    app.plan_form.on_plan_ready();
    app.state.plan = PlanState::Drafting(PathBuf::from("plan.md"));
    assert_eq!(app.attention(), None);
    app.state.plan = PlanState::Ready(PathBuf::from("plan.md"));
    app.state.mode = Mode::Build;
    assert_eq!(app.attention(), None);
}

#[test]
fn run_builtin_model_picker_opens_and_refreshes() {
    let mut app = test_app();
    let actions = app.run_builtin(BuiltinAction::ModelPicker);
    assert!(app.model_picker.is_open());
    assert!(matches!(&actions[..], [Action::RefreshModels]));
}
