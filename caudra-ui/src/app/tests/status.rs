use super::*;
use caudra_config::spaces::SpaceContext;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace, Space, Spaces};
use test_case::test_case;

const COMMIT_LOADING_CAPTURES: &str = "a popup with no rows must not capture keys or clicks";

const COMMIT_LOADING_LINGERED: &str = "the spinner outlived the window it was waiting for";

const HINT_PLUGIN: &str = "statusline";

const HINT_TEXT: &str = "2/4 staged";

const HINT_STYLE: &str = "fg";

const TASK_FOOTER_STALE: &str = "a task's footer must name what its requests now carry";

const GOAL_CHIP_PREFIX: &str = "[goal \u{b7}";

/// Hands back the end a plugin publishes hints through. That is the Lua thread
/// in production, and this test here. Seeding the watch from the new reader is
/// what `App::new` does, and skipping it would make the first poll report the
/// swap itself.
fn app_with_hints() -> (App, HintWriterHandle) {
    let (writer, reader) = hint_writer_pair();
    let mut app = test_app();
    app.hints = Watch::seeded(reader.load_full());
    app.hint_reader = reader;
    (app, writer)
}

const THINKING_MINIMAL: &str = "minimal";

const THINKING_TITLE: &str = crate::components::thinking_picker::TITLE;

const FLASH_NOT_DRAWN: &str = "the cycle must flash the picker as feedback";

const FLASH_STOLE_KEYS: &str = "a flashed preview must not answer to input";

const FOREIGN_RETARGET_UNSHOWN: &str =
    "a stopped task another controller moves shows its new model in the tab";

#[test]
fn a_stopped_task_another_controller_retargets_shows_its_new_model() {
    let mut app = app_with_subagent();
    finish_subagent(&mut app, TASK_ID, false);
    let store = SubagentHistoryStore::seeded_with_specs(
        HashMap::from([(
            TASK_ID.into(),
            Arc::new(vec![Message::user(STOPPED_TASK_PROMPT.into())]),
        )]),
        HashMap::from([(
            TASK_ID.into(),
            caudra_storage::sessions::StoredSubagentTaskSpec::default(),
        )]),
    );
    app.subagent_history = Some(store.clone());
    let _ = app.tick();

    store
        .retarget(
            TASK_ID,
            Some(OTHER_MODEL_SPEC.into()),
            Some(ThinkingConfig::Off.into()),
        )
        .unwrap();
    let _ = app.tick();

    let stored = &app.state.session.subagent_task_specs()[TASK_ID];
    assert_eq!(
        (
            app.chats[1].model_id.as_deref(),
            stored.model.as_deref(),
            stored.thinking.clone().map(ThinkingConfig::from),
        ),
        (
            Some(OTHER_MODEL_SPEC),
            Some(OTHER_MODEL_SPEC),
            Some(ThinkingConfig::Off),
        ),
        "{FOREIGN_RETARGET_UNSHOWN}"
    );
    assert_eq!(
        app.chats[1].thinking,
        ThinkingConfig::Off.label_for(&other_model()),
        "{FOREIGN_RETARGET_UNSHOWN}"
    );
}

#[test]
fn a_task_footer_follows_the_switch_its_requests_took() {
    let mut app = priced_subagent_app();

    app.update(subagent_msg(
        AgentEvent::SettingsChanged {
            model: OTHER_MODEL_SPEC.into(),
            thinking: Some(SWITCHED_LEVEL.into()),
        },
        TASK_ID,
        Some(RESEARCH_NAME),
    ));

    let chat = &app.chats[1];
    assert_eq!(
        chat.model_id.as_deref(),
        Some(OTHER_MODEL_SPEC),
        "{TASK_FOOTER_STALE}"
    );
    assert_eq!(
        chat.thinking.as_deref(),
        Some(SWITCHED_LEVEL),
        "{TASK_FOOTER_STALE}"
    );
}

#[test]
fn a_typed_init_lua_names_the_switch_instead_of_prompting() {
    let mut app = test_app();
    app.features = FeatureFlags::NONE;

    let actions = type_and_submit(&mut app, "/init-lua");

    let expected = FeatureDisabled(Feature::LuaPlugins).to_string();
    assert_eq!(app.status_bar.flash_text(), Some(expected.as_str()));
    assert!(actions.is_empty());
    assert!(app.state.session.messages().is_empty());
}

const LINKED_HUB_ROW: &str = "connected over Relay · QUIC · 1 client";

#[test_case(Some("/link"); "bare_command")]
#[test_case(Some("/link status"); "status_command")]
#[test_case(None; "chip_click")]
fn link_status_opens_a_modal_and_leaves_the_chat_alone(command: Option<&str>) {
    let mut app = linked_app();
    let actions = match command {
        Some(command) => type_and_submit(&mut app, command),
        None => click_status(&mut app, StatusBarHitTarget::Link),
    };
    assert!(actions.is_empty());
    assert!(app.link_modal.is_open());
    assert_eq!(app.main_chat().message_count(), 0);
    assert!(app.state.session.messages().is_empty());
    assert!(rendered_wide(&mut app, LINK_WIDTH).contains(LINKED_HUB_ROW));
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.link_modal.is_open());
}

#[test]
fn slash_noncommand_still_steers_a_task() {
    const NOT_A_COMMAND: &str = "/nonexistent";
    let (mut app, steer_tx, _steer_rx) = focused_task_composer();

    type_and_submit(&mut app, NOT_A_COMMAND);

    assert!(app.status_bar.flash_text().is_none());
    assert_eq!(steer_tx.entries()[0].text, NOT_A_COMMAND);
}

#[test]
fn mouse_drag_updates_selection() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));
    app.active_chat().scroll_to_top();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 5));
    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 20, 10));

    let state = app.selection_state.as_ref().unwrap();
    let (_, end) = state.sel().normalized();
    assert_eq!(end.row, 10);
    assert_eq!(end.col, 20);
}

#[test]
fn mouse_drag_clamps_to_area() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));
    app.active_chat().scroll_to_top();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 5));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        100,
        50,
    ));

    let state = app.selection_state.as_ref().unwrap();
    let (_, end) = state.sel().normalized();
    assert_eq!(end.col, 79);
    assert_eq!(end.row, 19, "clamped to area bottom");
    assert!(
        app.selection_state.as_ref().unwrap().is_edge_scrolling(),
        "outside area triggers edge scroll"
    );
}

#[test]
fn mouse_up_clears_edge_scroll() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 2, 80, 20));
    app.active_chat().scroll_to_top();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 10));
    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 1));
    assert!(app.selection_state.as_ref().unwrap().is_edge_scrolling());

    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 10, 1));
    let state = app.selection_state.as_ref().unwrap();
    assert!(state.is_pending_copy());
}

/// A plugin publishes hints from the Lua thread, and the loop never hears back
/// from that thread. The footer they draw in is on screen the whole time, so a
/// publish nobody polled for shows up on some later, unrelated keypress, or
/// never.
#[test]
fn status_hints_published_by_a_plugin_reach_the_screen() {
    let (mut app, plugin) = app_with_hints();
    plugin.publish(vec![(
        Arc::from(HINT_PLUGIN),
        vec![(HINT_TEXT.into(), HINT_STYLE.into())],
    )]);

    assert!(
        !rendered(&mut app).contains(HINT_TEXT),
        "a hint no poller has seen must not be on screen"
    );
    assert_eq!(app.tick(), Dirty::YES, "{OWED}");
    assert!(rendered(&mut app).contains(HINT_TEXT));

    plugin.publish(vec![]);
    assert_eq!(app.tick(), Dirty::YES, "{OWED}");
    assert!(!rendered(&mut app).contains(HINT_TEXT));
}

#[test]
fn sticky_todos_collapsed_task_hint_renders_hovers_and_opens() {
    let mut app = sticky_todo_app();
    app.focus_task(TODO_FIRST_ID).unwrap();
    assert!(!app.active_subagent_has_composer());
    let screen = rendered(&mut app);
    assert!(
        screen.contains(&format!("Task: {TODO_FIRST_NAME} · 0/1")),
        "{screen}"
    );
    let hit = app.chord_hint_hit.expect(HINT_MISSING);
    assert_eq!(hit.target, ChordHint::PlanOrTodo);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    let _ = rendered(&mut app);
    app.tooltip.expire();
    let screen = rendered(&mut app);
    assert!(
        screen.contains(&format!("Task ID: {TODO_FIRST_ID}")),
        "{screen}"
    );
    assert!(click_at(&mut app, hit.area).is_empty());
    let screen = rendered(&mut app);
    assert!(
        screen.contains(&format!("Todos · Task: {TODO_FIRST_NAME} · 0/1")),
        "{screen}"
    );
    assert!(app.todo_panel.is_visible());
}

#[test]
fn clicking_status_mode_toggles_build_and_plan() {
    let mut app = test_app();

    assert!(click_status(&mut app, StatusBarHitTarget::Mode).is_empty());
    assert_eq!(app.state.mode, Mode::Build);
    assert!(click_status(&mut app, StatusBarHitTarget::Mode).is_empty());
    assert_eq!(app.state.mode, Mode::Plan);
}

#[test]
fn clicking_status_model_opens_picker_and_refreshes() {
    let mut app = test_app();

    let actions = click_status(&mut app, StatusBarHitTarget::Model);

    assert!(app.model_picker.is_open());
    assert!(matches!(&actions[..], [Action::RefreshModels]));
}

#[test]
fn opening_model_picker_clears_footer_hover() {
    let mut app = test_app();
    let hit = status_hit(&mut app, StatusBarHitTarget::Model);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Model));

    click_status(&mut app, StatusBarHitTarget::Model);

    assert!(app.model_picker.is_open());
    assert_eq!(app.status_hover, None);
}

/// The click is the same explicit choice `/yolo` makes, so a resume must not
/// hand the session its bypass back.
#[test]
fn turning_yolo_off_from_the_footer_is_remembered() {
    let mut app = bypassing_app();

    click_status(&mut app, StatusBarHitTarget::Yolo);
    app.checkpoint();

    assert_eq!(
        app.state.session.meta.permission_mode,
        Some(PermissionMode::Ask)
    );
}

#[test_case(false; "main_chat")]
#[test_case(true; "subagent_chat")]
fn auto_footer_returns_to_ask_and_remembers_it(subagent: bool) {
    let mut app = if subagent {
        read_only_task_app()
    } else {
        test_app()
    };
    app.permissions.set_seed_mode(PermissionMode::Auto);
    let hit = status_hit(&mut app, StatusBarHitTarget::Auto);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Auto));

    assert!(click_status(&mut app, StatusBarHitTarget::Auto).is_empty());

    assert_eq!(app.permissions.mode(), PermissionMode::Ask);
    assert_eq!(app.status_hover, None);
    assert_eq!(app.status_bar.flash_text(), Some(AUTO_OFF_MSG));
    app.checkpoint();
    assert_eq!(
        app.state.session.meta.permission_mode,
        Some(PermissionMode::Ask)
    );
    let _ = rendered(&mut app);
    assert!(app.status_hits.iter().all(|hit| !matches!(
        hit.target,
        StatusBarHitTarget::Auto | StatusBarHitTarget::Yolo
    )));
}

/// The footer draws no price until a turn has been billed, and no price means
/// no control to click.
fn priced_app() -> App {
    let mut app = test_app();
    app.chats[0].cost = MAIN_COST;
    app
}

/// The two figures on the right of the footer are the shortest form of the
/// answers `/context` and `/usage` give, so clicking one opens the view behind
/// it rather than making the reader type the command.
#[test]
fn clicking_the_context_figure_opens_the_context_modal() {
    let mut app = test_app();

    assert!(click_status(&mut app, StatusBarHitTarget::Context).is_empty());

    assert!(app.context_modal.is_open());
}

#[test]
fn clicking_the_spend_figure_opens_usage_with_its_lifetime_totals() {
    let mut app = priced_app();

    let actions = click_status(&mut app, StatusBarHitTarget::Usage);

    assert!(app.usage_modal.is_open());
    assert!(matches!(&actions[..], [Action::RefreshUsage]));
}

#[test_case(StatusBarHitTarget::Context ; "context")]
#[test_case(StatusBarHitTarget::Usage   ; "usage")]
fn opening_a_figure_clears_footer_hover(target: StatusBarHitTarget) {
    let mut app = priced_app();
    let hit = status_hit(&mut app, target);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(target));

    click_status(&mut app, target);

    assert_eq!(app.status_hover, None);
}

const SPACE_ACTOR: &str = "test";

const SPACE: &str = "Release";

const RENAMED_SPACE: &str = "Canary";

const SPACE_READ_EARLY: &str = "the space is read once in an interval";

fn change_space(spaces: &Spaces<'_>, space: SpaceId, change: fn(&mut Space)) {
    spaces.update(space, None, SPACE_ACTOR, change).unwrap();
}

/// An app whose session works in a space of its own.
fn app_in_a_space() -> (TempDir, StateDir, App, SpaceId) {
    let (tmp, storage, _, mut app) = tempdir_app();
    let space = NewSpace {
        name: SPACE.to_owned(),
        parent: ALL_SPACES,
        limits: Limits::default(),
        default_mode: None,
    };
    let database = SessionDatabase::open_state(&storage).unwrap();
    let space = database.spaces().create(space, SPACE_ACTOR).unwrap().id;
    let session = app.state.session.id;
    app.state.session_mut().set_space(Some(space));
    app.state.session_mut().save(&storage).unwrap();
    let context = SpaceContext::enter(&storage, Some(session), space).unwrap();
    app.permissions.enter(&context);
    assert_eq!(app.poll_space(), Dirty::YES);
    (tmp, storage, app, space)
}

#[test]
fn clicking_the_space_lists_the_spaces() {
    let (_tmp, _, mut app, _) = app_in_a_space();

    assert!(click_status(&mut app, StatusBarHitTarget::Space).is_empty());

    assert!(app.spaces_modal.is_open());
}

/// The CLI, the web and other sessions change spaces behind the tab's back.
#[test_case(|spaces, _, space| change_space(spaces, space, |space| space.paused = true), "[Release: paused]" ; "pause")]
#[test_case(|spaces, _, space| change_space(spaces, space, |space| space.name = RENAMED_SPACE.into()), "[Canary]" ; "rename")]
#[test_case(|spaces, session, _| { spaces.move_sessions(&[session], GENERAL, SPACE_ACTOR).unwrap(); }, "[General]" ; "moved_session")]
fn a_space_change_reaches_the_chip(change: fn(&Spaces<'_>, SessionId, SpaceId), shown: &str) {
    let (_tmp, storage, mut app, space) = app_in_a_space();
    let database = SessionDatabase::open_state(&storage).unwrap();
    let entered = status_glyphs(&mut app, StatusBarHitTarget::Space);
    assert_eq!(entered, format!("[{SPACE}]"));
    assert_eq!(app.poll_space(), Dirty::NO);

    change(&database.spaces(), app.state.session.id, space);

    // The change may have taken longer than the interval.
    app.last_space_read = app.last_space_read.map(|_| Instant::now());
    assert_eq!(app.poll_space(), Dirty::NO, "{SPACE_READ_EARLY}");
    app.last_space_read = None;
    assert_eq!(app.poll_space(), Dirty::YES);
    assert_eq!(status_glyphs(&mut app, StatusBarHitTarget::Space), shown);
}

#[test]
fn a_clipped_chat_name_hovers_but_does_not_press() {
    let mut app = app_with_subagent();
    app.chats[0].name = "a-main-chat-name-longer-than-the-footer-can-afford".into();
    let hit = status_hit(&mut app, StatusBarHitTarget::ChatName);

    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::ChatName));
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ));

    assert!(app.status_mouse_down.is_none());
}

/// The session's mode and goal stay on a task's bar for reference, but a
/// click on them would move state the task does not own.
#[test_case(StatusBarHitTarget::Mode  ; "mode")]
#[test_case(StatusBarHitTarget::Goal  ; "goal")]
fn session_controls_are_read_only_in_subagent_chat(target: StatusBarHitTarget) {
    let mut app = priced_subagent_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();

    assert!(rendered(&mut app).contains(GOAL_CHIP_PREFIX));
    assert!(app.status_hits.iter().all(|hit| hit.target != target));
}

/// `/context` reports the transcript in front of you, and its snapshot is the
/// task's, so the figure that abbreviates it has to open the same view rather
/// than sending the reader back to Main to type the command.
#[test]
fn clicking_the_context_figure_in_a_task_opens_that_task_context() {
    let mut app = priced_subagent_app();
    let store = ContextStore::new();
    let main = store.publisher(ContextKey::Main);
    main.publish(current_context_snapshot(&app));
    main.for_task(TASK_ID)
        .publish(context_snapshot(TASK_CONTEXT_SPEC, CHAT_CONTEXT_WINDOW));
    app.context_store = Some(store);

    assert!(click_status(&mut app, StatusBarHitTarget::Context).is_empty());

    assert!(app.context_modal.is_open());
    assert_eq!(
        app.context_snapshot.get().unwrap().model.spec,
        TASK_CONTEXT_SPEC
    );
}

#[test]
fn clicking_the_spend_figure_in_a_task_opens_usage() {
    let mut app = priced_subagent_app();

    let actions = click_status(&mut app, StatusBarHitTarget::Usage);

    assert!(app.usage_modal.is_open());
    assert!(matches!(&actions[..], [Action::RefreshUsage]));
}

#[test]
fn clicking_the_goal_chip_opens_the_goal_panel() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();

    assert!(click_status(&mut app, StatusBarHitTarget::Goal).is_empty());

    assert!(app.goal_panel.is_open());
}

#[test]
fn opening_the_goal_panel_clears_footer_hover() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    let hit = status_hit(&mut app, StatusBarHitTarget::Goal);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Goal));

    click_status(&mut app, StatusBarHitTarget::Goal);

    assert!(app.goal_panel.is_open());
    assert_eq!(app.status_hover, None);
}

/// A model that cannot stop reasoning draws `minimal` while the setting still
/// says `off`, so the picker has to open on what the chip shows rather than on
/// a row it does not even offer.
#[test]
fn required_thinking_click_opens_on_the_effective_minimal() {
    let mut app = test_app();
    app.state.model.thinking_override = Some(caudra_providers::ThinkingSupport::Required);
    app.state.thinking = ThinkingConfig::Off;
    let chip = thinking_chip(&mut app);
    assert!(chip.contains(THINKING_MINIMAL), "{chip}");

    click_status(&mut app, StatusBarHitTarget::Thinking);

    assert!(app.thinking_picker.is_open(), "{THINKING_PICKER_SHUT}");
    assert_eq!(app.thinking_picker.selected_label(), Some(THINKING_MINIMAL));
}

#[test]
fn hovering_status_control_tracks_highlight_target() {
    let mut app = test_app();
    let hit = status_hit(&mut app, StatusBarHitTarget::Model);

    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Model));

    app.update(mouse_event(MouseEventKind::Moved, 0, hit.area.y));
    assert_eq!(app.status_hover, None);
}

/// A waiting tool draws a spinner, which changes once per `SPINNER_FRAME`.
/// Claiming `SMOOTH` here paints five identical frames for every visible one,
/// for as long as the tool runs.
#[test]
fn waiting_tool_animates_at_the_spinner_rate() {
    let mut app = app_without_splash();
    app.update(agent_msg(tool_start("t1", "bash")));

    assert_eq!(app.cadence(), Cadence::SPINNER);
}

/// The bar spins for a whole streaming turn and again while a restore is in
/// flight. The old `is_animating` only knew about the restore, so a streaming
/// turn froze mid flight. The countdown used to be a third case here and is
/// now the chat's, which
/// [`a_retry_countdown_reaches_app_cadence_through_the_chat_that_owns_it`]
/// covers.
#[test_case(Status::Streaming, false => Cadence::SPINNER ; "streaming_turn")]
#[test_case(Status::Idle, true => Cadence::SPINNER ; "restoring_session")]
#[test_case(Status::Idle, false => Cadence::IDLE ; "nothing_in_flight")]
fn status_bar_motion_reaches_app_cadence(status: Status, restoring: bool) -> Cadence {
    let mut app = app_without_splash();
    app.status = status;
    app.restoring.store(restoring, Ordering::Relaxed);
    app.cadence()
}

#[test]
fn edge_scroll_makes_app_animating() {
    let mut app = app_without_splash();
    assert_eq!(app.cadence(), Cadence::IDLE);
    let zone = Rect::new(0, 2, 80, 20);
    set_zone(&mut app, SelectionZone::Messages, zone);
    app.active_chat().scroll_to_top();
    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 10));
    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 1));
    assert_eq!(
        app.cadence(),
        Cadence::SMOOTH,
        "an edge-scrolling drag advances on a timer, with no events to wake us"
    );
}

#[test]
fn empty_click_clears_selection() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 5));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 5, 5));
    assert!(app.selection_state.is_none());
}

const DRAG_ZONE_AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 80,
    height: 10,
};

const OTHER_ZONE_AREA: Rect = Rect {
    x: 0,
    y: DRAG_ZONE_AREA.height,
    width: 80,
    height: 10,
};

fn send_key(app: &mut App) {
    app.update(Msg::Key(key(KeyCode::Char('a'))));
}

fn send_scroll_outside_drag_zone(app: &mut App) {
    app.update(Msg::Scroll {
        column: DRAG_COL,
        row: OTHER_ZONE_AREA.y + 1,
        delta: SCROLL_LINES,
    });
}

#[test_case(send_key as fn(&mut App) ; "key")]
#[test_case(send_scroll_outside_drag_zone as fn(&mut App) ; "scroll_outside_drag_zone")]
fn interrupt_clears_dragging_but_preserves_pending_copy(interrupt: fn(&mut App)) {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, DRAG_ZONE_AREA);
    set_zone(&mut app, SelectionZone::Input, OTHER_ZONE_AREA);
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        DRAG_COL,
        DRAG_ROW,
    ));
    interrupt(&mut app);
    assert!(app.selection_state.is_none(), "clears dragging");

    make_pending_copy(&mut app);
    interrupt(&mut app);
    assert!(
        app.selection_state.as_ref().unwrap().is_pending_copy(),
        "preserves pending copy"
    );
}

#[test]
fn edge_scroll_direction_switches_on_drag_reversal() {
    let mut app = test_app();
    let zone = Rect::new(0, 5, 80, 10);
    set_zone(&mut app, SelectionZone::Messages, zone);
    app.active_chat().scroll_to_top();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 8));
    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 4));

    if let Some(SelectionState::Dragging { edge_scroll, .. }) = &app.selection_state {
        assert!(
            edge_scroll.as_ref().unwrap().dir > 0,
            "scrolling up (positive dir)"
        );
    } else {
        panic!("expected Dragging");
    }

    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 16));
    if let Some(SelectionState::Dragging { edge_scroll, .. }) = &app.selection_state {
        assert!(
            edge_scroll.as_ref().unwrap().dir < 0,
            "scrolling down after reversal"
        );
    } else {
        panic!("expected Dragging");
    }
}

#[test]
fn drag_back_into_area_clears_edge_scroll() {
    let mut app = test_app();
    let zone = Rect::new(0, 5, 80, 10);
    set_zone(&mut app, SelectionZone::Messages, zone);
    app.active_chat().scroll_to_top();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 8));
    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 4));
    assert!(app.selection_state.as_ref().unwrap().is_edge_scrolling());

    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 10));
    assert!(
        !app.selection_state.as_ref().unwrap().is_edge_scrolling(),
        "dragging back into area must stop edge scroll"
    );
}

#[test]
fn mouse_down_outside_all_zones_ignored() {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 40, 10));

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 50, 15));
    assert!(
        app.selection_state.is_none(),
        "click outside zones must not create selection"
    );
}

#[test]
fn mouse_down_in_input_creates_input_zone_selection() {
    let mut app = test_app();
    let input = Rect::new(0, 15, 80, 5);
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 15));
    set_zone(&mut app, SelectionZone::Input, input);

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 16));
    let state = app.selection_state.as_ref().unwrap();
    assert_eq!(state.sel().zone, SelectionZone::Input);
    assert_eq!(state.sel().area, input);
}

#[test]
fn resolve_or_create_chat_sets_model_id_and_card_model() {
    const MODEL: &str = "anthropic/claude-sonnet-4-20250514";

    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: TASK_ID.into(),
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

    app.update(subagent_msg_with_model(
        AgentEvent::TextDelta { text: "hi".into() },
        TASK_ID,
        "research",
        MODEL,
    ));
    app.update(subagent_msg_with_model(
        AgentEvent::TextDelta {
            text: " again".into(),
        },
        TASK_ID,
        "research",
        MODEL,
    ));

    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[1].model_id.as_deref(), Some(MODEL));
    assert_eq!(app.chats[0].tool_model(TASK_ID), Some(MODEL));
}

#[test]
fn session_has_content_covers_each_branch() {
    let mut session = AppSession::new("test-model", "/tmp/test");
    assert!(!session_has_content(&session, StoredMode::Plan));

    session.meta.input_draft = Some("draft".into());
    assert!(session_has_content(&session, StoredMode::Plan));
    session.meta.input_draft = None;

    session.meta.queued_messages = vec![stored_queued_prompt("queued")];
    assert!(session_has_content(&session, StoredMode::Plan));
    session.meta.queued_messages.clear();

    session.meta.unsent_subagent_messages.insert(
        TASK_ID.into(),
        vec![StoredQueuedDraft {
            text: "unsent".into(),
            paste_ranges: Vec::new(),
        }],
    );
    assert!(session_has_content(&session, StoredMode::Plan));
    session.meta.unsent_subagent_messages.clear();

    session.meta.system_prompt_profile = Some("review".into());
    assert!(session_has_content(&session, StoredMode::Plan));
    session.meta.system_prompt_profile = Some("builtin".into());
    assert!(!session_has_content(&session, StoredMode::Plan));

    session.meta.hooks = Some(StoredHookControls::default());
    assert!(!session_has_content(&session, StoredMode::Plan));
    session.meta.hooks = Some(StoredHookControls {
        armed: vec!["nightly".into()],
        ..StoredHookControls::default()
    });
    assert!(session_has_content(&session, StoredMode::Plan));
    session.meta.hooks = None;

    crate::push_history_message(&mut session, Message::user("hello".into()));
    assert!(session_has_content(&session, StoredMode::Plan));
}

#[test]
fn context_footer_click_switches_views() {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, CONTEXT_COMMAND);
    assert!(actions.is_empty());
    let _ = rendered(&mut app);
    let hit = app.context_modal.footer_hit();
    assert!(!hit.is_empty());

    app.update(mouse_event(MouseEventKind::Moved, hit.x, hit.y));
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.x,
        hit.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.x,
        hit.y,
    ));

    let frame = rendered(&mut app);
    assert!(
        frame.contains(CONTEXT_EXPANDED_TITLE.trim()),
        "frame={frame:?}"
    );
}

#[test]
fn a_files_revert_without_change_records_says_why() {
    const EXPLAINED_MSG: &str = "a revert with no change records must name the reason";
    let mut app = build_rewind_app();
    let target = app.state.session.messages()[0].id;

    app.revert_to(target, RestoreMode::Files);
    let actions = app.restored_actions();

    assert!(actions.is_empty(), "{EXPLAINED_MSG}");
    assert_eq!(
        app.status_bar.flash_text(),
        Some(NO_CHANGE_RECORDS),
        "{EXPLAINED_MSG}"
    );
}

/// The conversation half is still doable, so refusing the whole request would
/// cost the user something Caudra can actually deliver. Rewinding resets the
/// chrome, and the reason must outlive that.
#[test]
fn a_both_revert_without_change_records_still_rewinds_the_conversation() {
    const DOWNGRADED_MSG: &str = "a both revert must fall back to the conversation half";
    let mut app = build_rewind_app();
    let target = app.state.session.messages()[0].id;

    app.revert_to(target, RestoreMode::Both);
    let actions = app.restored_actions();

    assert!(
        matches!(actions.as_slice(), [Action::LoadSession(_)]),
        "{DOWNGRADED_MSG}"
    );
    assert_eq!(
        app.status_bar.flash_text(),
        Some(NO_CHANGE_RECORDS),
        "{DOWNGRADED_MSG}"
    );
}

#[test]
fn hovering_the_retry_countdown_marks_it_hovered() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(retry_event()));
    let hit = status_hit(&mut app, StatusBarHitTarget::Retry);

    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));

    assert_eq!(app.status_hover, Some(StatusBarHitTarget::Retry));
}

/// Nothing is waiting, so there is nothing to cut short.
#[test]
fn an_idle_bar_has_no_retry_control() {
    let mut app = test_app();
    let _ = rendered(&mut app);
    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::Retry)
    );
}

const REVIEW_PERMISSIONS_CHIP: &str = "[review permissions]";

const REVIEW_MCP_CHIP: &str = "[review MCP]";

const REVIEW_BOTH_CHIP: &str = "[review permissions, MCP]";

const REVIEW_CHIP_MISSING: &str = "pending trust must stay visible once its picker is dismissed";

fn has_status_hit(app: &App, target: StatusBarHitTarget) -> bool {
    app.status_hits.iter().any(|hit| hit.target == target)
}

/// The footer keeps asking until a picker that decides is on screen, and a
/// click opens the one startup would have, MCP first.
#[test_case(true,  false, REVIEW_PERMISSIONS_CHIP ; "permissions")]
#[test_case(false, true,  REVIEW_MCP_CHIP         ; "mcp")]
#[test_case(true,  true,  REVIEW_BOTH_CHIP        ; "both")]
fn the_footer_asks_for_pending_trust_until_its_picker_opens(
    permissions: bool,
    mcp: bool,
    chip: &str,
) {
    let mut app = match permissions {
        true => app_awaiting_permission_config_trust(),
        false => test_app(),
    };
    if mcp {
        app.mcp_picker = awaiting_mcp_picker();
    }
    assert!(rendered(&mut app).contains(chip), "{REVIEW_CHIP_MISSING}");

    assert!(click_status(&mut app, StatusBarHitTarget::TrustReview).is_empty());
    app.finish_permission_jobs();

    assert_eq!(app.mcp_picker.is_open(), mcp);
    assert_eq!(app.permissions_picker.is_open(), !mcp);
    let frame = rendered(&mut app);
    assert_eq!(
        has_status_hit(&app, StatusBarHitTarget::TrustReview),
        permissions && mcp
    );
    if permissions && mcp {
        assert!(
            frame.contains(REVIEW_PERMISSIONS_CHIP),
            "{REVIEW_CHIP_MISSING}"
        );
    }
}

#[test]
fn nothing_pending_draws_no_trust_review() {
    let mut app = test_app();

    let _ = rendered(&mut app);

    assert!(!has_status_hit(&app, StatusBarHitTarget::TrustReview));
}

const BROKEN_CONFIG_FILE: &str = "permissions.toml";

const BROKEN_CONFIG_ERROR: &str = "expected `=`";

const BROKEN_CONFIG_CONSEQUENCE: &str = "every tool call is denied";

const BROKEN_CONFIG_DETAILS: &str = "permissions.toml: expected `=`; every tool call is denied";

#[test]
fn clicking_the_config_problems_chip_flashes_what_failed() {
    let mut app = test_app();
    app.config_problems.set(
        BROKEN_CONFIG_FILE,
        BROKEN_CONFIG_ERROR.into(),
        BROKEN_CONFIG_CONSEQUENCE,
    );

    assert!(click_status(&mut app, StatusBarHitTarget::ConfigProblems).is_empty());

    assert_eq!(app.status_bar.flash_text(), Some(BROKEN_CONFIG_DETAILS));
}

#[test]
fn a_config_file_that_loads_again_leaves_the_footer() {
    let mut app = test_app();
    app.config_problems.set(
        BROKEN_CONFIG_FILE,
        BROKEN_CONFIG_ERROR.into(),
        BROKEN_CONFIG_CONSEQUENCE,
    );
    let _ = rendered(&mut app);
    assert!(has_status_hit(&app, StatusBarHitTarget::ConfigProblems));

    app.config_problems.clear(BROKEN_CONFIG_FILE);
    let _ = rendered(&mut app);

    assert!(!has_status_hit(&app, StatusBarHitTarget::ConfigProblems));
}

#[test]
fn the_press_that_dismisses_a_modal_does_not_act_on_what_is_under_it() {
    let mut app = test_app();
    let _ = rendered(&mut app);
    let mode_control = app
        .status_hits
        .iter()
        .find(|hit| hit.target == StatusBarHitTarget::Mode)
        .expect("the mode control should be on the status bar")
        .area;
    let mode = app.state.mode;
    app.help_modal.toggle();
    let _ = rendered(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        mode_control.x,
        mode_control.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        mode_control.x,
        mode_control.y,
    ));

    assert!(!app.help_modal.is_open(), "{LEFT_STANDING}");
    assert_eq!(app.state.mode, mode);
}

/// Toggling back is not a pending transition, it is no transition at all.
#[test]
fn toggling_back_before_sending_clears_the_pending_label() {
    let mut app = test_app();
    app.update(Msg::Key(key(KeyCode::Tab)));
    app.update(Msg::Key(key(KeyCode::Tab)));
    assert_eq!(&*app.mode_label().full, "[PLAN]");
}

/// The preview is the live feedback for the shortcut, so it has to draw without
/// ever standing between the next keystroke and the cycle.
#[test]
fn cycling_flashes_the_picker_without_capturing_keys() {
    let mut app = test_app();

    app.update(Msg::Key(kb::THINKING.to_key_event()));
    assert!(!app.thinking_picker.is_open(), "{FLASH_STOLE_KEYS}");
    assert_eq!(app.thinking_picker.selected_label(), Some(THINKING_MINIMAL));
    // The render is the point, and the one step no state assertion reaches:
    // drawing the preview off `is_open` would leave every other assertion here
    // passing against a blank screen.
    assert!(
        rendered(&mut app).contains(THINKING_TITLE),
        "{FLASH_NOT_DRAWN}"
    );

    app.update(Msg::Key(kb::THINKING.to_key_event()));

    assert_eq!(app.state.thinking, ThinkingConfig::Effort("low".into()));
    assert!(
        rendered(&mut app).contains(THINKING_TITLE),
        "{FLASH_NOT_DRAWN}"
    );
}

/// A preview that counted as a modal would blank the status-bar hover and
/// swallow every click behind it for a second.
#[test]
fn a_flash_does_not_count_as_a_modal_overlay() {
    let mut app = test_app();

    app.update(Msg::Key(kb::THINKING.to_key_event()));

    assert!(app.thinking_picker.is_visible(), "{FLASH_NOT_DRAWN}");
    assert!(!app.any_overlay_open(), "{FLASH_STOLE_KEYS}");
    assert!(!app.has_modal_overlay(), "{FLASH_STOLE_KEYS}");
}

#[test]
fn any_other_key_dismisses_the_flash() {
    let mut app = test_app();
    app.update(Msg::Key(kb::THINKING.to_key_event()));
    assert!(app.thinking_picker.is_visible(), "{FLASH_NOT_DRAWN}");

    app.update(Msg::Key(key(KeyCode::Char('x'))));

    assert!(!app.thinking_picker.is_visible(), "{FLASH_STOLE_KEYS}");
}

#[test_case(ANTHROPIC_PROVIDER ; "anthropic_model_without_a_fast_tier")]
#[test_case(OPENAI_PROVIDER ; "openai_model_without_a_fast_tier")]
fn fast_flashes_error_on_ineligible_model(slug: &str) {
    let mut app = test_app();
    app.state.model = caudra_providers::Model::from_spec(&listed_spec(slug, false)).unwrap();

    app.execute_command(cmd("/fast"), 0);
    assert!(!app.state.fast);
    assert_eq!(app.status_bar.flash_text(), Some(FAST_UNSUPPORTED_MSG));
}

#[test]
fn below_split_reserves_bottom_and_suppresses_input() {
    let mut app = test_app();
    let (msg_before, _b, _s, input_before, splits_before) = app.layout_geometry(TEST_AREA);
    assert!(
        splits_before.rect(caudra_lua::Split::Below).is_none(),
        "no split open yet"
    );
    assert!(input_before.height > 0, "input box visible before split");

    open_split_window(&mut app, caudra_lua::Split::Below);
    let (msg_after, _bottom, _s, input_after, splits_after) = app.layout_geometry(TEST_AREA);

    let band = splits_after
        .rect(caudra_lua::Split::Below)
        .expect("below split should reserve a bottom band");
    assert_eq!(
        band.height, SPLIT_EXTENT,
        "below band reserves the requested rows",
    );
    assert!(
        msg_after.height < msg_before.height,
        "chat must shrink to make room for the below split",
    );
    assert_eq!(
        input_after.height, 0,
        "input box is suppressed under a below split"
    );
}

#[test_case("/permissions"; "permissions_settings")]
#[test_case("/mcp"; "mcp_settings")]
fn pane_status_settings_are_not_user_blockers(command: &str) {
    let mut app = test_app();
    app.execute_command(cmd(command), 0);
    app.finish_permission_jobs();
    assert!(app.any_overlay_open());
    assert_eq!(app.pane_status().state, PaneState::Idle);
    app.status = Status::Streaming;
    assert_eq!(app.pane_status().state, PaneState::Working);
}

/// Herdr always showed an open login picker as blocked; the OSC 7501 status
/// now does too, since only the user can sign in.
#[test]
fn pane_status_login_waits_for_the_user() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.execute_command(cmd("/login"), 0);

    assert_eq!(
        app.pane_status(),
        PaneStatus {
            label: Some(LOGIN_BLOCKER.into()),
            ..PaneStatus::new(PaneState::Blocked(Some(BlockKind::Auth)))
        }
    );
}

#[test]
fn pane_status_work_carries_no_label() {
    let mut app = test_app();
    app.status = Status::Streaming;

    assert_eq!(app.pane_status(), PaneStatus::new(PaneState::Working));
}

#[test_case(false, PaneState::Idle; "passive_float")]
#[test_case(true, PaneState::Blocked(Some(BlockKind::Question)); "input_float")]
fn pane_status_float_attention(needs_input: bool, expected: PaneState) {
    let mut app = test_app();
    let buffer = Arc::new(SharedBuf::new());
    let config = FloatConfig {
        needs_input,
        ..Default::default()
    };
    let (event_tx, _event_rx) = flume::bounded(1);
    let (_command_tx, command_rx) = flume::bounded(1);
    app.float_mgr
        .open(buffer, config, true, event_tx, command_rx);
    assert_eq!(
        app.pane_status().state,
        expected,
        "{PROGRAM_STATUS_DECISION}"
    );
}

/// A project whose history is a round trip away must still answer the `#` on the
/// frame it was typed on, which is what the spinner is for.
#[test]
fn a_hash_typed_before_the_log_arrives_draws_a_spinner_and_then_the_list() {
    let mut app = test_app();

    app.update(Msg::Key(key(KeyCode::Char('#'))));

    assert!(app.commit_popup.is_loading(), "{COMMIT_POPUP_CLOSED}");
    assert!(!app.commit_popup.is_open(), "{COMMIT_LOADING_CAPTURES}");

    app.commit_reload = CommitReload::Idle;
    app.set_commit_index(commit_index());
    app.resync_dropdowns();
    app.commit_popup.settle();

    assert!(app.commit_popup.is_open(), "{COMMIT_POPUP_CLOSED}");
    assert!(!app.commit_popup.is_loading(), "{COMMIT_LOADING_LINGERED}");
}

const UNBOUND_CHORD_IS_ANNOUNCED: &str = "an unbound chord must say so rather than act on a typo";

#[test]
fn an_unbound_chord_flashes_and_types_nothing() {
    let mut app = test_app();
    app.update(Msg::Key(kb::LEADER.to_key_event()));

    let actions = app.update(Msg::Key(key(KeyCode::Char('ß'))));

    assert!(actions.is_empty());
    assert!(!app.which_key.is_armed(), "{LEADER_STAYS_ARMED}");
    assert_eq!(app.input_box.buffer.value(), "", "{CHORD_LEAKED}");
    assert!(
        app.status_bar
            .flash_text()
            .is_some_and(|text| text.contains(FLASH_NO_CHORD)),
        "{UNBOUND_CHORD_IS_ANNOUNCED}"
    );
}
