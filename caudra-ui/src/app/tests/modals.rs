use super::*;
use crate::components::link_modal::PHONE_LOADING;
use caudra_agent::secrets::scope::save_remembered;
use caudra_config::decisions::DecisionFeatures;
use caudra_storage::id::SpaceId;
use caudra_storage::secrets::load_remembered_secret;
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace, scoped};
use test_case::test_case;

const PEER_TOPICS_COMMAND: &str = "/topics subscribe ci.*";
const PAIR_PHONE: &str = "/pair-phone";
const WEB: &str = "/web";
const SETUP_PHONE: &str = "caudra mobile setup";
const QR_ROW: &str = "▄▄▀▀▄▄";

const PEER_TOPICS_ARGS: &str = "subscribe ci.*";

const PEER_GROUPS_COMMAND: &str = "/groups join builds";

const PEER_GROUPS_ARGS: &str = "join builds";

const PEER_MANAGER_TITLE: &str = "Peers";

const PEER_MANAGER_DRAFT: &str = "Preserve this unsent prompt.";

const PEER_MANAGER_PASTE: &str = "peer filter";

const PEER_MANAGER_IMAGE_PATH: &str = "/tmp/peer-manager-image.png";

const PEER_MANAGER_MESSAGE: &str = "amber-brook";

const PEER_MANAGER_ERROR: &str = "Peer manager test discovery failure";

const PEER_MANAGER_OPEN_COUNT: usize = 1;

const DECISIONS_TEST_MODEL: &str = "test-decision-model";

const REPORTED_PERMISSION_SECOND: &str = "physical-second";

const PROJECTION_CALL_ID: &str = "call-running";

const PROJECTION_TOOL: &str = "bash";

const PROJECTION_CALL_CLOSED: &str =
    "a call still running must stay open, not be answered with a stand-in";

const PROJECTION_PROMPT_REBUILT: &str = "the view must hold the prompt the run bound";

const PROJECTION_KEY_WRONG: &str = "the wire body must name the conversation's own cache";

const PROJECTION_OPTIONS_STALE: &str =
    "the wire body must carry the options the next message will, not the last run's";

const QUEUE_TEXT_OFFSET: u16 = 2;

const LEDGER_CWD: &str = "/home/dev/caudra";

const LIFETIME_IS_NOT_READ_UNTIL_ASKED_FOR: &str =
    "opening the session view must not touch the ledger";

const TITLE_SPEND_IS_RECORDED: &str = "a title costs real tokens and must not be dropped";

const TITLE_TEXT: &str = "Sqlite ledger work";

const TITLE_CONTEXT_SIZE: u32 = 1234;

const RETRY_SIBLING_TASK_ID: &str = "retry-sibling";

const MAIN_RETRY_WIPED: &str = "a subagent's event must not clear the main chat's backoff";

const MAIN_RETRY_STUCK: &str = "the main chat's own next event ends its backoff";

const SUBAGENT_RETRY_MISSING: &str = "a task's own chat must show the backoff it is waiting out";

const SUBAGENT_RETRY_LEAKED: &str = "a task's backoff is not the main conversation's";

const TASK_RETRY_NOT_NUDGED: &str = "a click on a task's countdown must cut that task's backoff";

const TASK_SWITCH_HELD: &str = "a running task must get the pick at its next request";

const BAR_CLAIMS_THE_COUNTDOWN: &str = "the bar borrows a countdown to draw, it does not own it";

const TASK_UNSTORED: &str = "a live task must reach the session record";

const TASK_UNRESTORED: &str = "a stored task must come back as a chat";

const LOGS_COMMAND: &str = "/logs";

const SINCE_CHANGELOG_TITLE: &str = "What's new since ";

const ALL_CHANGELOG_TITLE: &str = "Release notes - all";

const CHANGELOG_UNSETTLED: &str = "opening /changelog must settle the notes owed";

const DOCS_ADDRESS: &str = "permissions#modes";

const DOCS_QUERY: &str = "shell timeout";

const IMAGE_UNDER_MODAL: &str = "a paste into an open modal reached the composer behind it";

const COMPUTERS_COMMAND: &str = "/computers";

const STORAGE_COMMAND: &str = "/storage";

const STORAGE_ALL_COMMAND: &str = "/storage ALL";

const STORAGE_INVALID_COMMAND: &str = "/storage everything";

const MISSING_STORAGE_REFRESH: &str = "opening /storage must request a measurement";

const INITIAL_CONTEXT_PROVIDER: &str = "Initial context provider";

const UPDATED_CONTEXT_PROVIDER: &str = "Updated context provider";

const LEVEL_LEAKED: &str = "one model's depth must not follow the user onto another";

const LEVEL_LOST_ON_RETURN: &str = "returning to a model must restore the level chosen there";

#[test_case("a\rb\rc",       "a\nb\nc",      "[Pasted 3 lines] " ; "bare_cr")]
#[test_case("a\r\nb\r\nc",   "a\nb\nc",      "[Pasted 3 lines] " ; "crlf")]
#[test_case("a\r\nb\rc\nd",  "a\nb\nc\nd",   "[Pasted 4 lines] " ; "mixed")]
fn paste_normalizes_line_endings(input: &str, expected: &str, display: &str) {
    let mut app = test_app();
    app.update(Msg::Paste(input.into()));
    assert_eq!(app.input_box.buffer.value(), format!("{expected} "));
    assert_eq!(app.input_box.buffer.display_text(), display);
}

#[test]
fn hidden_paste_cannot_trigger_command_palette() {
    let mut app = test_app();
    app.update(Msg::Paste("/new\na\nb".into()));
    assert!(!app.command_palette.is_active());
}

#[test]
fn enter_edits_focused_paste_before_executing_palette_command() {
    let mut app = test_app();
    for character in "/goal ".chars() {
        app.update(Msg::Key(key(KeyCode::Char(character))));
    }
    app.update(Msg::Paste("a\nb\nc".into()));
    app.update(Msg::Key(key(KeyCode::Left)));
    app.update(Msg::Key(key(KeyCode::Left)));
    assert!(app.command_palette.is_active());

    assert!(app.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(app.paste_editor.is_open());
    assert!(app.state.goal.snapshot().is_none());
}

/// An empty paste is how a terminal hands over an image on the clipboard.
#[test_case(open_logs_modal, IMAGE_PATH_PASTE ; "path_into_logs")]
#[test_case(open_docs_modal, IMAGE_PATH_PASTE ; "path_into_docs")]
#[test_case(open_logs_modal, ""               ; "clipboard_into_logs")]
#[test_case(open_docs_modal, ""               ; "clipboard_into_docs")]
#[test_case(open_help_modal, IMAGE_PATH_PASTE ; "path_into_help")]
#[test_case(open_help_modal, ""               ; "clipboard_into_help")]
fn an_image_paste_into_a_modal_stays_out_of_the_composer(open: fn(&mut App), text: &str) {
    let mut app = test_app();
    open(&mut app);
    app.update(Msg::Paste(text.into()));
    assert!(app.image_paste_rx.is_empty(), "{IMAGE_UNDER_MODAL}");
    assert_eq!(app.input_box.buffer.value(), "", "{IMAGE_UNDER_MODAL}");
}

#[test]
fn typing_filters_palette() {
    let mut app = test_app();
    type_slash(&mut app);
    app.update(Msg::Key(key(KeyCode::Char('n'))));
    assert!(app.command_palette.is_active());

    app.update(Msg::Key(key(KeyCode::Char('z'))));
    assert!(!app.command_palette.is_active());
}

#[test]
fn ctrl_c_closes_palette() {
    let mut app = test_app();
    type_slash(&mut app);
    assert!(app.command_palette.is_active());

    app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert!(!app.command_palette.is_active());
}

/// Each turn bills at the rates of the model that ran it, subagent tiers
/// included, so the session total is the sum of what the turns recorded.
#[test]
fn session_cost_sums_what_each_model_recorded() {
    let mut app = streaming_app();
    app.update(main_turn());
    app.update(agent_msg(tool_start(TASK_ID, "task")));
    app.update(sub_turn_complete());

    let expected = MAIN_COST.unwrap() + SUB_COST.unwrap();
    assert_eq!(app.state.cost, Some(expected));
    let stored: f64 = app
        .state
        .session
        .usage_by_model()
        .values()
        .filter_map(|u| u.cost)
        .sum();
    assert_eq!(stored, expected);
}

const SIGMA_MISSING: &str = "the status bar must draw the session total";

/// `None` is what hides the cost, so an unpriced turn must leave the total
/// alone. `Some(0.0)` would advertise a free session.
#[test_case(None, None ; "unpriced_turns_only")]
#[test_case(MAIN_COST, MAIN_COST ; "priced_turn_after_an_unpriced_one")]
fn session_cost_counts_only_priced_turns(second: Option<f64>, expected: Option<f64>) {
    let mut app = streaming_app();
    // How an unpriced session opens; `session_state` covers the seeding.
    app.state.cost = None;
    app.update(agent_msg(turn_complete(MAIN_TOKENS, MAIN_MODEL, None)));

    app.update(agent_msg(turn_complete(MAIN_TOKENS, MAIN_MODEL, second)));

    assert_eq!(app.state.cost, expected);
}

const API_TURN_COST: f64 = 0.5;

const FREE_API_COST: f64 = 0.0;

/// A few cents of decision calls, billed through the API beside a subscription.
const DECISION_CENTS: f64 = 0.01;

const SUBSCRIBED_CHAT: Spent = (
    SUBSCRIPTION_TURN_COST,
    Billing::Subscription,
    LedgerPurpose::Chat,
);

const API_CHAT: Spent = (API_TURN_COST, Billing::Api, LedgerPurpose::Chat);

const FREE_API_CHAT: Spent = (FREE_API_COST, Billing::Api, LedgerPurpose::Chat);

const DECISION_CALLS: Spent = (DECISION_CENTS, Billing::Api, LedgerPurpose::Decision);

const SUBSCRIPTION_ON_BAR: &str = "\u{2248}$0.125";

const API_ON_BAR: &str = "$0.5";

const FREE_API_AND_SUBSCRIPTION_ON_BAR: &str = "$0 \u{2248}$0.125";

const DECISIONS_AND_SUBSCRIPTION_ON_BAR: &str = "$0.01 \u{2248}$0.125";

const SUBSCRIPTION_IN_USAGE: &str = "\u{2248}$0.125";

const API_IN_USAGE: &str = "$0.500";

const DECISIONS_AND_SUBSCRIPTION_IN_USAGE: &str = "$0.010\n\u{2248}$0.125";

const SPEND_LOST_ON_RESTART: &str = "reopening a session must keep what it recorded spending";

const SPEND_NOT_ON_SCREEN: &str = "the restored spend must be drawn where it was before";

const SPEND_NOT_ADDED_ONCE: &str = "a turn after reopening must add to the restored spend once";

/// Wide enough that `/usage` fits its session total without panning.
const USAGE_SCREEN_WIDTH: u16 = 200;

fn usage_screen(app: &mut App) -> String {
    app.execute_command(cmd("/usage"), 0);
    let screen = rendered_wide(app, USAGE_SCREEN_WIDTH);
    app.execute_command(cmd("/usage"), 0);
    screen
}

#[test_case(&[SUBSCRIBED_CHAT], SUBSCRIPTION_ON_BAR, SUBSCRIPTION_IN_USAGE, true ; "subscription_at_startup")]
#[test_case(&[SUBSCRIBED_CHAT], SUBSCRIPTION_ON_BAR, SUBSCRIPTION_IN_USAGE, false ; "subscription_loaded")]
#[test_case(&[API_CHAT], API_ON_BAR, API_IN_USAGE, true ; "api_at_startup")]
#[test_case(&[FREE_API_CHAT, SUBSCRIBED_CHAT], FREE_API_AND_SUBSCRIPTION_ON_BAR, SUBSCRIPTION_IN_USAGE, true ; "free_api_and_subscription_on_one_model")]
#[test_case(&[SUBSCRIBED_CHAT, FREE_API_CHAT], FREE_API_AND_SUBSCRIPTION_ON_BAR, SUBSCRIPTION_IN_USAGE, false ; "subscription_then_free_api_on_one_model")]
#[test_case(&[SUBSCRIBED_CHAT, DECISION_CALLS], DECISIONS_AND_SUBSCRIPTION_ON_BAR, DECISIONS_AND_SUBSCRIPTION_IN_USAGE, true ; "decision_cents_beside_a_subscription_at_startup")]
#[test_case(&[DECISION_CALLS, SUBSCRIBED_CHAT], DECISIONS_AND_SUBSCRIPTION_ON_BAR, DECISIONS_AND_SUBSCRIPTION_IN_USAGE, false ; "decision_cents_beside_a_subscription_loaded")]
fn restart_keeps_the_recorded_spend(turns: &[Spent], on_bar: &str, in_usage: &str, startup: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(app.state.session_mut(), Message::user("spend".into()));
    app.status = Status::Streaming;
    app.run_id = 1;
    for turn in turns {
        app.update(spent(turn));
    }
    let before = spend_shown(&app);
    let by_purpose = app.state.session.usage_by_purpose().clone();

    let (writer, mut app) = reopen(app, writer, &dir, startup);

    assert_eq!(spend_shown(&app), before, "{SPEND_LOST_ON_RESTART}");
    assert_eq!(
        app.state.session.usage_by_purpose(),
        &by_purpose,
        "{SPEND_LOST_ON_RESTART}"
    );
    let screen = rendered_wide(&mut app, SIGMA_BAR_WIDTH);
    assert!(
        screen.contains(on_bar),
        "{SPEND_NOT_ON_SCREEN}: {on_bar}\n{screen}"
    );
    let screen = usage_screen(&mut app);
    assert!(
        in_usage.lines().all(|amount| screen.contains(amount)),
        "{SPEND_NOT_ON_SCREEN}: {in_usage}\n{screen}"
    );

    app.update(billed_turn(SUBSCRIPTION_TURN_COST, Billing::Subscription));
    let grown = before[1].unwrap_or_default() + SUBSCRIPTION_TURN_COST;
    assert_eq!(
        app.state.subscription_cost,
        Some(grown),
        "{SPEND_NOT_ADDED_ONCE}"
    );
    assert_eq!(
        app.chats[0].subscription_cost,
        Some(grown),
        "{SPEND_NOT_ADDED_ONCE}"
    );
    let after = spend_shown(&app);

    let (writer, app) = reopen(app, writer, &dir, startup);

    assert_eq!(spend_shown(&app), after, "{SPEND_LOST_ON_RESTART}");
    drain_writer(app, writer);
}

/// The sigma the status bar draws once subagents split the bill is the session
/// total itself, so it cannot drift from what `/usage` sums. A narrow bar
/// sheds its spend slot, so this asks for a bar wide enough to still be
/// carrying it.
#[test]
fn status_bar_sigma_draws_the_session_cost() {
    let mut app = app_with_subagent();
    app.update(main_turn());
    app.update(sub_turn_complete());

    let total = app.state.cost.expect("both turns were priced");
    let sigma = format!("\u{03a3}${total:.3}");
    assert!(
        rendered_wide(&mut app, SIGMA_BAR_WIDTH).contains(&sigma),
        "{SIGMA_MISSING}: {sigma}"
    );
}

#[test]
fn a_level_typed_in_a_running_task_reaches_it() {
    let (mut app, _steer_tx, _steer_rx) = focused_task_composer();
    let control = ConversationControl::default();
    app.subagent_controls
        .insert(TASK_ID.into(), control.clone());
    let session_level = app.state.thinking.clone();

    type_and_submit(&mut app, &format!("/thinking {SWITCHED_LEVEL}"));

    let change = control.live.take_pending().expect(TASK_SWITCH_HELD);
    assert_eq!(
        change.thinking,
        Some(ThinkingConfig::Effort(SWITCHED_LEVEL.into()))
    );
    assert_eq!(app.state.thinking, session_level, "{TASK_PICK_LEAKED}");
}

#[test]
fn main_only_commands_still_run_from_the_main_composer() {
    let mut app = test_app();

    let actions = type_and_submit(&mut app, "/compact");

    assert!(actions.iter().any(|a| matches!(a, Action::Compact)));
}

#[test_case("/peers", |actions| matches!(actions, [Action::ListPeers]); "sessions")]
#[test_case("/messages", |actions| matches!(actions, [Action::PeerMessages(args)] if args.is_empty()); "held")]
#[test_case(PEER_TOPICS_COMMAND, |actions| matches!(actions, [Action::PeerTopics(args)] if args == PEER_TOPICS_ARGS); "topics")]
#[test_case("/topics", |actions| matches!(actions, [Action::PeerTopics(args)] if args.is_empty()); "topics_browse")]
#[test_case(PEER_GROUPS_COMMAND, |actions| matches!(actions, [Action::PeerGroups(args)] if args == PEER_GROUPS_ARGS); "groups")]
#[test_case("/groups", |actions| matches!(actions, [Action::PeerGroups(args)] if args.is_empty()); "groups_overview")]
fn peer_commands_leave_runtime_eligibility_to_the_event_loop(
    command: &str,
    expected: fn(&[Action]) -> bool,
) {
    let mut app = test_app();
    let actions = app.run_cmdline(command, 0).unwrap();
    assert!(expected(&actions));
    assert!(!app.peer_manager.is_open());
    assert!(app.state.session.messages().is_empty());
}

#[test_case(PeerView::Sessions; "sessions")]
#[test_case(PeerView::Held; "held")]
#[test_case(PeerView::Messages; "messages")]
fn peer_manager_is_modal_and_replaces_browse_overlays(view: PeerView) {
    let mut app = test_app();
    app.input_box.set_input(PEER_MANAGER_DRAFT.into());
    app.help_modal.toggle();
    app.which_key.arm();
    app.automatic_wakes_suppressed = true;
    app.open_peer_manager(view);

    assert!(app.peer_manager.is_open());
    assert!(app.any_overlay_open());
    assert!(app.has_modal_overlay());
    assert!(!app.composer_holds_keys());
    assert!(!app.help_modal.is_open());
    assert!(!app.which_key.is_armed());
    assert_eq!(
        app.overlays()
            .iter()
            .filter(|overlay| overlay.is_open())
            .count(),
        PEER_MANAGER_OPEN_COUNT
    );
    assert!(rendered(&mut app).contains(PEER_MANAGER_TITLE));
    assert_eq!(app.input_box.buffer.value(), PEER_MANAGER_DRAFT);
    assert!(app.automatic_wakes_suppressed);
}

#[test_case(PeerView::Sessions, false, PEER_MANAGER_PASTE; "sessions_navigation")]
#[test_case(PeerView::Sessions, true, PEER_MANAGER_PASTE; "sessions_filter")]
#[test_case(PeerView::Held, false, PEER_MANAGER_PASTE; "held_navigation")]
#[test_case(PeerView::Held, true, PEER_MANAGER_PASTE; "held_filter")]
#[test_case(PeerView::Messages, false, PEER_MANAGER_PASTE; "messages_navigation")]
#[test_case(PeerView::Messages, true, PEER_MANAGER_PASTE; "messages_filter")]
#[test_case(PeerView::Sessions, false, ""; "empty_clipboard")]
#[test_case(PeerView::Sessions, true, PEER_MANAGER_IMAGE_PATH; "image_path_filter")]
fn peer_manager_captures_paste_before_the_hidden_prompt_and_image_detection(
    view: PeerView,
    filtering: bool,
    text: &str,
) {
    let mut app = test_app();
    app.input_box.set_input(PEER_MANAGER_DRAFT.into());
    app.open_peer_manager(view);
    rendered(&mut app);
    if filtering {
        assert!(app.update(Msg::Key(key(KeyCode::Char('/')))).is_empty());
    }
    assert!(app.update(Msg::Paste(text.into())).is_empty());
    assert!(app.peer_manager.is_open());
    assert_eq!(app.input_box.buffer.value(), PEER_MANAGER_DRAFT);
    assert!(app.image_paste_rx.is_empty());
    assert!(app.input_box.pending_images().is_empty());
    if filtering {
        assert!(rendered(&mut app).contains(text));
    }
    app.route_text_paste(PEER_MANAGER_PASTE);
    assert_eq!(app.input_box.buffer.value(), PEER_MANAGER_DRAFT);
}

#[test_case(false, KeyFocus::Composer; "escape_to_composer")]
#[test_case(false, KeyFocus::Transcript; "escape_to_transcript")]
#[test_case(true, KeyFocus::Composer; "close_all_to_composer")]
fn closing_peer_manager_preserves_prompt_and_focus(close_all: bool, focus: KeyFocus) {
    let mut app = test_app();
    app.input_box.set_input(PEER_MANAGER_DRAFT.into());
    app.key_focus = focus;
    app.open_peer_manager(PeerView::Sessions);
    rendered(&mut app);
    if close_all {
        app.close_all_overlays();
    } else {
        assert!(app.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    }
    assert!(!app.peer_manager.is_open());
    assert!(!app.any_overlay_open());
    assert_eq!(app.input_box.buffer.value(), PEER_MANAGER_DRAFT);
    assert_eq!(app.key_focus, focus);
    assert_eq!(app.composer_holds_keys(), focus == KeyFocus::Composer);
    assert_eq!(app.exit_request, ExitRequest::None);
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
#[test_case(KeyEventKind::Release; "release")]
fn peer_manager_owns_keys_instead_of_the_hidden_prompt(kind: KeyEventKind) {
    let mut app = test_app();
    app.input_box.set_input(PEER_MANAGER_DRAFT.into());
    app.open_peer_manager(PeerView::Sessions);
    rendered(&mut app);
    for event in [
        key(KeyCode::Char('z')),
        key(KeyCode::Enter),
        kb::HELP.to_key_event(),
        kb::LEADER.to_key_event(),
        kb::EXIT.to_key_event(),
    ] {
        assert!(dispatch_reported_key(&mut app, event, kind).is_empty());
    }
    assert_eq!(app.input_box.buffer.value(), PEER_MANAGER_DRAFT);
    assert!(app.peer_manager.is_open());
    assert!(!app.which_key.is_armed());
    assert!(!app.help_modal.is_open());
    assert_eq!(app.exit_request, ExitRequest::None);
}

#[test_case(MouseEventKind::Down(MouseButton::Middle); "middle_click")]
#[test_case(MouseEventKind::Down(MouseButton::Right); "right_click")]
#[test_case(MouseEventKind::Drag(MouseButton::Left); "drag")]
#[test_case(MouseEventKind::Up(MouseButton::Left); "release")]
#[test_case(MouseEventKind::Moved; "hover")]
#[test_case(MouseEventKind::ScrollUp; "wheel_up")]
#[test_case(MouseEventKind::ScrollDown; "wheel_down")]
#[test_case(MouseEventKind::ScrollLeft; "pan_left")]
#[test_case(MouseEventKind::ScrollRight; "pan_right")]
fn peer_manager_owns_pointer_events_outside_its_surface(kind: MouseEventKind) {
    let mut app = test_app();
    app.input_box.set_input(PEER_MANAGER_DRAFT.into());
    app.open_peer_manager(PeerView::Sessions);
    rendered(&mut app);
    app.chats[0].restore_scroll(OVERLAY_SEED_SCROLL, false);
    let (column, row) = OUTSIDE_MODAL;
    assert!(app.update(mouse_event(kind, column, row)).is_empty());
    assert!(
        app.update(Msg::Scroll {
            column,
            row,
            delta: EDGE_SCROLL_LINES
        })
        .is_empty()
    );
    assert_eq!(app.chats[0].scroll_top(), OVERLAY_SEED_SCROLL);
    assert!(!app.chats[0].auto_scroll());
    assert!(app.peer_manager.is_open());
    assert!(app.selection_state.is_none());
    assert!(app.autoscroll.is_none());
    assert_eq!(app.input_box.buffer.value(), PEER_MANAGER_DRAFT);
}

#[test]
fn peer_manager_discovery_cadence_and_reset_use_the_overlay_registry() {
    let mut app = app_without_splash();
    app.open_peer_manager(PeerView::Sessions);
    app.peer_manager.start_discovery();
    assert_eq!(app.cadence(), app.peer_manager.cadence());
    assert_eq!(app.cadence(), Cadence::PENDING);
    app.peer_manager.set_sessions(Ok(Vec::new()));
    assert_eq!(app.cadence(), Cadence::IDLE);
    app.peer_manager.start_discovery();
    assert_eq!(app.cadence(), Cadence::PENDING);
    app.close_all_overlays();
    assert_eq!(app.cadence(), Cadence::IDLE);
    app.open_peer_manager(PeerView::Held);
    app.reset_ui_chrome();
    assert!(!app.peer_manager.is_open());
}

#[test]
fn peer_manager_operational_actions_are_handed_to_the_event_loop() {
    let mut app = test_app();
    app.open_peer_manager(PeerView::Sessions);
    assert!(matches!(
        &app.handle_peer_manager_action(PeerManagerAction::Refresh)[..],
        [Action::RefreshPeers]
    ));
    assert!(matches!(
        &app.handle_peer_manager_action(PeerManagerAction::Review(PEER_MANAGER_MESSAGE.into()))[..],
        [Action::ReviewPeerMessage(message)] if message == PEER_MANAGER_MESSAGE
    ));
    assert!(matches!(
        &app.handle_peer_manager_action(PeerManagerAction::SetInbound(InboundPolicy::Hold))[..],
        [Action::SetPeerInbound(InboundPolicy::Hold)]
    ));
    assert!(matches!(
        &app.handle_peer_manager_action(PeerManagerAction::Subscribe(
            SubscriptionChange::Broadcasts(true)
        ))[..],
        [Action::PeerSubscribe(SubscriptionChange::Broadcasts(true))]
    ));
    assert!(app.peer_manager.is_open());
    assert!(app.state.session.messages().is_empty());
}

#[test]
fn a_permission_prompt_suppresses_peer_manager_without_discarding_it() {
    let mut app = test_app();
    app.open_peer_manager(PeerView::Sessions);
    app.peer_manager.set_error(PEER_MANAGER_ERROR.into());
    assert!(rendered(&mut app).contains(PEER_MANAGER_ERROR));
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    let screen = rendered(&mut app);
    assert!(screen.contains(PERMISSION_TITLE));
    assert!(!screen.contains(PEER_MANAGER_ERROR));
    assert!(app.update(Msg::Key(kb::REFRESH.to_key_event())).is_empty());
    assert!(app.peer_manager.is_open());
    app.permission_prompt.close();
    assert!(rendered(&mut app).contains(PEER_MANAGER_ERROR));
}

#[test_case("/link off", false; "off")]
#[test_case("/link on", true; "on")]
fn linking_commands_are_native_actions(command: &str, enabled: bool) {
    use crate::LinkCommand;

    let mut app = test_app();
    app.features = FeatureFlags::NONE;
    let actions = type_and_submit(&mut app, command);
    assert!(
        matches!(actions.as_slice(), [Action::Link(LinkCommand::Enabled(actual))] if *actual == enabled)
    );
    assert!(app.state.session.messages().is_empty());
}

#[test_case("/move-to-server", Some(ReleaseWhen::Idle); "idle")]
#[test_case("/move-to-server now", Some(ReleaseWhen::Now); "now")]
#[test_case("/move-to-server later", None; "unknown_word")]
fn moving_to_the_server_waits_for_idle_unless_told_now(command: &str, when: Option<ReleaseWhen>) {
    let mut app = test_app();
    let actions = app.execute_command(cmd(command), 0);
    match when {
        Some(expected) => assert!(
            matches!(actions.as_slice(), [Action::MoveToServer(actual)] if *actual == expected)
        ),
        None => {
            assert!(actions.is_empty());
            assert_eq!(app.status_bar.flash_text(), Some(MOVE_TO_SERVER_USAGE));
        }
    }
}

#[test]
fn web_is_a_builtin_the_palette_offers_and_opens_the_web_ui() {
    let mut app = test_app();
    assert!(BUILTIN_COMMANDS.iter().any(|command| command.name == WEB));
    assert!(
        app.command_palette
            .rows(false)
            .into_iter()
            .any(|row| row.name == WEB)
    );
    assert!(matches!(
        type_and_submit(&mut app, WEB).as_slice(),
        [Action::OpenWeb]
    ));
}

#[test_case(None, SETUP_PHONE; "no_server")]
#[test_case(Some(QR_ROW), QR_ROW; "server_qr")]
fn pair_phone_shows_the_code_or_setup_in_a_modal(code: Option<&str>, expected: &str) {
    let mut app = test_app();
    assert!(matches!(
        type_and_submit(&mut app, PAIR_PHONE).as_slice(),
        [Action::PairPhone]
    ));
    assert!(rendered_wide(&mut app, LINK_WIDTH).contains(PHONE_LOADING));
    app.finish_phone_pairing(code.map(str::to_owned));
    assert!(rendered_wide(&mut app, LINK_WIDTH).contains(expected));
    app.link_modal.close();
    app.finish_phone_pairing(Some(QR_ROW.to_owned()));
    assert!(!app.link_modal.is_open());
}

#[test]
fn an_open_link_modal_follows_the_status_and_closes_with_linking() {
    use crate::components::link_modal::{LinkCondition, LinkStatus, PRIVATE_TAB};

    let mut app = linked_app();
    app.open_link_modal();
    let mut status = app.status_bar.link().unwrap().clone();
    status.condition = LinkCondition::Off;
    app.set_link_status(Some(LinkStatus {
        private: true,
        ..status
    }));
    let screen = rendered_wide(&mut app, LINK_WIDTH);
    assert!(screen.contains("ADE · off"), "{screen}");
    assert!(screen.contains(PRIVATE_TAB), "{screen}");
    app.set_link_status(None);
    assert!(!app.link_modal.is_open());
}

#[test]
fn link_status_without_linking_flashes_instead_of_opening() {
    use crate::components::link_modal::LINK_UNAVAILABLE;

    let mut app = test_app();
    assert!(type_and_submit(&mut app, "/link").is_empty());
    assert!(!app.link_modal.is_open());
    assert_eq!(app.status_bar.flash_text(), Some(LINK_UNAVAILABLE));
}

#[test_case("https://example.invalid/#code=one-time-secret"; "code_fragment")]
#[test_case("https://example.invalid/#v=1&id=id&secret=one-time-secret&hub=key"; "wire_invitation_fragment")]
fn pairing_commands_keep_the_invitation_out_of_history_and_chat(invitation: &str) {
    use crate::LinkCommand;

    let mut app = test_app();
    let actions = type_and_submit(&mut app, &format!("/link {invitation}"));
    assert!(
        matches!(actions.as_slice(), [Action::Link(LinkCommand::Pair(actual))] if actual == invitation)
    );
    assert!(app.input_box.history().is_empty());
    assert_eq!(app.main_chat().message_count(), 0);
    assert!(app.state.session.messages().is_empty());
}

const OVERLAY_BLOCKED_KEYS: &[KeyEvent] = &[
    kb::EXIT.to_key_event(),
    kb::SCROLL_HALF_UP.to_key_event(),
    kb::PAGE_UP.to_key_event(),
    kb::PAGE_DOWN.to_key_event(),
    kb::DOC_TOP.to_key_event(),
    kb::DOC_BOTTOM.to_key_event(),
    kb::HELP.to_key_event(),
];

fn open_help(app: &mut App) {
    app.help_modal.toggle();
}

fn focus_queue(app: &mut App) {
    app.active_chat = 0;
    app.status = Status::Streaming;
    app.run_id = 1;
    app.queue_and_notify(queued_msg("q"));
    app.queue.set_focus_at(0);
}

/// Off both ends of the document so every blocked key would visibly move it:
/// the top and half-page binds clamp it to 0, and unpinning is observable.
const OVERLAY_SEED_SCROLL: u32 = 5;

#[test_case(open_help as fn(&mut App) ; "help_modal")]
#[test_case(open_search               ; "search_modal")]
#[test_case(open_peer_manager         ; "peer_manager")]
#[test_case(focus_queue               ; "queue_focus")]
fn overlay_blocks_ctrl_shortcuts(setup: fn(&mut App)) {
    let mut app = app_with_subagent();
    setup(&mut app);
    let before = app.active_chat;
    app.chats[before].restore_scroll(OVERLAY_SEED_SCROLL, false);

    for k in OVERLAY_BLOCKED_KEYS {
        app.update(Msg::Key(*k));
    }

    assert_eq!(
        app.active_chat, before,
        "active_chat changed through overlay"
    );
    assert_eq!(
        app.chats[app.active_chat].scroll_top(),
        OVERLAY_SEED_SCROLL,
        "scroll changed through overlay"
    );
    assert!(
        !app.chats[app.active_chat].auto_scroll(),
        "auto-scroll re-armed through overlay"
    );
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_none());
}

const MCP_PROMPT_SERVER_NAME: &str = "review:diff";

const MCP_PROMPT_ARGS: &str = "main";

const MCP_PROMPT_BODY: &str = "Review the diff against main.";

const MCP_BOUND_MSG: &str = "an MCP prompt must be bound to the message the agent records";

/// The agent records the prompt's own messages first and then the command the
/// user typed, which is the text the bubble shows.
#[test]
fn an_mcp_prompt_is_bound_to_the_message_the_agent_records() {
    let (_temp, _, _, mut app) = tempdir_app();
    app.command_palette = CommandPalette::new(
        Arc::from([]),
        McpSnapshotReader::from_snapshot(McpSnapshot {
            infos: Vec::new(),
            prompts: vec![McpPromptInfo {
                display_name: MCP_PROMPT_SERVER_NAME.into(),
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
    let actions = app.execute_mcp_prompt(&format!("/{MCP_PROMPT_SERVER_NAME}"), MCP_PROMPT_ARGS);
    let input = sent_input(&actions);
    let items = crate::history_items(&[
        Message::user(MCP_PROMPT_BODY.into()),
        Message::user(input.message.clone()),
    ]);
    publish_history(&mut app, items.clone());

    app.checkpoint_with(Duration::ZERO);

    assert_eq!(
        main_chat_sources(&mut app),
        [Some(DisplaySource::User(items[1].id))],
        "{MCP_BOUND_MSG}"
    );
}

#[test_case(Rect::new(0, 2, 80, 20), (10, 12), (10, 1),  Some(EDGE_SCROLL_LINES)  ; "top_edge")]
#[test_case(Rect::new(0, 2, 80, 20), (10, 10), (10, 22), Some(-EDGE_SCROLL_LINES) ; "bottom_edge")]
#[test_case(Rect::new(0, 2, 80, 20), (10, 10), (20, 15), None                     ; "middle_no_scroll")]
fn edge_scroll_direction(zone: Rect, down: (u16, u16), drag: (u16, u16), expected: Option<i32>) {
    let mut app = test_app();
    set_zone(&mut app, SelectionZone::Messages, zone);
    app.active_chat().scroll_to_top();

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        down.0,
        down.1,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        drag.0,
        drag.1,
    ));

    let state = app.selection_state.as_ref().unwrap();
    let edge_dir = match state {
        SelectionState::Dragging { edge_scroll, .. } => edge_scroll.as_ref().map(|es| es.dir),
        _ => None,
    };
    assert_eq!(edge_dir, expected);
}

/// `/usage` spawns a detached fetch that stores its answer with nothing
/// listening, so an unpolled modal sits on `Loading` until the user presses
/// some unrelated key.
#[test]
fn usage_quota_arriving_in_the_background_owes_a_frame() {
    let mut app = test_app();
    app.execute_command(cmd("/usage"), 0);
    let slot = Arc::clone(&app.usage_slot);

    assert_owes_one_frame(&mut app, || {
        slot.store(Some(Arc::new(UsageFetchState::Loading { last: None })));
    });
}

/// The viewer is where a profile switch now starts, so its footer has to reach
/// the picker the command used to open directly.
#[test]
fn the_system_prompt_viewer_hands_off_to_the_profile_picker() {
    let mut app = test_app();
    app.execute_command(cmd("/system-prompt"), 0);
    app.update(Msg::Key(key(KeyCode::Char('p'))));

    assert!(!app.system_prompt_modal.is_open());
    assert!(app.prompt_profile_picker.is_open());
}

/// Before the agent binds a prompt no request exists, and the modal says so
/// rather than refusing to open.
#[test]
fn projection_before_a_prompt_is_bound_opens_on_a_notice() {
    let mut app = test_app();
    open_projection_modal(&mut app);

    assert!(app.projection_modal.is_open());
    assert!(app.projection_modal.projection().is_none());
    assert!(rendered(&mut app).contains(PROJECTION_UNPREPARED));
}

/// The next request carries whatever the trailing turn's calls return, so a
/// call still running is shown open rather than repaired with a placeholder.
#[test]
fn projection_holds_the_bound_prompt_and_leaves_a_running_call_open() {
    let mut app = btw_ready_app();
    let running = Message {
        role: Role::Assistant,
        content: vec![ContentBlock::tool_use(
            PROJECTION_CALL_ID,
            PROJECTION_TOOL,
            serde_json::json!({}),
        )],
        ..Default::default()
    };
    let history = [Message::user(PROJECTION_QUESTION.into()), running];
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::history_items(&history),
    ))));
    app.state.fast = true;

    open_projection_modal(&mut app);

    let projection = app.projection_modal.projection().unwrap();
    let bound = app.btw_prompt.as_ref().unwrap().load_full();
    assert_eq!(
        projection.opts,
        RequestOptions {
            thinking: app.state.thinking.clone(),
            fast: true,
            ..RequestOptions::default()
        },
        "{PROJECTION_OPTIONS_STALE}"
    );
    assert!(!bound.opts.fast, "{PROJECTION_OPTIONS_STALE}");
    assert!(
        Arc::ptr_eq(&projection.prompt, &bound),
        "{PROJECTION_PROMPT_REBUILT}"
    );
    assert_eq!(
        projection.messages.len(),
        history.len(),
        "{PROJECTION_CALL_CLOSED}"
    );
    assert_eq!(projection.running_calls, 1, "{PROJECTION_CALL_CLOSED}");
    assert_eq!(
        projection.cache_key,
        CacheKey::session(&SessionRef::from(app.state.session.id)),
        "{PROJECTION_KEY_WRONG}"
    );
}

#[test]
fn open_context_modal_repaints_once_and_renders_the_watched_snapshot() {
    let mut app = app_without_splash();
    let store = ContextStore::new();
    let publisher = store.publisher(ContextKey::Main);
    let mut initial = current_context_snapshot(&app);
    initial.model.provider_display_name = INITIAL_CONTEXT_PROVIDER.into();
    publisher.publish(initial);
    app.context_store = Some(store);
    app.execute_command(cmd(CONTEXT_COMMAND), 0);

    let initial_frame = rendered(&mut app);
    assert!(initial_frame.contains(INITIAL_CONTEXT_PROVIDER));
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");

    let mut updated = current_context_snapshot(&app);
    updated.model.provider_display_name = UPDATED_CONTEXT_PROVIDER.into();
    publisher.publish(updated);

    let before_poll = rendered(&mut app);
    assert!(before_poll.contains(INITIAL_CONTEXT_PROVIDER));
    assert!(!before_poll.contains(UPDATED_CONTEXT_PROVIDER));
    assert_eq!(app.tick(), Dirty::YES, "{OWED}");

    let after_poll = rendered(&mut app);
    assert!(!after_poll.contains(INITIAL_CONTEXT_PROVIDER));
    assert!(after_poll.contains(UPDATED_CONTEXT_PROVIDER));
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
}

#[test]
fn the_logs_command_opens_the_modal_and_esc_closes_it() {
    let mut app = app_without_splash();
    app.execute_command(cmd(LOGS_COMMAND), 0);
    assert!(app.logs_modal.is_open());

    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.logs_modal.is_open(), "{LEFT_STANDING}");
}

#[test]
fn a_closed_logs_modal_never_owes_a_repaint() {
    let mut app = app_without_splash();
    app.execute_command(cmd(LOGS_COMMAND), 0);
    app.logs_modal.close();
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
}

#[test_case(DOCS_ADDRESS, false ; "an_address_opens_the_reader")]
#[test_case(DOCS_QUERY, true ; "other_words_open_the_search")]
fn the_docs_command_opens_where_its_argument_points(args: &str, searching: bool) {
    let mut app = app_without_splash();
    app.execute_command(
        ParsedCommand {
            name: DOCS_COMMAND.into(),
            args: args.into(),
        },
        0,
    );
    assert!(app.docs_modal.is_open());
    assert_eq!(app.docs_modal.text_input_active(), searching);
}

#[test]
fn the_changelog_command_shows_what_is_new_since_the_last_release_and_settles_it() {
    let (_tmp, dir, _writer, mut app) = tempdir_app();
    changelog::on_start(&dir, changelog_fixture::MIDDLE, false).unwrap();
    app.prefs.start_changelog(false).unwrap();

    open_changelog(&mut app, "");

    let screen = rendered(&mut app);
    let title = format!("{SINCE_CHANGELOG_TITLE}{}", changelog_fixture::MIDDLE);
    assert!(screen.contains(&title), "{screen}");
    prefs::flushed().recv().unwrap();
    assert!(
        !changelog::read(&dir).unwrap().pending,
        "{CHANGELOG_UNSETTLED}"
    );
}

#[test_case("all", true ; "all_opens_every_release")]
#[test_case("everything", false ; "other_words_flash_the_usage")]
fn the_changelog_command_takes_only_all(args: &str, opens: bool) {
    let mut app = test_app();
    open_changelog(&mut app, args);
    assert_eq!(
        app.status_bar.flash_text(),
        (!opens).then_some(CHANGELOG_USAGE)
    );
    let screen = rendered(&mut app);
    assert_eq!(app.changelog_modal.is_open(), opens);
    assert_eq!(screen.contains(ALL_CHANGELOG_TITLE), opens, "{screen}");
}

/// The first link is the newest release's GitHub page, then the notes' own.
#[test_case(&[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter], None ; "a_docs_link_opens_the_docs")]
#[test_case(&[KeyCode::Tab, KeyCode::Tab, KeyCode::Tab, KeyCode::Enter], Some(changelog_fixture::EXTERNAL_LINK) ; "another_link_opens_the_browser")]
fn a_link_in_the_release_notes_opens_where_it_leads(keys: &[KeyCode], browser: Option<&str>) {
    let mut app = test_app();
    open_changelog(&mut app, "all");
    let _ = rendered(&mut app);

    let actions: Vec<_> = keys
        .iter()
        .flat_map(|&code| app.update(Msg::Key(key(code))))
        .collect();

    match browser {
        Some(url) => assert!(matches!(&actions[..], [Action::OpenUrl(target)] if target == url)),
        None => assert!(actions.is_empty()),
    }
    assert_eq!(app.docs_modal.is_open(), browser.is_none());
    assert!(
        app.changelog_modal.is_open(),
        "{CHANGELOG_CLOSED_UNDER_DOCS}"
    );
}

#[test]
fn closing_notes_that_opened_on_their_own_says_how_to_read_them_again() {
    let mut app = test_app();
    app.open_changelog_after_update(Some(changelog_fixture::OLDEST.to_owned()));
    assert!(app.changelog_modal.is_open());

    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.changelog_modal.is_open());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(changelog_modal::REOPEN_HINT)
    );
}

const CHANGELOG_CLOSED_UNDER_DOCS: &str = "the release notes must stay open under the docs";

const BADGE_MISSING: &str = "a modal that links to the docs must draw its `?`";

const OPENER_CLOSED: &str = "the modal the docs opened over must stay open beneath them";

const DOCS_NOT_OPENED: &str = "the `?` or F1 must open the docs";

const DOCS_NOT_ON_TOP: &str = "the docs must be the topmost modal, with no `?` of their own";

const DOCS_KEPT_OPEN: &str = "Esc or a click outside must close the docs";

fn badge(app: &mut App) -> Rect {
    let _ = rendered(app);
    app.docs_badge.expect(BADGE_MISSING).1
}

#[test_case(open_usage_modal   ; "usage")]
#[test_case(open_context_modal ; "context")]
#[test_case(open_tools_modal   ; "tools")]
#[test_case(open_computers_modal ; "computers")]
#[test_case(open_spaces_modal  ; "spaces")]
#[test_case(open_help_modal    ; "help")]
fn the_docs_badge_opens_the_docs_above_the_modal_until_esc(open: fn(&mut App)) {
    let mut app = app_without_splash();
    open(&mut app);
    let opener = app.overlays().iter().position(|overlay| overlay.is_open());
    let area = badge(&mut app);

    let actions = click_at(&mut app, area);

    assert!(actions.is_empty());
    assert!(app.docs_modal.is_open(), "{DOCS_NOT_OPENED}");
    let _ = rendered(&mut app);
    assert_eq!(app.docs_badge, None, "{DOCS_NOT_ON_TOP}");

    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.docs_modal.is_open(), "{DOCS_KEPT_OPEN}");
    let open_now = app.overlays().iter().position(|overlay| overlay.is_open());
    assert_eq!(open_now, opener, "{OPENER_CLOSED}");
    let _ = badge(&mut app);
}

const USAGE_RELOAD_HINT: usize = 0;

const USAGE_SCOPE_HINT: usize = 1;

const TOOLS_SCOPE_HINT: usize = 0;

const TITLE_HINT_IGNORED: &str = "a click on a title hint must do what its key does";

const TITLE_HINT_UNDER_BADGE: &str = "a title hint must never share cells with the docs `?`";

#[test]
fn a_click_on_the_usage_reload_hint_reloads_as_ctrl_r_does() {
    let mut app = app_without_splash();
    open_usage_modal(&mut app);
    let _ = rendered(&mut app);

    let hit = app.usage_modal.title_hit(USAGE_RELOAD_HINT);
    let actions = click_at(&mut app, hit);

    assert!(
        matches!(&actions[..], [Action::RefreshUsage]),
        "{TITLE_HINT_IGNORED}"
    );
}

#[test]
fn a_click_on_the_usage_scope_hint_loads_the_scope_it_moves_to() {
    let mut app = app_without_splash();
    open_usage_modal(&mut app);
    for scope in [UsageScope::Project, UsageScope::Lifetime] {
        let _ = rendered(&mut app);
        let hit = app.usage_modal.title_hit(USAGE_SCOPE_HINT);
        click_at(&mut app, hit);
        assert_eq!(app.usage_modal.scope(), scope, "{TITLE_HINT_IGNORED}");
    }
    assert!(app.project_usage.is_some(), "{TITLE_HINT_IGNORED}");
    assert!(app.lifetime_usage.is_some(), "{TITLE_HINT_IGNORED}");
}

#[test]
fn a_click_on_the_tools_scope_hint_reads_the_scope_it_moves_to() {
    let mut app = app_without_splash();
    open_tools_modal(&mut app);
    for scope in [ToolsScope::Session, ToolsScope::Project] {
        let _ = rendered(&mut app);
        let hit = app.tools_modal.title_hit(TOOLS_SCOPE_HINT);
        click_at(&mut app, hit);
        assert_eq!(app.tools_modal.scope(), scope, "{TITLE_HINT_IGNORED}");
    }
    assert!(app.tool_stats.is_some(), "{TITLE_HINT_IGNORED}");
}

#[test_case(open_usage_modal, 2, 80  ; "usage_narrow")]
#[test_case(open_usage_modal, 2, 160 ; "usage_wide")]
#[test_case(open_tools_modal, 1, 80  ; "tools_narrow")]
#[test_case(open_tools_modal, 1, 160 ; "tools_wide")]
fn title_hints_keep_clear_of_the_docs_badge(open: fn(&mut App), hints: usize, width: u16) {
    let mut app = app_without_splash();
    open(&mut app);
    let _ = rendered_wide(&mut app, width);
    let (_, badge) = app.docs_badge.expect(BADGE_MISSING);
    for index in 0..hints {
        let hit = match app.usage_modal.is_open() {
            true => app.usage_modal.title_hit(index),
            false => app.tools_modal.title_hit(index),
        };
        assert!(!hit.is_empty(), "{TITLE_HINT_IGNORED}");
        assert!(!hit.intersects(badge), "{TITLE_HINT_UNDER_BADGE}");
    }
}

#[test]
fn a_click_outside_the_stacked_docs_closes_only_the_docs() {
    let mut app = app_without_splash();
    open_usage_modal(&mut app);
    let area = badge(&mut app);
    click_at(&mut app, area);
    let _ = rendered(&mut app);

    click_at(&mut app, Rect::new(0, 0, 1, 1));

    assert!(!app.docs_modal.is_open(), "{DOCS_KEPT_OPEN}");
    assert!(app.usage_modal.is_open(), "{OPENER_CLOSED}");
}

#[test]
fn f1_opens_the_docs_of_the_modal_on_top() {
    let mut app = app_without_splash();
    open_usage_modal(&mut app);
    let _ = badge(&mut app);

    app.update(Msg::Key(kb::HELP.to_key_event()));

    assert!(app.docs_modal.is_open(), "{DOCS_NOT_OPENED}");
    assert!(app.usage_modal.is_open(), "{OPENER_CLOSED}");
    assert!(!app.help_modal.is_open());
}

#[test_case(true  ; "closes_help")]
#[test_case(false ; "opens_help_over_no_modal")]
fn f1_keeps_toggling_help(help_open: bool) {
    let mut app = app_without_splash();
    if help_open {
        open_help_modal(&mut app);
    }
    let _ = rendered(&mut app);

    app.update(Msg::Key(kb::HELP.to_key_event()));

    assert_eq!(app.help_modal.is_open(), !help_open);
    assert!(!app.docs_modal.is_open());
}

const HELP_FOOTER_MISSING: &str = "the help footer must offer /docs";

const DOCS_UNOPENED: &str = "a click on /docs in the help footer must open the docs";

const HELP_KEPT_KEYS: &str = "help keeps every key, so it must close for the docs to be read";

const PRESS_SWEPT: &str = "a press on a footer control must not start a sweep";

#[test]
fn a_click_on_docs_in_the_help_footer_opens_the_docs() {
    let mut app = app_without_splash();
    app.help_modal.toggle();
    let _ = rendered(&mut app);
    let hit = app.help_modal.footer_hit(HelpTarget::Command(DOCS_COMMAND));
    assert!(!hit.is_empty(), "{HELP_FOOTER_MISSING}");

    let actions = click_at(&mut app, hit);

    assert!(actions.is_empty());
    assert!(app.docs_modal.is_open(), "{DOCS_UNOPENED}");
    assert!(!app.help_modal.is_open(), "{HELP_KEPT_KEYS}");
    assert!(app.selection_state.is_none(), "{PRESS_SWEPT}");
}

#[test]
fn hidden_context_modal_does_not_repaint_for_publications() {
    let mut app = app_without_splash();
    let store = ContextStore::new();
    let publisher = store.publisher(ContextKey::Main);
    publisher.publish(current_context_snapshot(&app));
    app.context_store = Some(store);
    app.execute_command(cmd(CONTEXT_COMMAND), 0);
    app.context_modal.close();
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");

    let mut updated = current_context_snapshot(&app);
    updated.model.provider_display_name = UPDATED_CONTEXT_PROVIDER.into();
    publisher.publish(updated);

    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
    app.execute_command(cmd(CONTEXT_COMMAND), 0);
    assert!(rendered(&mut app).contains(UPDATED_CONTEXT_PROVIDER));
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
}

const UPDATE_COMMAND: &str = "caudra update --channel preview";

const NARROW_SCREEN: u16 = 40;

const BANNER_UNPOLLED: &str = "a release no poller has seen must not be on screen";

const BANNER_TEXT_INERT: &str = "a press on the banner's text must not dismiss it";

const BANNER_OVER_INPUT: &str = "the banner must sit above the composer, never on it";

const BANNER_UNDER_MODAL: &str = "a press meant for a modal must not reach the banner";

/// The check answers long after the first frame and wakes nothing, so a still
/// start screen only shows the release because a tick went and looked.
#[test]
fn a_late_release_reaches_an_idle_start_screen() {
    let mut app = test_app();
    let notice = share_notice(&mut app);
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");

    notice.publish(preview_release());
    assert!(
        !rendered(&mut app).contains(UPDATE_HEADLINE),
        "{BANNER_UNPOLLED}"
    );
    assert_eq!(app.tick(), Dirty::YES, "{OWED}");
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");

    let screen = rendered(&mut app);
    assert!(screen.contains(UPDATE_HEADLINE), "{BANNER_MISSING}");
    assert!(screen.contains(UPDATE_COMMAND), "{BANNER_MISSING}");
}

#[test]
fn only_the_close_control_dismisses_the_banner() {
    let (mut app, notice) = announced(app_without_splash);
    let _ = rendered(&mut app);
    let close = app.update_close.expect(BANNER_MISSING);
    let input = rendered_zone(&mut app, SelectionZone::Input);
    assert!(close.bottom() <= input.y, "{BANNER_OVER_INPUT}");

    let press = MouseEventKind::Down(MouseButton::Left);
    app.update(mouse_event(press, close.x.saturating_sub(1), close.y));
    assert!(notice.latest().is_some(), "{BANNER_TEXT_INERT}");

    app.update(mouse_event(press, close.x, close.y));
    assert_eq!(notice.latest(), None, "{BANNER_RETURNED}");
    let _ = app.tick();
    assert!(
        !rendered(&mut app).contains(UPDATE_HEADLINE),
        "{BANNER_RETURNED}"
    );
}

#[test]
fn a_modal_keeps_the_press_and_the_banner_survives_it() {
    let (mut app, notice) = announced(app_without_splash);
    let _ = rendered(&mut app);
    let close = app.update_close.expect(BANNER_MISSING);
    app.execute_command(cmd("/help"), 0);
    let _ = rendered(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        close.x,
        close.y,
    ));
    assert!(notice.latest().is_some(), "{BANNER_UNDER_MODAL}");
    app.help_modal.close();
    assert!(
        rendered(&mut app).contains(UPDATE_HEADLINE),
        "{BANNER_MISSING}"
    );
}

#[test]
fn a_narrow_screen_drops_the_command_and_keeps_the_version() {
    let (mut app, _notice) = announced(app_without_splash);
    let screen = rendered_wide(&mut app, NARROW_SCREEN);
    assert!(screen.contains(UPDATE_HEADLINE), "{BANNER_MISSING}");
    assert!(!screen.contains(UPDATE_COMMAND));
    assert!(app.update_close.is_some(), "{BANNER_MISSING}");
}

/// A column the affordance does not claim, so a press there is about the row.
fn queue_row_column(hit: QueueHit) -> u16 {
    hit.area.x + QUEUE_TEXT_OFFSET
}

/// Permissions are the session's, so a task footer switches off the bypass the
/// whole session was running under.
#[test]
fn a_subagent_footer_turns_yolo_off() {
    let mut app = read_only_task_app();
    app.permissions.set_session_mode(Some(PermissionMode::Yolo));

    click_status(&mut app, StatusBarHitTarget::Yolo);

    assert!(!app.permissions.is_yolo());
}

/// What a task ran at is part of its record, so reopening the session leaves
/// its footer naming the same level rather than nothing.
#[test]
fn a_restored_task_keeps_the_level_it_ran_at() {
    let mut app = task_app_at_level();
    close_subagent_transcript(&mut app, TASK_ID);
    let stored = app
        .state
        .session
        .subagents()
        .iter()
        .find(|subagent| subagent.tool_use_id == TASK_ID)
        .expect(TASK_UNSTORED)
        .clone();
    assert_eq!(stored.thinking.as_deref(), Some(TASK_THINKING));
    assert!(stored.fast);

    let mut restored = test_app();
    restored.state.session = Arc::clone(&app.state.session);
    restored.restore_display();

    let chat = restored
        .chats
        .iter()
        .find(|chat| chat.task_id().is_some_and(|id| id.as_ref() == TASK_ID))
        .expect(TASK_UNRESTORED);
    assert_eq!(chat.thinking.as_deref(), Some(TASK_THINKING));
    assert!(chat.fast);
}

#[test]
fn admission_hover_excludes_leading_separator() {
    let mut app = test_app();
    type_and_submit(&mut app, "first");
    let hit = admission_hit(&mut app, caudra_agent::PromptAdmission::Queue);

    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(
        app.admission_hover,
        Some(caudra_agent::PromptAdmission::Queue)
    );

    app.update(mouse_event(
        MouseEventKind::Moved,
        hit.area.x.saturating_sub(1),
        hit.area.y,
    ));
    assert_eq!(app.admission_hover, None);
}

/// A countdown belongs to the chat sitting it out, not to the bar that borrows
/// it to draw. The bar is only ever handed the chat on screen, so a
/// backgrounded task's frames would be dropped if the bar still claimed them.
#[test]
fn a_retry_countdown_reaches_app_cadence_through_the_chat_that_owns_it() {
    let mut app = app_without_splash();
    assert_eq!(app.cadence(), Cadence::IDLE);

    app.chats[0].set_retry(retry_info());

    assert_eq!(app.chats[0].cadence(), Cadence::SPINNER);
    assert_eq!(
        app.status_bar.cadence(
            &app.status,
            false,
            app.state.goal.snapshot().is_some(),
            false
        ),
        Cadence::IDLE,
        "{BAR_CLAIMS_THE_COUNTDOWN}"
    );
    assert_eq!(app.cadence(), Cadence::SPINNER);
}

/// `App::cadence` asks `overlays()` as a group, so a moving overlay only
/// reaches the loop through that fold.
#[test]
fn open_overlay_motion_reaches_app_cadence() {
    let mut app = app_without_splash();
    assert_eq!(app.cadence(), Cadence::IDLE);

    let (event_tx, _event_rx) = flume::bounded::<caudra_lua::WinEvent>(8);
    let (_cmd_tx, cmd_rx) = flume::bounded::<caudra_lua::WinCommand>(8);
    app.float_mgr.open(
        Arc::new(caudra_agent::SharedBuf::new()),
        caudra_lua::FloatConfig::default(),
        true,
        event_tx,
        cmd_rx,
    );
    assert_eq!(
        app.cadence(),
        Cadence::SPINNER,
        "an open float's spinners only turn if the app keeps painting"
    );

    app.close_all_overlays();
    assert_eq!(app.cadence(), Cadence::IDLE);
}

#[test]
fn clicking_completed_task_in_main_chat_focuses_its_stable_chat() {
    const PARENT_TOOL_ID: &str = "outer-task-tool";
    let mut app = streaming_app();
    app.update(agent_msg(tool_start(PARENT_TOOL_ID, "task")));
    let mut info = subagent_info(PARENT_TOOL_ID, RESEARCH_NAME);
    info.task_id = TASK_ID.into();
    app.update(Msg::Agent(Box::new(Envelope {
        task: None,
        event: AgentEvent::TextDelta { text: "hi".into() },
        subagent: Some(info),
        run_id: 1,
    })));
    finish_subagent(&mut app, PARENT_TOOL_ID, false);

    let area = Rect::new(0, 0, 80, 20);
    set_zone(&mut app, SelectionZone::Messages, area);
    let backend = ratatui::backend::TestBackend::new(area.width, area.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| app.chats[0].view(frame, area, false, false))
        .unwrap();

    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 0));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 5, 0));

    assert_eq!(
        app.chats[app.active_chat].task_id().map(|id| id.as_ref()),
        Some(TASK_ID)
    );
}

#[test]
fn hovering_queue_row_tracks_exact_target() {
    let mut app = app_with_queued_message();
    let hit = queue_select_hit(&mut app);

    app.update(mouse_event(
        MouseEventKind::Moved,
        queue_row_column(hit),
        hit.area.y,
    ));

    assert_eq!(app.queue_hover, Some(hit.target));
    assert_eq!(app.status_hover, None);
}

#[test]
fn dragging_cancels_pending_queue_activation_immediately() {
    let mut app = app_with_queued_message();
    let hit = queue_select_hit(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        queue_row_column(hit),
        hit.area.y,
    ));
    assert_eq!(app.queue_mouse_down, Some(hit));

    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        queue_row_column(hit).saturating_add(1),
        hit.area.y,
    ));

    assert_eq!(app.queue_mouse_down, None);
    assert_eq!(app.queue_hover, None);
}

#[test]
fn dragging_queue_text_does_not_select_or_delete_item() {
    let mut app = app_with_queued_message();
    let hit = queue_select_hit(&mut app);
    let row = hit.area.y;
    let start = queue_row_column(hit);
    let end = (start + 3).min(hit.area.right().saturating_sub(1));

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        start,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        end,
        row,
    ));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), end, row));

    assert!(app.selection_state.is_some());
    assert!(app.queue.focus().is_none());
    assert_eq!(app.queue.len(), 1);
}

#[test]
fn help_toggles_modal() {
    let mut app = test_app();
    assert!(!app.help_modal.is_open());
    app.update(Msg::Key(kb::HELP.to_key_event()));
    assert!(app.help_modal.is_open());
    app.execute_command(cmd("/help"), 0);
    assert!(!app.help_modal.is_open());
}

#[test]
fn command_palette_key_opens_the_modal() {
    let mut app = test_app();
    assert!(!app.command_modal.is_open());
    app.update(Msg::Key(kb::COMMAND_PALETTE.to_key_event()));
    assert!(app.command_modal.is_open());
}

/// The composer keeps its draft: unlike the inline `/` dropdown, nothing
/// the user typed was part of invoking the modal.
#[test]
fn command_palette_key_preserves_the_draft() {
    let mut app = test_app();
    app.update(Msg::Key(key(KeyCode::Char('h'))));
    app.update(Msg::Key(key(KeyCode::Char('i'))));
    app.update(Msg::Key(kb::COMMAND_PALETTE.to_key_event()));
    assert!(app.command_modal.is_open());
    assert_eq!(app.input_box.buffer.value(), "hi");
}

#[test]
fn command_palette_runs_the_selected_command() {
    let mut app = test_app();
    app.update(Msg::Key(kb::COMMAND_PALETTE.to_key_event()));
    for c in "help".chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(!app.command_modal.is_open());
    assert!(app.help_modal.is_open());
}

/// Every source the inline dropdown enumerates has to reach the modal too,
/// including the plugin commands that only exist at runtime.
#[test]
fn command_palette_lists_builtin_and_plugin_commands() {
    let mut app = test_app();
    let names: Vec<String> = app
        .command_palette
        .rows(false)
        .into_iter()
        .map(|row| row.name)
        .collect();
    assert!(names.iter().any(|n| n == "/help"));
    assert!(names.iter().any(|n| n == "/model"));
}

/// `/compact` rewrites history and `/view` only changes rendering, so the
/// palette must not offer the destructive one first when the view is meant.
#[test]
fn view_command_does_not_shadow_compact() {
    let names: Vec<&str> = BUILTIN_COMMANDS.iter().map(|cmd| cmd.name).collect();
    assert!(names.contains(&"/view"));
    assert!(
        !names.iter().any(|name| *name != "/compact"
            && (name.starts_with("/compact") || "/compact".starts_with(name))),
        "no command may prefix-collide with /compact: {names:?}"
    );
}

#[test]
fn help_modal_consumes_keys_and_esc_closes() {
    let mut app = test_app();
    app.update(Msg::Key(kb::HELP.to_key_event()));

    app.update(Msg::Key(key(KeyCode::Char('h'))));
    app.update(Msg::Key(key(KeyCode::Char('i'))));
    assert_eq!(app.input_box.buffer.value(), "");

    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.help_modal.is_open());
}

/// A new session opens in `ui.default_mode`, so only leaving it is a choice
/// worth keeping an otherwise empty session for.
#[test_case(None, StoredMode::Plan => false ; "unchosen_under_plan")]
#[test_case(None, StoredMode::Build => false ; "unchosen_under_build")]
#[test_case(Some(StoredMode::Plan), StoredMode::Plan => false ; "plan_under_plan")]
#[test_case(Some(StoredMode::Build), StoredMode::Build => false ; "build_under_build")]
#[test_case(Some(StoredMode::Build), StoredMode::Plan => true ; "build_under_plan")]
#[test_case(Some(StoredMode::Plan), StoredMode::Build => true ; "plan_under_build")]
fn only_leaving_the_default_mode_keeps_an_empty_session(
    stored: Option<StoredMode>,
    default_mode: StoredMode,
) -> bool {
    let mut session = AppSession::new("test-model", "/tmp/test");
    session.meta.mode = stored;
    session_has_content(&session, default_mode)
}

#[test_case(PermissionMode::Ask; "ask")]
#[test_case(PermissionMode::Yolo; "yolo")]
fn decisions_command_reads_configuration_without_probing(mode: PermissionMode) {
    let mut app = test_app();
    let config = DecisionsConfig {
        endpoint: Some(DecisionEndpoint {
            model: DECISIONS_TEST_MODEL.into(),
            ..DecisionEndpoint::new(
                DecisionProtocol::TypeSafe.as_str(),
                DecisionProtocol::TypeSafe,
                DECISIONS_TEST_BASE_URL.parse().unwrap(),
            )
        }),
        features: DecisionFeatures::OFF,
        ..Default::default()
    };
    let decisions = Decisions::new(config, &app.storage).unwrap();
    decisions.mark_unscreened();
    app.permissions.set_decisions(Some(decisions.clone()));
    app.permissions.set_session_mode(Some(mode.clone()));
    assert!(app.execute_command(cmd(DECISIONS_COMMAND), 0).is_empty());
    let screen = rendered(&mut app);
    for expected in [DECISIONS_TEST_BASE_URL, DECISIONS_TEST_MODEL] {
        assert!(screen.contains(expected), "{expected}: {screen}");
    }
    assert_eq!(decisions.status().reachable, None);
    assert_eq!(decisions.status().last_error, None);
    assert!(decisions.is_tainted());
    assert_eq!(app.permissions.mode(), mode);
}

#[test]
fn yolo_toggle() {
    let mut app = test_app();
    assert!(!app.permissions.is_yolo());
    app.execute_command(cmd("/yolo"), 0);
    assert!(app.permissions.is_yolo());
    let flash = app.status_bar.flash_text().unwrap();
    assert!(flash.contains("enabled"), "flash={flash:?}");
    app.execute_command(cmd("/yolo"), 0);
    assert!(!app.permissions.is_yolo());
    let flash = app.status_bar.flash_text().unwrap();
    assert!(flash.contains("disabled"), "flash={flash:?}");
}

/// A session whose only content is a permission grant still has to restore, so
/// `session_has_content` must keep counting the structured rules.
#[test]
fn a_session_holding_only_permission_grants_still_restores() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.permissions
        .load_structured_conversation_rules(vec![conversation_permission_record()]);
    app.checkpoint();
    let id = app.state.session.id;
    drain_writer(app, writer);

    let stored = AppSession::load(id, &dir).unwrap();
    assert!(crate::app::session::session_has_content(
        &stored,
        StoredMode::Plan
    ));
}

fn ledger_turn(cwd: &str) -> TurnUsage {
    TurnUsage {
        provider: LEDGER_PROVIDER.into(),
        provider_account: String::new(),
        model: LEDGER_MODEL.into(),
        cwd: cwd.into(),
        purpose: LedgerPurpose::Chat,
        input: 1,
        output: 1,
        cache_creation: 0,
        cache_read: 0,
        cost: Some(LEDGER_COST),
        subscription: false,
    }
}

#[test]
fn the_project_view_reads_only_the_sessions_repository() {
    let (tmp, dir, _writer, mut app) = tempdir_app();
    let project = tmp.path().to_string_lossy().into_owned();
    app.state.session_mut().cwd = project.clone();
    let ledger = UsageLedger::open(&dir).unwrap();
    for cwd in [project.as_str(), LEDGER_CWD] {
        ledger.record(&ledger_turn(cwd)).unwrap();
    }

    app.execute_command(cmd("/usage"), 0);
    app.handle_key(SCOPE_KEY.to_key_event());

    let spend = app.project_usage.as_ref().expect("ledger should be read");
    assert_eq!(spend.root, project);
    assert_eq!(spend.usage.cost, LEDGER_COST);
}

#[test]
fn the_lifetime_view_reads_spend_the_current_session_never_produced() {
    let (_tmp, dir, _writer, mut app) = tempdir_app();
    let ledger = UsageLedger::open(&dir).unwrap();
    ledger.record(&ledger_turn(LEDGER_CWD)).unwrap();

    app.execute_command(cmd("/usage"), 0);
    assert!(
        app.lifetime_usage.is_none(),
        "{LIFETIME_IS_NOT_READ_UNTIL_ASKED_FOR}"
    );

    app.handle_key(SCOPE_KEY.to_key_event());
    app.handle_key(SCOPE_KEY.to_key_event());

    let lifetime = app.lifetime_usage.as_ref().expect("ledger should be read");
    assert_eq!(lifetime.cost, LEDGER_COST);
    assert_eq!(
        lifetime.by_model[0].label,
        format!("{LEDGER_PROVIDER}/{LEDGER_MODEL}")
    );
}

#[test]
fn usage_command_toggles_modal() {
    let mut app = test_app();
    assert!(!app.usage_modal.is_open());
    let open_actions = app.execute_command(cmd("/usage"), 0);
    assert!(app.usage_modal.is_open());
    assert!(
        open_actions
            .iter()
            .any(|a| matches!(a, Action::RefreshUsage)),
        "opening should request a quota refresh"
    );
    let close_actions = app.execute_command(cmd("/usage"), 0);
    assert!(!app.usage_modal.is_open());
    assert!(
        !close_actions
            .iter()
            .any(|a| matches!(a, Action::RefreshUsage)),
        "closing should not trigger a refresh"
    );
}

/// Compaction runs on its own model and is not the conversation, so it must
/// reach the ledger under its own provider and purpose.
#[test]
fn compaction_is_billed_to_its_own_provider_and_purpose() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(turn_complete_from(
        OTHER_PROVIDER,
        TokenUsage {
            input: GOAL_INPUT,
            output: GOAL_OUTPUT,
            ..Default::default()
        },
        LEDGER_MODEL,
        Some(GOAL_COST),
        LedgerPurpose::Compaction,
        0,
    )));
    drain_writer(app, writer);

    let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider, OTHER_PROVIDER);
    assert_eq!(rows[0].purpose, LedgerPurpose::Compaction.storage_name());
}

#[test_case(false, false; "main")]
#[test_case(true, false; "subagent")]
#[test_case(false, true; "cancelled_run")]
fn repair_accounting_persists_once_without_changing_context(subagent: bool, stale: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.status = Status::Streaming;
    app.run_id = if stale { 2 } else { 1 };
    app.state.goal.set(GOAL_CONDITION).unwrap();
    let usage = TokenUsage {
        input: GOAL_INPUT,
        output: GOAL_OUTPUT,
        ..Default::default()
    };
    app.state
        .goal
        .record_external_usage(usage, Some(GOAL_COST), Billing::Api);
    let chat_idx = if subagent {
        app.resolve_or_create_chat(&subagent_info(TASK_ID, RESEARCH_NAME))
    } else {
        0
    };
    app.state.context_size = TITLE_CONTEXT_SIZE;
    app.chats[chat_idx].context_size = TITLE_CONTEXT_SIZE;
    app.chats[chat_idx].context_window = CHAT_CONTEXT_WINDOW;
    let messages = app.chats[chat_idx].message_count();
    let event = AgentEvent::ModelUsage {
        usage,
        cost: Some(GOAL_COST),
        billing: Billing::Api,
        provider: OTHER_PROVIDER.into(),
        model: LEDGER_MODEL.into(),
        purpose: LedgerPurpose::ToolJsonRepair,
        provider_account: None,
    };
    let message = if subagent {
        subagent_msg(event, TASK_ID, Some(RESEARCH_NAME))
    } else {
        agent_msg(event)
    };
    app.update(message);
    assert_eq!(app.state.token_usage, usage);
    assert_eq!(app.state.goal.snapshot().unwrap().usage, usage);
    assert_eq!(app.state.cost, Some(GOAL_COST));
    assert_eq!(app.chats[chat_idx].cost, Some(GOAL_COST));
    assert_eq!(app.state.context_size, TITLE_CONTEXT_SIZE);
    assert_eq!(app.chats[chat_idx].context_size, TITLE_CONTEXT_SIZE);
    assert_eq!(app.chats[chat_idx].context_window, CHAT_CONTEXT_WINDOW);
    assert_eq!(app.chats[chat_idx].message_count(), messages);
    assert_eq!(
        app.state
            .session
            .usage_by_model()
            .values()
            .filter_map(|usage| usage.cost)
            .sum::<f64>(),
        GOAL_COST
    );
    app.update(agent_msg_with_run_id(
        AgentEvent::Done {
            usage,
            num_turns: 0,
            reason: DoneReason::Cancelled,
        },
        app.run_id,
    ));
    assert_eq!(app.state.token_usage, usage);
    assert_eq!(app.state.cost, Some(GOAL_COST));
    drain_writer(app, writer);
    let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].purpose,
        LedgerPurpose::ToolJsonRepair.storage_name()
    );
    assert_eq!(rows[0].provider, OTHER_PROVIDER);
    assert_eq!(rows[0].model, LEDGER_MODEL);
    assert_eq!(rows[0].input, GOAL_INPUT);
    assert_eq!(rows[0].cost, GOAL_COST);
}

/// Decisions, memory summaries and the learner write their own ledger rows,
/// so the event they also send counts for the session and nothing more.
#[test_case(LedgerPurpose::Decision; "decision")]
#[test_case(LedgerPurpose::Memory; "memory")]
#[test_case(LedgerPurpose::Learning; "learning")]
fn spend_ledgered_at_source_counts_for_the_session_without_a_second_ledger_row(
    purpose: LedgerPurpose,
) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let usage = TokenUsage {
        input: GOAL_INPUT,
        ..Default::default()
    };
    app.update(agent_msg(AgentEvent::ModelUsage {
        usage,
        cost: Some(GOAL_COST),
        billing: Billing::Api,
        provider: OTHER_PROVIDER.into(),
        model: LEDGER_MODEL.into(),
        purpose,
        provider_account: None,
    }));
    assert_eq!(app.state.cost, Some(GOAL_COST));
    assert_eq!(
        app.state.session.usage_by_model()[&format!("{OTHER_PROVIDER}/{LEDGER_MODEL}")].cost,
        Some(GOAL_COST)
    );
    drain_writer(app, writer);
    assert!(
        UsageLedger::open(&dir)
            .unwrap()
            .buckets(None)
            .unwrap()
            .is_empty()
    );
}

/// The title request never enters the conversation, so its spend is recorded
/// while the context size it would otherwise report is ignored.
#[test]
fn title_spend_reaches_the_ledger_without_moving_the_context_size() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.chats[0].context_size = TITLE_CONTEXT_SIZE;
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::SessionTitle {
        title: Some(TITLE_TEXT.into()),
        usage: TokenUsage {
            input: GOAL_INPUT,
            output: GOAL_OUTPUT,
            ..Default::default()
        },
        cost: Some(GOAL_COST),
        billing: Billing::Api,
        provider_account: Some(LEDGER_ACCOUNT.into()),
        model: LEDGER_MODEL.into(),
        provider: OTHER_PROVIDER.into(),
    }));
    assert_eq!(
        app.chats[0].context_size, TITLE_CONTEXT_SIZE,
        "a title is not in context and must not resize it"
    );
    assert_eq!(app.state.session.title, TITLE_TEXT);
    drain_writer(app, writer);

    let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
    assert_eq!(rows.len(), 1, "{TITLE_SPEND_IS_RECORDED}");
    assert_eq!(
        rows[0].purpose,
        LedgerPurpose::Title.storage_name(),
        "{TITLE_SPEND_IS_RECORDED}"
    );
    assert_eq!(
        rows[0].provider, OTHER_PROVIDER,
        "{TITLE_SPEND_IS_RECORDED}"
    );
    assert_eq!(
        rows[0].provider_account, LEDGER_ACCOUNT,
        "{TITLE_SPEND_IS_RECORDED}"
    );
    assert_eq!(rows[0].cost, GOAL_COST, "{TITLE_SPEND_IS_RECORDED}");
}

/// An unusable answer was still billed, so the spend lands even though no
/// title does.
#[test]
fn an_unusable_title_still_records_what_it_cost() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let original = app.state.session.title.clone();
    app.status = Status::Streaming;
    app.run_id = 1;

    app.update(agent_msg(AgentEvent::SessionTitle {
        title: None,
        usage: TokenUsage {
            input: GOAL_INPUT,
            ..Default::default()
        },
        cost: Some(GOAL_COST),
        billing: Billing::Api,
        provider_account: None,
        model: LEDGER_MODEL.into(),
        provider: TEST_PROVIDER.into(),
    }));
    assert_eq!(app.state.session.title, original);
    drain_writer(app, writer);

    let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
    assert_eq!(rows.len(), 1, "{TITLE_SPEND_IS_RECORDED}");
    assert_eq!(rows[0].cost, GOAL_COST, "{TITLE_SPEND_IS_RECORDED}");
}

#[test]
fn ctrl_r_refreshes_usage_while_modal_open() {
    let mut app = test_app();
    app.execute_command(cmd("/usage"), 0);
    assert!(app.usage_modal.is_open());

    let actions = app.update(Msg::Key(kb::REFRESH.to_key_event()));
    assert!(
        actions.iter().any(|a| matches!(a, Action::RefreshUsage)),
        "Ctrl+R should emit RefreshUsage"
    );
    assert!(app.usage_modal.is_open(), "modal should stay open");
}

#[test]
fn computers_command_asks_the_event_loop_to_open_the_modal() {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, COMPUTERS_COMMAND);
    assert!(matches!(&actions[..], [Action::OpenComputers]));
}

/// Opening must ask for a measurement, not take one: the walk that sizes the
/// change record stores is far too slow to run on the command's own frame.
#[test_case(STORAGE_COMMAND, Some(false), None ; "summary")]
#[test_case(STORAGE_ALL_COMMAND, Some(true), None ; "case_insensitive_all")]
#[test_case(STORAGE_INVALID_COMMAND, None, Some(STORAGE_USAGE) ; "invalid_args")]
fn storage_command_opens_the_modal_and_asks_for_a_measurement(
    command: &str,
    expected_expanded: Option<bool>,
    expected_flash: Option<&str>,
) {
    let mut app = test_app();

    let actions = type_and_submit(&mut app, command);

    assert_eq!(app.status_bar.flash_text(), expected_flash);
    let Some(expanded) = expected_expanded else {
        assert!(!app.storage_modal.is_open());
        assert!(actions.is_empty());
        return;
    };
    assert!(app.storage_modal.is_open());
    assert!(
        actions
            .iter()
            .any(|action| matches!(action, Action::RefreshStorage)),
        "{MISSING_STORAGE_REFRESH}"
    );
    let frame = rendered(&mut app);
    let expected_title = if expanded {
        STORAGE_EXPANDED_TITLE
    } else {
        STORAGE_TITLE
    };
    assert!(frame.contains(expected_title.trim()), "frame={frame:?}");
    assert_eq!(
        frame.contains(STORAGE_EXPANDED_TITLE.trim()),
        expanded,
        "frame={frame:?}"
    );
}

#[test]
fn slash_noncommand_sends_as_prompt() {
    let mut app = test_app();
    let actions = type_and_submit(&mut app, "/nonexistent");
    assert!(app.status_bar.flash_text().is_none());
    assert!(actions.iter().any(|a| matches!(a, Action::SendMessage(..))));
}

/// Reloading a compacted session used to stop at the border, because the
/// transcript and the request read the same walk and compaction starts a chain
/// the request is meant to begin at. The turns were never deleted, only left
/// unreachable, so a reader could not scroll back to what they had written.
#[test]
fn a_restored_compacted_session_scrolls_past_the_border() {
    const EARLIER: &str = "the turn the summary replaced";
    const SUMMARY: &str = "## Objective";

    let mut app = test_app();
    let mut items = crate::history_items(&[Message::user(EARLIER.into())]);
    let superseded = items.last().unwrap().id;
    let mut compacted = crate::history_items(&[
        Message::synthetic(caudra_agent::COMPACTION_ANCHOR.into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: SUMMARY.into(),
            }],
            is_compaction_summary: true,
            ..Default::default()
        },
    ]);
    compacted[0].supersedes = Some(superseded);
    let head = compacted.last().unwrap().id;
    items.extend(compacted);
    let session = app.state.session_mut();
    session.replace_messages(items);
    session.meta.history_head = Some(head);

    app.restore_display();

    let chat = app.main_chat();
    assert_eq!(chat.message_at(0).map(|m| m.text.as_str()), Some(EARLIER));
    assert_eq!(
        chat.message_at(1).map(|m| &m.role),
        Some(&DisplayRole::Notice),
        "the border still separates the summary from what it replaced"
    );
    assert_eq!(chat.message_at(2).map(|m| m.text.as_str()), Some(SUMMARY));
}

/// A respawned agent starts from the list the transcript last committed, and
/// a compaction moves that update out of the active chain into the archive.
#[test]
fn a_restored_compacted_session_hands_the_agent_its_todo_list() {
    const PLAN_CALL: &str = "todo-1";
    const PLAN: &str = "verify the restored list";
    const SUMMARY: &str = "## Objective";

    let mut app = test_app();
    let todos = vec![TodoItem {
        content: PLAN.into(),
        status: TodoStatus::InProgress,
        priority: TodoPriority::High,
    }];
    let mut items = crate::history_items(&[
        Message::user(PLAN.into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                PLAN_CALL,
                TODOWRITE_TOOL_NAME,
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: PLAN_CALL.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
    ]);
    let superseded = items.last().unwrap().id;
    let mut compacted = crate::history_items(&[
        Message::synthetic(caudra_agent::COMPACTION_ANCHOR.into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: SUMMARY.into(),
            }],
            is_compaction_summary: true,
            ..Default::default()
        },
    ]);
    compacted[0].supersedes = Some(superseded);
    let head = compacted.last().unwrap().id;
    items.extend(compacted);
    let session = app.state.session_mut();
    session.replace_messages(items);
    session.meta.history_head = Some(head);
    session.insert_tool_output(PLAN_CALL.into(), ToolOutput::TodoList(todos.clone()));

    let session = &app.state.session;
    let active = crate::active_session_history(session).unwrap();
    let archived = crate::archived_session_history(session);
    assert_eq!(crate::session_todos(session, &[], &active), None);
    assert_eq!(
        crate::session_todos(session, &archived, &active),
        Some(todos)
    );
}

#[test]
fn retry_clears_in_progress_tools() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::ToolPending {
        id: "t1".into(),
        name: "bash".into(),
    }));
    assert_eq!(app.chats[0].in_progress_count(), 1);

    app.update(agent_msg(AgentEvent::Retry {
        attempt: 1,
        message: "overloaded".into(),
        delay_ms: 1000,
    }));
    assert_eq!(app.chats[0].in_progress_count(), 0);
    assert!(app.chats[0].retry().is_some());
}

/// The countdown is a control, not just a label: clicking it asks the chat on
/// screen to stop waiting, and the chip goes away so the click visibly landed.
/// A task's countdown cuts that task's backoff and leaves the main one alone.
#[test]
fn clicking_the_retry_countdown_nudges_the_chat_on_screen() {
    let mut app = app_with_retrying_subagent();
    let (control, cmd_rx) = RunController::channel();
    app.run_control = Some(Arc::new(control));
    let control = caudra_agent::ConversationControl::default();
    app.subagent_controls
        .insert(TASK_ID.into(), control.clone());
    app.update(agent_msg(retry_event()));
    let main_deadline = app.chats[0].retry().unwrap().deadline;

    app.active_chat = 1;
    let task_wait = control.retry_now.listen();
    assert!(click_status(&mut app, StatusBarHitTarget::Retry).is_empty());

    assert!(
        smol::block_on(smol::future::poll_once(task_wait)).is_some(),
        "{TASK_RETRY_NOT_NUDGED}"
    );
    assert!(app.chats[1].retry().is_none());
    assert_eq!(app.chats[0].retry().unwrap().deadline, main_deadline);
    assert!(cmd_rx.try_recv().is_err());

    app.active_chat = 0;
    assert!(click_status(&mut app, StatusBarHitTarget::Retry).is_empty());

    assert!(app.chats[0].retry().is_none());
    assert!(matches!(
        cmd_rx.try_recv(),
        Ok(crate::agent::AgentCommand::RetryNow)
    ));
    assert!(cmd_rx.try_recv().is_err());
}

/// A slow request is sent again for the chat on screen only.
#[test]
fn clicking_a_slow_wait_sends_the_request_of_the_chat_on_screen_again() {
    const SLOW_MS: u64 = 20_000;
    let mut app = app_with_retrying_subagent();
    let (control, cmd_rx) = RunController::channel();
    app.run_control = Some(Arc::new(control));
    let control = caudra_agent::ConversationControl::default();
    app.subagent_controls
        .insert(TASK_ID.into(), control.clone());
    let slow = || AgentEvent::RequestWait {
        wait: Some(Box::new(caudra_agent::RequestWait {
            provider: "Anthropic".into(),
            model: "claude".into(),
            accepted: false,
            elapsed_ms: SLOW_MS,
            slow_after_ms: SLOW_MS,
        })),
    };
    app.update(agent_msg(slow()));
    app.update(subagent_msg(slow(), TASK_ID, None));

    app.active_chat = 1;
    let task_wait = control.retry_now.listen();
    assert!(click_status(&mut app, StatusBarHitTarget::SendAgain).is_empty());
    assert!(smol::block_on(smol::future::poll_once(task_wait)).is_some());
    assert!(cmd_rx.try_recv().is_err());

    app.active_chat = 0;
    assert!(click_status(&mut app, StatusBarHitTarget::SendAgain).is_empty());
    assert!(matches!(
        cmd_rx.try_recv(),
        Ok(crate::agent::AgentCommand::RetryNow)
    ));
    assert!(cmd_rx.try_recv().is_err());
}

#[test]
fn retry_clears_subagent_in_progress_tools() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg(
        AgentEvent::ToolPending {
            id: "st1".into(),
            name: "bash".into(),
        },
        TASK_ID,
        Some("research"),
    ));
    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[1].in_progress_count(), 1);

    app.update(subagent_msg(
        AgentEvent::Retry {
            attempt: 1,
            message: "overloaded".into(),
            delay_ms: 1000,
        },
        TASK_ID,
        Some("research"),
    ));
    assert_eq!(app.chats[1].in_progress_count(), 0);
    assert!(app.chats[1].retry().is_some(), "{SUBAGENT_RETRY_MISSING}");
    assert!(app.chats[0].retry().is_none(), "{SUBAGENT_RETRY_LEAKED}");
}

/// The parent's task header already says a retry happened; the transcript the
/// user opens to watch that task showed nothing at all.
#[test]
fn a_subagent_retry_is_recorded_on_the_chat_it_belongs_to() {
    let before = Instant::now();
    let app = app_with_retrying_subagent();
    let after = Instant::now();

    let retry = app.chats[1].retry().expect(SUBAGENT_RETRY_MISSING);
    assert_eq!(retry.message, RETRY_MESSAGE);
    assert_eq!(retry.attempt, RETRY_ATTEMPT);
    assert!(retry.deadline >= before + RETRY_DELAY);
    assert!(retry.deadline <= after + RETRY_DELAY);
    assert!(app.chats[0].retry().is_none(), "{SUBAGENT_RETRY_LEAKED}");
}

#[test_case(None ; "main_chat")]
#[test_case(Some(RETRY_SIBLING_TASK_ID) ; "sibling_task")]
fn another_chats_event_leaves_the_subagent_retry_standing(source: Option<&str>) {
    let mut app = app_with_retrying_subagent();
    let deadline = app.chats[1].retry().unwrap().deadline;
    let event = AgentEvent::ToolPending {
        id: SUB_TOOL_ID.into(),
        name: SHELL_TOOL_NAME.into(),
    };
    app.update(match source {
        Some(task) => subagent_msg(event, task, Some(RESEARCH_NAME)),
        None => agent_msg(event),
    });

    assert_eq!(app.chats[1].retry().unwrap().deadline, deadline);

    app.update(subagent_msg(
        AgentEvent::StreamReset,
        TASK_ID,
        Some(RESEARCH_NAME),
    ));
    assert!(app.chats[1].retry().is_none());
}

/// A running task publishes a digest on every activity change, so a single
/// clear that ignored which chat an event addressed wiped the main chat's
/// countdown almost as soon as it appeared.
#[test_case(progress_event(SubagentActivity::Responding, 1) ; "progress_digest")]
#[test_case(AgentEvent::StreamReset ; "stream_reset")]
#[test_case(AgentEvent::ToolPending { id: SUB_TOOL_ID.into(), name: "bash".into() } ; "tool_event")]
fn a_subagents_event_leaves_the_main_retry_standing(event: AgentEvent) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(retry_event()));
    let deadline = app.chats[0].retry().unwrap().deadline;

    app.update(subagent_msg(event, TASK_ID, Some(RESEARCH_NAME)));
    assert!(app.chats[0].retry().is_some(), "{MAIN_RETRY_WIPED}");
    assert_eq!(app.chats[0].retry().unwrap().deadline, deadline);

    app.update(agent_msg(AgentEvent::ToolPending {
        id: "t1".into(),
        name: "bash".into(),
    }));
    assert!(app.chats[0].retry().is_none(), "{MAIN_RETRY_STUCK}");
}

#[test]
fn auth_stream_reset_clears_partial_tools_without_retry_status() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::ToolPending {
        id: "t1".into(),
        name: "bash".into(),
    }));

    app.update(agent_msg(AgentEvent::StreamReset));

    assert_eq!(app.chats[0].in_progress_count(), 0);
    assert!(app.chats[0].retry().is_none());
}

#[test]
fn mcp_command_opens_picker() {
    let mut app = test_app();
    app.execute_command(cmd("/mcp"), 0);
    assert!(app.mcp_picker.is_open());
}

/// `/env` opens over a scratch global config, and a pattern added there lands in its
/// `[agent.shell_env]` once the background write finishes.
#[test]
fn env_command_writes_a_pass_pattern_to_the_global_config() {
    const CONFIG_FILE: &str = "caudra.toml";
    const SECTION: &str = "[agent.shell_env]";
    const PATTERN: &str = "CAUDRA_ENV_TEST_FLAG";
    let directory = TempDir::new().unwrap();
    let path = directory.path().join(CONFIG_FILE);
    let mut app = test_app();
    app.shell_env.config_path = Some(path.clone());

    app.execute_command(cmd("/env"), 0);
    assert!(app.env_modal.is_open());
    app.finish_env_work();

    app.update(Msg::Key(key(KeyCode::Char(ENV_PATTERN_KEY))));
    app.update(Msg::Paste(PATTERN.into()));
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.finish_env_work();

    let written = fs::read_to_string(&path).unwrap();
    assert!(written.contains(SECTION), "{written}");
    assert!(written.contains(PATTERN), "{written}");
    assert!(app.env_modal.is_open());
}

/// `/secrets` replaces a secret in the vault the session's agent reads, without the old or the
/// new value reaching the screen. A remembered secret's file changed, which no watcher sees, so
/// the settings are read again.
#[test_case(SecretScope::Session, false ; "session")]
#[test_case(SecretScope::Remembered, true ; "remembered")]
fn secrets_command_replaces_a_secret_in_the_sessions_vault(scope: SecretScope, reread: bool) {
    const CONFIG_FILE: &str = "caudra.toml";
    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const OLD: &str = "secret-canary-old-4711";
    const NEW: &str = "secret-canary-new-0815";
    const SHOWN: &str = "a secret's value must never reach the screen";
    let directory = TempDir::new().unwrap();
    let path = directory.path().join(CONFIG_FILE);
    let mut app = test_app();
    app.shell_env.config_path = Some(path.clone());
    let vault = SecretVaults::for_session(&app.storage, app.state.session.id);
    vault.set(NAME, SecretValue::new(OLD.into())).unwrap();
    if scope == SecretScope::Remembered {
        remember(&vault, &path, NAME, ForeignEntry::Refuse).unwrap();
    }

    app.execute_command(cmd("/secrets"), 0);
    app.finish_env_work();
    let screen = rendered(&mut app);
    assert!(screen.contains(NAME), "{screen}");
    assert!(!screen.contains(OLD), "{SHOWN}");

    app.update(Msg::Key(key(KeyCode::Char(ENV_EDIT_KEY))));
    app.update(Msg::Paste(NEW.into()));
    assert!(!rendered(&mut app).contains(NEW), "{SHOWN}");
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.finish_env_work();

    let injected: Vec<_> = vault
        .overlay(GENERAL)
        .into_iter()
        .map(|(name, value)| (name, value.into_string().unwrap()))
        .collect();
    assert_eq!(injected, [(NAME.to_owned(), NEW.to_owned())]);
    assert_eq!(app.take_settings_stale(), reread);
    assert!(!rendered(&mut app).contains(NEW), "{SHOWN}");
}

/// The app of a session stored in General, beside a second space.
struct SecondSpace {
    _temp: TempDir,
    _writer: Arc<SessionWriter>,
    storage: StateDir,
    space: SpaceId,
    app: App,
}

impl SecondSpace {
    const CONFIG_FILE: &str = "caudra.toml";
    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const ACTOR: &str = "test";

    fn new() -> Self {
        let (temp, storage, writer, mut app) = tempdir_app();
        app.shell_env.config_path = Some(temp.path().join(Self::CONFIG_FILE));
        app.state.session_mut().set_space(Some(GENERAL));
        app.state.session_mut().save(&storage).unwrap();
        let client = NewSpace {
            name: "Client".to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&storage).unwrap();
        let space = database.spaces().create(client, Self::ACTOR).unwrap().id;
        Self {
            _temp: temp,
            _writer: writer,
            storage,
            space,
            app,
        }
    }

    fn move_session(&self) {
        let database = SessionDatabase::open_state(&self.storage).unwrap();
        let session = [self.app.state.session.id];
        let moved = database
            .spaces()
            .move_sessions(&session, self.space, Self::ACTOR);
        assert_eq!(moved.unwrap(), 1);
    }

    fn open_secrets(&mut self) {
        self.app.execute_command(cmd("/secrets"), 0);
        self.app.finish_env_work();
    }

    /// Moves the selected secret between the session and all sessions.
    fn move_secret(&mut self) {
        self.app.update(Msg::Key(key(KeyCode::Char(ENV_MOVE_KEY))));
        self.app.finish_env_work();
    }

    /// What General and the second space remember.
    fn remembered(&self) -> [Option<String>; 2] {
        [GENERAL, self.space]
            .map(|space| load_remembered_secret(&self.storage, &scoped(space, Self::NAME)).unwrap())
    }
}

/// A session moved to another space while its tab is open remembers secrets there from then on.
#[test]
fn secrets_command_remembers_in_the_space_the_session_moved_to() {
    const VALUE: &str = "secret-canary-4711";
    let mut fixture = SecondSpace::new();
    fixture.move_session();
    let vault = SecretVaults::for_session(&fixture.storage, fixture.app.state.session.id);
    vault
        .set(SecondSpace::NAME, SecretValue::new(VALUE.into()))
        .unwrap();

    fixture.open_secrets();
    fixture.move_secret();

    assert_eq!(fixture.remembered(), [None, Some(VALUE.to_owned())]);
    let screen = rendered(&mut fixture.app);
    assert!(screen.contains("all sessions in Client"), "{screen}");
}

#[test]
fn a_list_of_the_space_the_session_left_changes_no_secret() {
    const VALUES: [&str; 2] = ["secret-canary-4711", "secret-canary-0815"];
    let mut fixture = SecondSpace::new();
    let config = fixture.app.shell_env.config_path.clone().unwrap();
    for (space, value) in [GENERAL, fixture.space].into_iter().zip(VALUES) {
        let key = scoped(space, SecondSpace::NAME);
        let value = SecretValue::new(value.into());
        save_remembered(
            &fixture.storage,
            &config,
            &key,
            &value,
            ForeignEntry::Refuse,
        )
        .unwrap();
    }

    fixture.open_secrets();
    fixture.move_session();
    fixture.move_secret();

    let kept = VALUES.map(|value| Some(value.to_owned()));
    assert_eq!(fixture.remembered(), kept);
    fixture.move_secret();
    assert_eq!(fixture.remembered(), [kept[0].clone(), None]);
}

#[test_case(false, false; "same_path_new_revision_rejects_ready_reply")]
#[test_case(true, false; "replacement_manager_same_path_and_revision_rejects_ready_reply")]
#[test_case(false, true; "same_path_new_revision_resubmits_and_cancels_old_work")]
#[test_case(true, true; "replacement_manager_resubmits_and_cancels_old_work")]
fn pattern_suggestion_reply_is_bound_to_the_captured_manager_context(
    replace: bool,
    resubmit: bool,
) {
    let mut app = test_app();
    let (request, requested) = flume::unbounded();
    app.set_pattern_suggestion_loader(Some(Arc::new(move |project, _| {
        let (reply, receiver) = flume::bounded(1);
        request.send((project, reply)).unwrap();
        receiver
    })));
    let (project, old_reply) = requested.try_recv().unwrap();
    let old_manager = Arc::clone(&app.permissions);
    let old_context = old_manager.pattern_candidate_context();
    assert_eq!(
        app.pending_pattern_suggestions.as_ref().unwrap().revision,
        old_context.1
    );
    if replace {
        app.permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            project.clone(),
            Arc::default(),
        ));
        assert_eq!(app.permissions.pattern_candidate_context(), old_context);
    } else {
        app.permissions.set_project(&project);
        assert_ne!(app.permissions.pattern_candidate_context().1, old_context.1);
    }
    old_reply.send(pattern_suggestion_reply(&project)).unwrap();
    if resubmit {
        app.request_pattern_suggestions();
        assert!(old_reply.is_disconnected());
        let (active, reply) = requested.try_recv().unwrap();
        let pending = app.pending_pattern_suggestions.as_ref().unwrap();
        assert!(pending.owner.ptr_eq(&Arc::downgrade(&app.permissions)));
        assert_eq!(
            pending.revision,
            app.permissions.pattern_candidate_context().1
        );
        reply.send(pattern_suggestion_reply(&active)).unwrap();
        assert_eq!(app.poll_pattern_suggestions(), Dirty::YES);
    } else {
        assert_eq!(app.poll_pattern_suggestions(), Dirty::NO);
        assert!(old_reply.is_disconnected());
    }
    assert!(app.pending_pattern_suggestions.is_none());
}

#[test]
fn btw_usage_settles_into_the_session_ledger() {
    const BTW_MODEL: &str = "btw-model";
    const BTW_COST: f64 = 0.25;
    let mut app = test_app();
    app.state.goal.set("ship it").unwrap();
    app.chats[0].context_size = 1000;

    let (session, published) = flume::unbounded();
    EventSender::new(session, HOST_EVENT_RUN_ID).try_send(AgentEvent::ModelUsage {
        usage: TokenUsage {
            input: 100,
            output: 40,
            cache_read: 900,
            ..Default::default()
        },
        cost: Some(BTW_COST),
        billing: Billing::Api,
        provider: TEST_PROVIDER.into(),
        model: BTW_MODEL.into(),
        purpose: LedgerPurpose::Btw,
        provider_account: None,
    });
    for envelope in published.try_iter() {
        app.update(Msg::Agent(Box::new(envelope)));
    }
    let _ = app.tick();

    assert_eq!(app.state.token_usage.input, 100);
    assert_eq!(app.state.token_usage.cache_read, 900);
    assert_eq!(app.state.cost, Some(BTW_COST));
    assert_eq!(
        app.chats[0].cost,
        Some(BTW_COST),
        "the status bar renders the focused chat's cost, not the session total"
    );
    let billed = &app.state.session.usage_by_model()[&format!("{TEST_PROVIDER}/{BTW_MODEL}")];
    assert_eq!(billed.input, 100);
    assert_eq!(billed.cost, Some(BTW_COST));
    assert_eq!(
        app.state.session.usage_by_purpose()[LedgerPurpose::Btw.storage_name()],
        *billed,
        "the session files the side request under its purpose for /usage"
    );
    assert_eq!(
        app.state.goal.snapshot().unwrap().usage,
        TokenUsage::default(),
        "the session's runtime charges the goal for a side question, so the app alone leaves it"
    );
    assert_eq!(
        app.chats[0].context_size, 1000,
        "btw never enters history, so it must not move the context gauge"
    );
}

#[test]
fn question_btw_footer_and_restored_answer_take_input_ahead_of_workbench() {
    let (mut app, answers) = question_btw_app();
    app.execute_command(cmd("/workbench"), 0);
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let ask = (TEST_AREA.y..TEST_AREA.bottom())
        .flat_map(|row| {
            (TEST_AREA.x..TEST_AREA.right() - 1).map(move |column| Position::new(column, row))
        })
        .find(|position| {
            app.question_form.contains(*position)
                && buffer[(position.x, position.y)].symbol() == "F"
                && buffer[(position.x + 1, position.y)].symbol() == "2"
        })
        .unwrap();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(app.update(mouse_event(kind, ask.x, ask.y)).is_empty());
    }
    assert!(app.btw.is_open());
    app.update(Msg::Key(key(KeyCode::Esc)));
    app.update(Msg::Paste(BTW_FOLLOW_UP.into()));
    assert!(rendered_question(&mut app).contains(&format!("{QUESTION_ANSWER}{BTW_FOLLOW_UP}")));
    assert!(app.workbench.is_open());
    assert_eq!(answers.try_recv(), Err(TryRecvError::Empty));
}

const PRESS_SWALLOWED: &str = "the press that dismisses must not also start a selection";

fn open_peer_manager(app: &mut App) {
    app.open_peer_manager(PeerView::Sessions);
}

#[test_case(open_help_modal    ; "help_modal")]
#[test_case(open_usage_modal   ; "usage_modal")]
#[test_case(open_context_modal ; "context_modal")]
#[test_case(open_logs_modal    ; "logs_modal")]
#[test_case(open_docs_modal    ; "docs_modal")]
#[test_case(open_changelog_modal ; "changelog_modal")]
#[test_case(open_tools_modal   ; "tools_modal")]
#[test_case(open_decisions_modal ; "decisions_modal")]
#[test_case(open_skills_modal  ; "skills_modal")]
#[test_case(open_storage_modal ; "storage_modal")]
#[test_case(open_computers_modal ; "computers_modal")]
#[test_case(open_spaces_modal  ; "spaces_modal")]
#[test_case(open_system_prompt_modal ; "system_prompt_modal")]
#[test_case(open_projection_modal ; "projection_modal")]
#[test_case(open_goal_panel    ; "goal_panel")]
#[test_case(open_autopilot_log ; "autopilot_panel")]
#[test_case(open_model_picker  ; "model_picker")]
#[test_case(open_command_modal ; "command_modal")]
#[test_case(open_relocation_picker ; "relocation_picker")]
#[test_case(open_peer_manager ; "peer_manager")]
fn a_press_outside_a_modal_dismisses_it(open: fn(&mut App)) {
    let mut app = test_app();
    open(&mut app);
    let _ = rendered(&mut app);

    let (column, row) = OUTSIDE_MODAL;
    let actions = app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(actions.is_empty());
    assert!(!app.any_overlay_open(), "{LEFT_STANDING}");
    assert!(app.selection_state.is_none(), "{PRESS_SWALLOWED}");
}

#[test_case(open_help_modal    ; "help_modal")]
#[test_case(open_usage_modal   ; "usage_modal")]
#[test_case(open_context_modal ; "context_modal")]
#[test_case(open_logs_modal    ; "logs_modal")]
#[test_case(open_docs_modal    ; "docs_modal")]
#[test_case(open_changelog_modal ; "changelog_modal")]
#[test_case(open_tools_modal   ; "tools_modal")]
#[test_case(open_decisions_modal ; "decisions_modal")]
#[test_case(open_skills_modal  ; "skills_modal")]
#[test_case(open_storage_modal ; "storage_modal")]
#[test_case(open_computers_modal ; "computers_modal")]
#[test_case(open_spaces_modal  ; "spaces_modal")]
#[test_case(open_system_prompt_modal ; "system_prompt_modal")]
#[test_case(open_projection_modal ; "projection_modal")]
#[test_case(open_goal_panel    ; "goal_panel")]
#[test_case(open_autopilot_log ; "autopilot_panel")]
#[test_case(open_model_picker  ; "model_picker")]
#[test_case(open_command_modal ; "command_modal")]
#[test_case(open_peer_manager ; "peer_manager")]
fn a_press_inside_a_modal_leaves_it_standing(open: fn(&mut App)) {
    let mut app = test_app();
    open(&mut app);
    let _ = rendered(&mut app);

    let (column, row) = MODAL_CENTRE;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(app.any_overlay_open(), "{DISMISSED}");
}

/// The argument prompt is a stage of its own, and a press outside dismisses the
/// whole modal rather than stepping back to the list `Esc` would return to.
#[test]
fn a_press_outside_the_argument_prompt_dismisses_the_whole_command_modal() {
    let mut app = test_app();
    open_argument_prompt(&mut app);
    let _ = rendered(&mut app);
    assert!(app.command_modal.is_open());

    let (column, row) = OUTSIDE_MODAL;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(!app.command_modal.is_open(), "{LEFT_STANDING}");
}

#[test]
fn dragging_picker_row_keeps_overlay_text_selection() {
    let mut app = test_app();
    app.main_chat().push(DisplayMessage::new(
        DisplayRole::Assistant,
        "searchable item".into(),
    ));
    let _ = rendered(&mut app);
    app.run_builtin(BuiltinAction::Search);
    app.route_text_paste("searchable");
    let _ = rendered(&mut app);
    let row = app.search_modal.row_area(0).unwrap();
    let end = (row.x + 4).min(row.right().saturating_sub(1));

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        row.x,
        row.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        end,
        row.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        end,
        row.y,
    ));

    assert!(app.search_modal.is_open());
    assert!(matches!(
        app.selection_state,
        Some(SelectionState::PendingCopy { .. })
    ));
}

#[test]
fn override_shadows_builtin_ctrl_when_no_overlay_open() {
    let mut app = test_app();
    let probe = install_override(&mut app, kb::HELP.code, kb::HELP.modifiers);

    let actions = app.update(Msg::Key(kb::HELP.to_key_event()));

    assert!(actions.is_empty());
    assert!(probe.try_recv().is_some(), "{OVERRIDE_DISPATCHED}");
    assert!(
        !app.help_modal.is_open(),
        "override must consume the key before the built-in HELP handler runs"
    );
}

#[test]
fn ctrl_c_closes_overlay_instead_of_quitting() {
    let mut app = test_app();
    app.help_modal.toggle();
    assert!(app.help_modal.is_open());

    let actions = app.update(Msg::Key(kb::QUIT.to_key_event()));
    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(!app.help_modal.is_open());
    assert!(actions.is_empty());
}

#[test]
fn thinking_toggle_cycles_off_adaptive() {
    let mut app = test_app();
    assert_eq!(app.state.thinking, ThinkingConfig::Off);

    app.execute_command(cmd("/thinking"), 0);
    assert_eq!(app.state.thinking, ThinkingConfig::Adaptive);

    app.execute_command(cmd("/thinking"), 0);
    assert_eq!(app.state.thinking, ThinkingConfig::Off);
}

#[test]
fn shift_tab_cycles_explicit_reasoning_efforts() {
    let mut app = test_app();
    let shift_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT);

    for effort in app.state.model.reasoning_options().effort_ladder() {
        assert!(app.update(Msg::Key(shift_tab)).is_empty());
        assert_eq!(app.state.thinking, ThinkingConfig::Effort(effort.into()));
        let expected = format!("Reasoning effort: {effort}");
        assert_eq!(app.status_bar.flash_text(), Some(expected.as_str()));
    }
    app.update(Msg::Key(shift_tab));
    assert_eq!(app.state.thinking, ThinkingConfig::Off);
}

/// A level is only meaningful against the ladder that declared it, so switching
/// models must restore what was chosen there rather than carrying one model's
/// depth onto another.
#[test]
fn switching_models_restores_the_level_chosen_for_that_model() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let first = app.state.model.clone();
    let second = Model {
        id: "other-model".into(),
        ..first.clone()
    };
    app.prefs
        .remember_thinking(&second.spec(), StoredThinking::Off);

    app.set_thinking("high").unwrap();
    app.update_model(&second);
    assert_eq!(app.state.thinking, ThinkingConfig::Off, "{LEVEL_LEAKED}");

    app.update_model(&first);
    assert_eq!(
        app.state.thinking,
        ThinkingConfig::Effort("high".into()),
        "{LEVEL_LOST_ON_RETURN}"
    );
}

#[test]
fn backtab_representation_cycles_reasoning_effort() {
    let mut app = test_app();

    app.update(Msg::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));

    assert_eq!(app.state.thinking, ThinkingConfig::Effort("minimal".into()));
}

#[test]
fn required_reasoning_wraps_from_max_to_minimal() {
    let mut app = test_app();
    app.state.model.thinking_override = Some(caudra_providers::ThinkingSupport::Required);
    app.state.thinking = ThinkingConfig::Effort("max".into());

    app.update(Msg::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)));

    assert_eq!(app.state.thinking, ThinkingConfig::Effort("minimal".into()));
}

#[test]
fn shift_tab_rejects_model_without_reasoning() {
    let mut app = test_app();
    app.state.model.thinking_override = Some(caudra_providers::ThinkingSupport::No);

    app.update(Msg::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)));

    assert_eq!(app.state.thinking, ThinkingConfig::Off);
    assert_eq!(app.status_bar.flash_text(), Some(THINKING_UNSUPPORTED_MSG));
}

#[test]
fn thinking_unsupported_model_flashes_error() {
    let mut app = test_app();
    app.state.model.thinking_override = Some(caudra_providers::ThinkingSupport::No);

    app.execute_command(cmd("/thinking"), 0);
    assert_eq!(app.state.thinking, ThinkingConfig::Off);
    assert_eq!(app.status_bar.flash_text(), Some(THINKING_UNSUPPORTED_MSG));
}

#[test_case(true, "garbage", THINKING_USAGE ; "unknown_word")]
#[test_case(true, "0", THINKING_USAGE ; "zero_budget")]
#[test_case(false, "low", THINKING_UNSUPPORTED_MSG ; "model_without_thinking")]
fn set_thinking_keeps_state_on_rejected_input(supported: bool, input: &str, expected: &str) {
    let mut app = test_app();
    app.set_thinking("high").unwrap();
    if !supported {
        app.state.model.thinking_override = Some(caudra_providers::ThinkingSupport::No);
    }

    assert_eq!(app.set_thinking(input).unwrap_err(), expected);
    assert_eq!(app.state.thinking, ThinkingConfig::Effort("high".into()));
}

#[test]
fn associated_shifted_slash_opens_leader_help() {
    let mut app = test_app();
    app.update(associated_key(kb::LEADER.to_key_event(), None));
    app.update(associated_key(
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::SHIFT),
        Some("?"),
    ));
    assert!(app.help_modal.is_open());
    assert!(!app.which_key.is_armed());
    assert!(app.input_box.is_empty());
}

#[test_case(true; "release_before_request")]
#[test_case(false; "release_after_request")]
fn associated_enter_release_rearms_initial_permission(release_before: bool) {
    let mut app = test_app();
    app.input_box
        .buffer
        .insert_text(REPORTED_PERMISSION_COMMAND);
    let enter = key(KeyCode::Enter);
    assert!(matches!(
        app.update(associated_key(enter, None)).as_slice(),
        [Action::SendMessage(_)]
    ));
    let release =
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
    if release_before {
        app.update(associated_key(release, None));
    }
    app.update(agent_msg(permission_event(
        REPORTED_PERMISSION_FIRST,
        REPORTED_PERMISSION_COMMAND,
    )));
    if !release_before {
        app.update(associated_key(release, None));
    }
    rendered(&mut app);
    app.update(associated_key(enter, None));
    assert!(!app.permission_prompt.is_open());
    assert!(app.input_box.is_empty());
}

#[test_case(open_docs_modal; "docs_search")]
#[test_case(open_logs_modal; "logs_search")]
#[test_case(open_help_modal; "help_search")]
fn associated_logical_shortcut_opens_a_field_without_inserting_its_text(open: fn(&mut App)) {
    let mut app = test_app();
    open(&mut app);
    app.update(associated_key(
        key(KeyCode::Char('/')),
        Some(KEYBOARD_IMAGE_PATH),
    ));
    assert!(!app.docs_modal.text_input_active());
    assert!(!app.logs_modal.text_input_active());
    assert!(!app.help_modal.text_input_active());
    app.update(associated_key(key(KeyCode::Char('/')), Some("/")));
    assert!(
        app.docs_modal.text_input_active()
            || app.logs_modal.text_input_active()
            || app.help_modal.text_input_active()
    );
    app.update(associated_key(key(KeyCode::Null), Some(KEYBOARD_COMMIT)));
    let screen = rendered_visible_text(&mut app);
    assert!(screen.contains(KEYBOARD_COMMIT));
    assert!(!screen.contains(KEYBOARD_IMAGE_PATH));
    assert!(app.input_box.is_empty());
}

#[test_case(KeyCode::Char('y'); "queued_approval_requires_release_and_fresh_press")]
#[test_case(KeyCode::Enter; "queued_enter_requires_release_and_fresh_press")]
fn reported_permission_keys_preserve_physical_release(approval: KeyCode) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    for id in [REPORTED_PERMISSION_FIRST, REPORTED_PERMISSION_SECOND] {
        app.update(agent_msg(permission_event(id, REPORTED_PERMISSION_COMMAND)));
    }
    rendered(&mut app);
    assert!(dispatch_reported_key(&mut app, key(approval), KeyEventKind::Press).is_empty());
    assert_eq!(
        app.permission_prompt.request_id(),
        Some(REPORTED_PERMISSION_SECOND)
    );
    rendered(&mut app);
    assert!(dispatch_reported_key(&mut app, key(approval), KeyEventKind::Repeat).is_empty());
    assert_eq!(
        app.permission_prompt.request_id(),
        Some(REPORTED_PERMISSION_SECOND)
    );
    assert!(dispatch_reported_key(&mut app, key(approval), KeyEventKind::Release).is_empty());
    assert_eq!(
        app.permission_prompt.request_id(),
        Some(REPORTED_PERMISSION_SECOND)
    );
    assert!(dispatch_reported_key(&mut app, key(approval), KeyEventKind::Press).is_empty());
    assert!(!app.permission_prompt.is_open());
}

#[test_case(KeyCode::Char('y'); "approval")]
#[test_case(KeyCode::Enter; "initial_choice")]
#[test_case(KeyCode::Esc; "denial")]
fn physical_release_between_requests_rearms_the_next_prompt(code: KeyCode) {
    let mut app = test_app();
    app.permission_prompt.open(
        REPORTED_PERMISSION_FIRST.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    rendered(&mut app);
    dispatch_reported_key(&mut app, key(code), KeyEventKind::Press);
    assert!(!app.permission_prompt.is_open());
    dispatch_reported_key(&mut app, key(code), KeyEventKind::Release);
    app.permission_prompt.open(
        REPORTED_PERMISSION_SECOND.into(),
        ToolKey::native("bash"),
        vec![REPORTED_PERMISSION_COMMAND.into()],
        None,
    );
    rendered(&mut app);
    dispatch_reported_key(&mut app, key(code), KeyEventKind::Press);
    assert!(!app.permission_prompt.is_open());
}

#[test_case(KeyEventKind::Press; "legacy_editing_and_navigation")]
#[test_case(KeyEventKind::Repeat; "reported_autorepeat_editing_and_navigation")]
fn reported_key_routing_preserves_composer_editing(kind: KeyEventKind) {
    let mut app = test_app();
    app.update(Msg::Paste("ab".into()));
    dispatch_reported_key(&mut app, key(KeyCode::Left), kind);
    dispatch_reported_key(&mut app, key(KeyCode::Left), KeyEventKind::Release);
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), KeyEventKind::Release);
    assert_eq!(app.input_box.buffer.value(), "aXb");
    dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    assert_eq!(app.input_box.buffer.value(), "ab");
    dispatch_reported_key(&mut app, key(KeyCode::Backspace), KeyEventKind::Release);
    assert_eq!(app.input_box.buffer.value(), "ab");
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn logs_filter_preserves_edit_repeats_without_repeating_log_actions(kind: KeyEventKind) {
    let mut app = test_app();
    app.logs_modal.open();
    assert!(
        dispatch_reported_key(&mut app, key(KeyCode::Char('/')), KeyEventKind::Repeat).is_empty()
    );
    assert!(!app.logs_modal.text_input_active());
    app.update(Msg::Key(key(KeyCode::Char('/'))));
    assert!(app.logs_modal.text_input_active());
    app.update(Msg::Paste(REPEAT_FIELD_TEXT.into()));
    dispatch_reported_key(&mut app, key(KeyCode::Char('q')), kind);
    let extended = format!("{REPEAT_FIELD_TEXT}q");
    assert!(rendered(&mut app).contains(&extended));
    dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    let screen = rendered(&mut app);
    assert!(screen.contains(REPEAT_FIELD_TEXT));
    assert!(!screen.contains(&extended));
    for event in [
        key(KeyCode::Enter),
        key(KeyCode::Esc),
        kb::QUIT.to_key_event(),
    ] {
        assert!(dispatch_reported_key(&mut app, event, KeyEventKind::Repeat).is_empty());
        assert!(app.logs_modal.text_input_active());
    }
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(!app.logs_modal.text_input_active());
    for code in [KeyCode::Char('q'), KeyCode::Char('/')] {
        assert!(dispatch_reported_key(&mut app, key(code), KeyEventKind::Repeat).is_empty());
        assert!(app.logs_modal.is_open());
        assert!(!app.logs_modal.text_input_active());
    }
    app.update(Msg::Key(key(KeyCode::Char('q'))));
    assert!(!app.logs_modal.is_open());
    assert!(app.input_box.is_empty());
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn docs_query_preserves_edit_repeats_without_repeating_docs_actions(kind: KeyEventKind) {
    let mut app = test_app();
    open_docs_modal(&mut app);
    assert!(
        dispatch_reported_key(&mut app, key(KeyCode::Char('/')), KeyEventKind::Repeat).is_empty()
    );
    assert!(!app.docs_modal.text_input_active());
    app.update(Msg::Key(key(KeyCode::Char('/'))));
    assert!(app.docs_modal.text_input_active());
    app.update(Msg::Paste(REPEAT_FIELD_TEXT.into()));
    dispatch_reported_key(&mut app, key(KeyCode::Char('q')), kind);
    let extended = format!("{REPEAT_FIELD_TEXT}q");
    assert!(rendered(&mut app).contains(&extended));
    dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    let screen = rendered(&mut app);
    assert!(screen.contains(REPEAT_FIELD_TEXT));
    assert!(!screen.contains(&extended));
    for event in [
        key(KeyCode::Enter),
        key(KeyCode::Esc),
        kb::QUIT.to_key_event(),
    ] {
        assert!(dispatch_reported_key(&mut app, event, KeyEventKind::Repeat).is_empty());
        assert!(app.docs_modal.text_input_active());
    }
    app.update(Msg::Key(key(KeyCode::Esc)));
    assert!(!app.docs_modal.text_input_active());
    for code in [KeyCode::Char('q'), KeyCode::Char('/')] {
        assert!(dispatch_reported_key(&mut app, key(code), KeyEventKind::Repeat).is_empty());
        assert!(app.docs_modal.is_open());
        assert!(!app.docs_modal.text_input_active());
    }
    app.update(Msg::Key(key(KeyCode::Char('q'))));
    assert!(!app.docs_modal.is_open());
    assert!(app.input_box.is_empty());
}

#[test_case(KeyCode::Char('d'); "discard")]
#[test_case(KeyCode::Char('s'); "save")]
#[test_case(KeyCode::Char('c'); "cancel")]
#[test_case(KeyCode::Enter; "selected_answer")]
fn workbench_confirmation_never_inherits_text_repeat_ownership(code: KeyCode) {
    let (_dir, path, mut app) = workbench_repeat_editor();
    app.update(Msg::Key(key(KeyCode::End)));
    app.update(Msg::Key(key(KeyCode::Char('X'))));
    app.update(Msg::Key(kb::LEADER.to_key_event()));
    app.update(Msg::Key(KeyEvent::new(
        workbench_keys::CLOSE_TAB.code,
        workbench_keys::CLOSE_TAB.modifiers,
    )));
    assert!(!app.workbench.text_input_active());
    assert!(dispatch_reported_key(&mut app, key(code), KeyEventKind::Repeat).is_empty());
    assert!(!app.workbench.text_input_active());
    assert_eq!(app.workbench.layout().tabs, vec![path.clone()]);
    assert_eq!(fs::read_to_string(&path).unwrap(), REPEAT_FIELD_TEXT);
    app.update(Msg::Key(key(KeyCode::Char('c'))));
    assert!(app.workbench.text_input_active());
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn review_note_preserves_edit_repeats_without_repeating_note_actions(kind: KeyEventKind) {
    let mut app = test_app();
    app.review.open(
        DisplaySource::AssistantText(ItemId::generate()),
        ReviewTarget {
            lines: vec![Line::raw(REPEAT_FIELD_TEXT)],
            provenance: None,
            label: ASSISTANT_LABEL,
        },
    );
    rendered(&mut app);
    app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(app.review.text_input_active());
    app.update(Msg::Paste(REPEAT_FIELD_TEXT.into()));
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    assert!(rendered(&mut app).contains(&format!("{REPEAT_FIELD_TEXT}X")));
    for _ in 0..2 {
        dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    }
    let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(dispatch_reported_key(&mut app, save, KeyEventKind::Repeat).is_empty());
    assert!(app.review.text_input_active());
    app.update(Msg::Key(save));
    assert!(!app.review.text_input_active());
    assert_eq!(app.review.notes_pending(), 1);
    assert!(
        dispatch_reported_key(&mut app, key(KeyCode::Char('d')), KeyEventKind::Repeat).is_empty()
    );
    assert_eq!(app.review.notes_pending(), 1);
    assert!(dispatch_reported_key(&mut app, save, KeyEventKind::Repeat).is_empty());
    assert!(app.review.is_open());
    app.update(Msg::Key(save));
    assert!(!app.review.is_open());
    assert!(
        app.input_box
            .expanded_text()
            .contains(&format!("\n{REPEAT_FIELD_EDITED}\n</note>"))
    );
}

const CD_SHELL_ID: &str = "cd-shell";

const CD_SHELL_COMMAND: &str = "pwd";

/// A running shell card's annotation closing on its deadline, which it only
/// does when there is no directory to name after it.
const NO_WORKDIR_ANNOTATION: &str = "(2m timeout)";

const CD_TRANSCRIPT_MSG: &str =
    "a command sent to the directory a cd moved into is not named as running elsewhere";

/// The compiler holds every new chat to being given the session's directory,
/// but nothing holds a `cd` to handing the transcript the new one.
#[test]
fn a_cd_moves_the_directory_the_transcript_resolves_against() {
    let dir = TempDir::new().expect("a temporary directory");
    let mut app = app_without_splash();
    change_directory(&mut app, dir.path());

    let AgentEvent::ToolStart(mut start) = tool_start(CD_SHELL_ID, SHELL_TOOL_NAME) else {
        unreachable!()
    };
    start.raw_input = Some(serde_json::json!({
        "command": CD_SHELL_COMMAND,
        "workdir": dir.path(),
    }));
    app.update(agent_msg(AgentEvent::ToolStart(start)));

    let screen = rendered(&mut app);
    assert!(
        screen.contains(NO_WORKDIR_ANNOTATION),
        "{CD_TRANSCRIPT_MSG}: {screen}"
    );
}

#[test]
fn run_builtin_file_picker_opens_modal() {
    let mut app = test_app();
    assert!(app.run_builtin(BuiltinAction::FilePicker).is_empty());
    assert!(app.file_picker.is_open());
}

/// 43 columns of model id, which puts `/usage`'s row well past an 80-column
/// terminal and leaves the cost column off the modal.
const LONG_SPEND_MODEL: &str = "a-model-with-a-deliberately-long-identifier";

const LONG_SPEND_TEXT: &str = "0.750";

const PANS_TO_SPEND_END: usize = 16;

const CLIPPED_COST: &str = "the cost column must start off the edge of a narrow modal";

const WHEEL_DROPPED: &str = "a sideways wheel over a clipped modal must pan it";

fn app_with_wide_spend() -> App {
    let mut app = test_app();
    app.state.session_mut().add_model_usage(
        LONG_SPEND_MODEL,
        LedgerPurpose::Chat,
        StoredTokenUsage {
            input: 1_000_000,
            cost: Some(0.75),
            ..StoredTokenUsage::default()
        },
    );
    app.execute_command(cmd("/usage"), 0);
    app
}

/// The wheel used to be dropped outright while a modal was open, which left the
/// clipped half of a wide table unreachable by pointer.
#[test]
fn a_sideways_wheel_pans_the_modal_it_is_over() {
    let mut app = app_with_wide_spend();

    assert!(
        !rendered(&mut app).contains(LONG_SPEND_TEXT),
        "{CLIPPED_COST}"
    );

    for _ in 0..PANS_TO_SPEND_END {
        app.update(mouse_event(MouseEventKind::ScrollRight, 5, 5));
    }

    assert!(
        rendered(&mut app).contains(LONG_SPEND_TEXT),
        "{WHEEL_DROPPED}"
    );
}

/// The chord reaches the modal the same way the wheel does, and the transcript
/// behind it never sees either while one is open.
#[test]
fn the_pan_chord_reaches_an_open_modal() {
    let mut app = app_with_wide_spend();
    let _ = rendered(&mut app);

    for _ in 0..PANS_TO_SPEND_END {
        app.update(Msg::Key(kb::PAN_RIGHT.to_key_event()));
    }

    assert!(
        rendered(&mut app).contains(LONG_SPEND_TEXT),
        "{WHEEL_DROPPED}"
    );
}

#[test]
fn deleting_the_last_stash_entry_closes_the_picker() {
    let (_tmp, mut app) = stash_app();
    app.update(Msg::Paste("only".into()));
    app.execute_command(cmd("/stash"), 0);
    app.execute_command(cmd("/stash list"), 0);

    let delete = KeyEvent::new(kb::DELETE.code, kb::DELETE.modifiers);
    app.update(Msg::Key(delete));
    app.update(Msg::Key(delete));

    assert!(!app.stash_picker.is_open());
    assert!(stash_entries(&app).is_empty());
}

const QUIT_REACHABLE: &str =
    "Ctrl+C without a selection must still reach quit, or the workbench traps the session";

#[test]
fn ctrl_c_is_not_swallowed_by_an_open_workbench() {
    let mut app = open_workbench();
    let actions = app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert!(
        actions.iter().any(|a| matches!(a, Action::ManualExit)),
        "{QUIT_REACHABLE}"
    );
}

#[test_case(chord::HELP, "Keybindings" ; "help")]
#[test_case(chord::MODEL_PICKER, "Model" ; "model_picker")]
fn a_chord_that_opens_a_modal_draws_it_over_the_workbench(bind: Bind, needle: &str) {
    let mut app = open_workbench();
    press_chord(&mut app, bind);

    let frame = rendered(&mut app);

    assert!(frame.contains(needle), "{OVERLAY_HIDDEN}");
}
