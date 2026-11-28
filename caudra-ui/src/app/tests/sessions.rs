use super::*;
use caudra_agent::session::scheduler::{
    WAKES_SUPPRESSED_RUN_CANCELLED, WAKES_SUPPRESSED_RUN_MAX_TURNS,
};
use caudra_storage::background::{BackgroundLookup, StoredTranscript, TaskRecord, TranscriptWrite};
use caudra_storage::sessions::{RuntimeRetry, SessionDatabase};
use caudra_storage::turn_totals::TurnTotals;
use test_case::test_case;

const SETUP_MEDIUM_EFFORT: &str = "medium";

const RESET_DRAFT: &str = "a draft the reset keeps";

const MENTION_NOT_OPENED: &str = "clicking a mention must open the workbench at the file it names";

const GOAL_EVALUATIONS: u32 = 3;

const GOAL_ELAPSED_MS: u64 = 90_000;

const GOAL_PROGRESS_SURVIVES: &str =
    "an active goal must resume with the spend and count it already had";

const GENERATED_TITLE: &str = "Named on demand";

const PICKER_MISSED_IT: &str = "the picker lists stored sessions from this workspace";

const PICKER_KEPT_IT: &str = "a session erased from the store must leave the list with it";

const PICKER_NEEDS_ROWS: &str = "the list has to be longer than one row for an end to exist";

/// Stored sessions beyond the one this process has open.
const PICKER_ROWS: usize = 3;

const STOPPED_TASK_NOT_RETARGETED: &str = "a stopped task must keep a pick for its continuation";

const RESUMED_PROMPT: &str = "carry me over";

/// Stands in for a size the provider measured, baseline included.
const MEASURED_CONTEXT: u32 = 100_000;

/// The rewind fixture holds a few dozen bytes of chat, far below this, so it
/// doubles as the window the gauge is allowed to land in.
const SMALL_HISTORY: u32 = 1_000;

/// The idle preview is the next message's run: the selected mode with the
/// session's plan binding, whatever mode created it.
#[test_case(true, ContextBuiltinState::Declared, None; "bound")]
#[test_case(false, ContextBuiltinState::Disabled, Some(PLAN_REQUIRED); "unbound")]
fn tools_preview_idle_build_follows_the_session_plan(
    bound: bool,
    state: ContextBuiltinState,
    reason: Option<&str>,
) {
    let mut app = tools_preview_app();
    if !bound {
        app.state.plan = PlanState::None;
    }
    app.execute_tools();
    assert_eq!(app.tools_basis, SELECTED_BUILD_TOOLS);
    let snapshot = app.tools_snapshot.held().unwrap();
    assert_eq!(snapshot.mode, AgentMode::Build);
    assert_eq!(snapshot.inventory.builtins.tools[0].state, state);
    assert_eq!(snapshot.inventory.builtins.tools[0].reason, reason);
    app.state.plan = if bound {
        PlanState::None
    } else {
        PlanState::RemoteDrafting(PlanRef::new(COMMITTED_PLAN_REF).unwrap())
    };
    assert_eq!(app.poll_tools_snapshot(), Dirty::YES);
    assert_ne!(
        app.tools_snapshot.held().unwrap().inventory.builtins.tools[0].state,
        state
    );
}

#[test]
fn reset_session_clears_exit_request_source() {
    let mut app = test_app();
    app.exit_on_done = true;
    app.last_exit = Some(Instant::now());
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::Done {
        usage: TokenUsage::default(),
        num_turns: 1,
        reason: DoneReason::EndTurn,
    }));

    app.reset_session();

    assert_eq!(app.exit_request, ExitRequest::None);
    assert!(app.last_exit.is_none());
}

#[test]
fn a_refused_reset_keeps_the_session_and_reports_why() {
    let mut app = test_app();
    app.cancelling_run = Some(app.run_id);
    let id = app.state.session.id;

    assert_eq!(
        app.try_reset_session().err().as_deref(),
        Some(REVERT_BUSY_MSG)
    );
    assert_eq!(app.state.session.id, id);
    assert_eq!(app.status_bar.flash_text(), None);
}

const LEVEL_UNSET: &str = "no level has been chosen yet";

const LEVEL_UNSAVED: &str = "the chosen level must reach disk to survive a restart";

#[test_case(false; "stale_main_run")]
#[test_case(true; "unowned_task")]
fn activity_rejects_stale_or_unowned_events(task: bool) {
    let mut app = test_app();
    app.run_id = 2;
    for event in [
        AgentEvent::UserExchangeAdmitted {
            group_id: MessageId::generate(),
        },
        turn_complete(TokenUsage::default(), MAIN_MODEL, None),
    ] {
        app.update(Msg::Agent(Box::new(Envelope {
            event,
            task: task.then(|| {
                Arc::new(TaskProvenance {
                    session_id: app.state.session.id,
                    task_id: ACTIVITY_TASK.into(),
                    invocation_id: ACTIVITY_TASK.into(),
                })
            }),
            subagent: None,
            run_id: if task { app.run_id } else { 1 },
        })));
    }
    app.update(subagent_msg_with_run_id(
        AgentEvent::UserExchangeAdmitted {
            group_id: MessageId::generate(),
        },
        ACTIVITY_TASK,
        None,
        app.run_id,
    ));

    assert_eq!(
        app.state.session.meta.activity,
        Some(SessionActivity::new())
    );
}

#[test]
fn activity_does_not_count_history_snapshots_or_done_replay() {
    let mut app = streaming_app_with_history();
    for _ in 0..2 {
        app.checkpoint();
        app.update(agent_msg(AgentEvent::SubagentHistory {
            task_id: ACTIVITY_TASK.into(),
            parent_tool_use_id: ACTIVITY_TASK.into(),
            root_tool_use_id: ACTIVITY_TASK.into(),
            name: ACTIVITY_TASK.into(),
            model: MAIN_MODEL.into(),
            messages: vec![
                Message::user(ACTIVITY_PROMPT.into()),
                fork_reply(FORK_FIRST_REPLY),
            ],
            spec: None,
        }));
        end_turn(&mut app);
    }

    assert!(!app.state.session.messages().is_empty());
    assert!(!app.state.session.subagent_messages()[ACTIVITY_TASK].is_empty());
    assert_eq!(
        app.state.session.meta.activity,
        Some(SessionActivity::new())
    );
}

#[test]
fn activity_survives_revert_and_model_change_but_new_session_starts_empty() {
    let (_tmp, _dir, writer, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user(ACTIVITY_PROMPT.into()),
        fork_reply(FORK_FIRST_REPLY),
        Message::user(ACTIVITY_PROMPT.into()),
        fork_reply(FORK_FIRST_REPLY),
    ]);
    let first_reply = items[1].id;
    app.state.session_mut().replace_messages(items);
    let mut activity = SessionActivity::new();
    activity.user_exchanges = 10;
    activity.main_model_turns = 20;
    activity.subagent_model_turns = 30;
    app.state.session_mut().meta.activity = Some(activity.clone());
    app.restore_display();

    app.revert_to(first_reply, RestoreMode::Conversation);
    app.restored_actions();
    app.state.update_model(&test_model());
    app.checkpoint();
    assert_eq!(app.state.session.meta.activity.as_ref(), Some(&activity));
    app.unrevert();
    app.restored_actions();
    assert_eq!(app.state.session.meta.activity.as_ref(), Some(&activity));

    let forked = app
        .fork_at(DisplaySource::AssistantText(first_reply))
        .unwrap();
    let inherited = forked.session.meta.activity.as_ref().unwrap();
    assert_eq!(inherited.user_exchanges, 1);
    assert_eq!(inherited.main_model_turns, 0);
    assert_eq!(inherited.subagent_model_turns, 0);
    assert!(!inherited.complete);
    assert_eq!(app.state.session.meta.activity.as_ref(), Some(&activity));

    app.reset_session();
    assert_eq!(
        app.state.session.meta.activity,
        Some(SessionActivity::new())
    );
    drain_writer(app, writer);
}

#[test]
fn summarized_draft_checkpoints_and_restores() {
    let mut app = test_app();
    app.update(Msg::Paste("a\nb\nc".into()));
    app.checkpoint_with(Duration::ZERO);

    assert_eq!(
        app.state.session.meta.input_draft.as_deref(),
        Some("a\nb\nc ")
    );
    assert_eq!(app.state.session.meta.input_draft_pastes.len(), 1);
    assert_eq!(
        app.state.session.meta.input_draft_pastes.first(),
        Some(&StoredPasteRange { start: 0, end: 5 })
    );

    app.input_box.discard();
    app.restore_display();
    assert_eq!(app.input_box.buffer.display_text(), "[Pasted 3 lines] ");
    assert_eq!(app.input_box.buffer.expanded_text(), "a\nb\nc ");
}

#[test]
fn a_runtime_keeping_client_state_gets_what_the_record_saves_once_per_change() {
    const OFFERED: &str = "the runtime must get the client state the record saves, once a change";
    let (control, requests) = SessionController::channel(ControlCapabilities::all());
    let mut app = test_app();
    app.client_state_sink = Some(ClientStateSink::new(Arc::new(control)));
    let offered = |app: &mut App| {
        app.checkpoint_with(Duration::ZERO);
        app.checkpoint_with(Duration::ZERO);
        requests
            .try_iter()
            .map(|request| match request {
                SessionRequest::Command(SessionCommand::SaveClientState { state, .. }) => *state,
                _ => panic!("{OFFERED}"),
            })
            .collect::<Vec<_>>()
    };

    app.update(Msg::Paste("a\nb\nc".into()));
    let [typed] = offered(&mut app).try_into().expect(OFFERED);
    let meta = &app.state.session.meta;
    assert_eq!(
        (&typed.draft, &typed.draft_pastes),
        (&meta.input_draft, &meta.input_draft_pastes),
        "{OFFERED}"
    );
    app.input_box.discard();
    let [cleared] = offered(&mut app).try_into().expect(OFFERED);

    assert_eq!(cleared, ClientState::default(), "{OFFERED}");
}

#[test]
fn a_runtime_keeping_client_state_gets_draft_changes_once_per_soft_delay() {
    const COALESCED: &str = "draft changes within the soft delay must reach the runtime once";
    const SOFT_DELAY: Duration = Duration::from_secs(3600);
    let (control, requests) = SessionController::channel(ControlCapabilities::all());
    let mut app = test_app();
    app.client_state_sink = Some(ClientStateSink::new(Arc::new(control)));
    let offered_drafts = |app: &mut App, soft_delay: Duration| {
        app.checkpoint_with(soft_delay);
        requests
            .try_iter()
            .map(|request| match request {
                SessionRequest::Command(SessionCommand::SaveClientState { state, .. }) => {
                    state.draft
                }
                _ => panic!("{COALESCED}"),
            })
            .collect::<Vec<_>>()
    };

    app.update(Msg::Paste("a".into()));
    let first = offered_drafts(&mut app, SOFT_DELAY);
    app.update(Msg::Paste("b".into()));
    let within_delay = offered_drafts(&mut app, SOFT_DELAY);
    let flushed = offered_drafts(&mut app, Duration::ZERO);

    assert_eq!(first.len(), 1, "{COALESCED}");
    assert!(within_delay.is_empty(), "{COALESCED}");
    assert_eq!(
        flushed,
        [app.state.session.meta.input_draft.clone()],
        "{COALESCED}"
    );
}

/// The event exists so plugins can drop what belonged to the session that
/// ended. Naming its replacement makes every such handler a no-op.
#[test]
fn session_reset_names_the_session_that_ended() {
    let mut app = test_app();
    let (handle, probe) = caudra_lua::test_support::probed_event_handle();
    app.lua_event_handle = handle;
    let ended = app.state.session.id.to_string();

    app.reset_session();

    let (event, data) = probe.try_recv_autocmd().expect("SessionReset fired");
    assert_eq!(event, "SessionReset");
    assert_eq!(data["session_id"], serde_json::json!(ended));
    assert_ne!(
        app.state.session.id.to_string(),
        ended,
        "reset must have installed a different session, or this proves nothing"
    );
}

#[test]
fn reset_session_clears_drafting_plan_in_build_mode() {
    let mut app = test_app();
    app.state.mode = Mode::Build;
    app.state.plan = PlanState::Drafting(PathBuf::from("leftover.md"));
    app.reset_session();
    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(app.state.plan, PlanState::None);
}

const BATCH_SOURCE: &str = "native";

const BATCH_TOKENS: u32 = 100;

const BATCH_MS: u64 = 90;

/// Each child a batch ran lands in `/tools` as its own call beside the batch,
/// a refused one as denied, and the rows still add up to the tokens the
/// batch's answer cost: the children's sections are part of that answer.
#[test_case([10, 20, 30], [10, 20, 30], 40 ; "children_inside_the_batch_figure")]
#[test_case([50, 40, 30], [50, 40, 10], 0 ; "children_past_the_batch_figure_are_clamped")]
fn a_batch_counts_each_child_it_ran(
    child_tokens: [u32; 3],
    expected_child_tokens: [u32; 3],
    expected_batch_tokens: u32,
) {
    use caudra_agent::tools::{BATCH_TOOL_NAME, FILE_GREP_TOOL_NAME, FILE_READ_TOOL_NAME};
    use caudra_storage::tool_ledger::ToolOutcome;

    const CHILDREN: [(&str, ToolOutcome, u64); 3] = [
        (FILE_READ_TOOL_NAME, ToolOutcome::Ok, 5),
        (FILE_GREP_TOOL_NAME, ToolOutcome::NotFound, 7),
        (SHELL_TOOL_NAME, ToolOutcome::Denied, 0),
    ];

    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let entries = CHILDREN
        .iter()
        .zip(child_tokens)
        .map(
            |(&(tool, outcome, duration_ms), model_tokens)| BatchToolEntry {
                model_suffix: None,
                tool: tool.into(),
                effect: ToolEffect::Unknown,
                summary: String::new(),
                status: BatchToolStatus::Error,
                input: None,
                raw_input: None,
                output: None,
                annotation: None,
                refused: outcome == ToolOutcome::Denied,
                accounting: ToolAccounting {
                    duration_ms,
                    source: Some(BATCH_SOURCE.into()),
                    outcome: Some(outcome),
                    model_tokens,
                    ..ToolAccounting::default()
                },
                provenance: None,
                revised: false,
            },
        )
        .collect();
    let done = ToolDoneEvent {
        id: "t1".into(),
        tool: BATCH_TOOL_NAME.into(),
        output: ToolOutput::Batch {
            entries,
            text: String::new(),
        },
        accounting: ToolAccounting {
            duration_ms: BATCH_MS,
            source: Some(BATCH_SOURCE.into()),
            outcome: Some(ToolOutcome::Ok),
            model_tokens: BATCH_TOKENS,
            ..ToolAccounting::default()
        },
        is_error: false,
        ..ToolDoneEvent::error("t1".into(), String::new())
    };
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(done))));

    let usage = app.state.session.tool_usage();
    let rows: Vec<_> = usage
        .iter()
        .map(|row| (row.tool.as_str(), row.outcome, row.duration_ms, row.tokens))
        .collect();
    let mut expected: Vec<_> = CHILDREN
        .iter()
        .zip(expected_child_tokens)
        .map(|(&(tool, outcome, duration_ms), tokens)| {
            (tool, outcome, duration_ms, u64::from(tokens))
        })
        .collect();
    expected.push((
        BATCH_TOOL_NAME,
        ToolOutcome::Ok,
        BATCH_MS,
        u64::from(expected_batch_tokens),
    ));
    assert_eq!(rows, expected);
    assert_eq!(usage.iter().map(|row| row.calls).sum::<u64>(), 4);
    assert_eq!(
        usage.iter().map(|row| row.tokens).sum::<u64>(),
        u64::from(BATCH_TOKENS)
    );
}

/// A prediction is not session state: a snapshot taken while one is on screen
/// must not record a subagent that may never exist.
#[test]
fn a_checkpoint_taken_over_a_prediction_records_no_subagent() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(delegation_msg(vec![delegation(
        DELEGATE_ID,
        Some(DELEGATE_NAME),
        Some(DELEGATE_PROMPT),
    )]));
    app.checkpoint();
    assert!(app.state.session.subagents().is_empty());
}

const RESTORED_COST: f64 = 0.42;

/// Counters big enough that re-pricing them could never land on
/// [`RESTORED_COST`], so a total derived from them stands out.
const RESTORED_TOKENS: TokenUsage = TokenUsage {
    input: 1_000_000,
    output: 0,
    cache_creation: 0,
    cache_read: 0,
};

const RESTORED_MODEL: &str = "model-that-ran-before";

const COST_WAS_NOT_BILLED: &str = "the turn must bill something for the reset to prove anything";

/// A new session opens on a clean bill. The total is never re-derived from the
/// counters, so anything left behind here follows the user forever.
#[test]
fn reset_session_clears_the_bill_and_the_model_breakdown() {
    let mut app = streaming_app();
    app.update(main_turn());
    app.update(billed_turn(SUBSCRIPTION_TURN_COST, Billing::Subscription));
    assert_eq!(app.state.cost, MAIN_COST, "{COST_WAS_NOT_BILLED}");
    assert_eq!(
        app.state.subscription_cost,
        Some(SUBSCRIPTION_TURN_COST),
        "{COST_WAS_NOT_BILLED}"
    );

    app.reset_session();

    assert_eq!(spend_shown(&app), [None; 4]);
    assert!(app.state.session.usage_by_model().is_empty());
}

/// The restored bill is a running total later turns add to, so a resumed
/// session shows what it paid back then plus what it pays now, never its
/// counters re-priced at today's rates.
#[test]
fn resumed_session_keeps_adding_to_the_restored_bill() {
    let mut app = test_app();
    let mut stored = AppSession::new("test-model", "/tmp");
    stored.token_usage = RESTORED_TOKENS;
    stored.add_model_usage(
        RESTORED_MODEL,
        LedgerPurpose::Chat,
        RESTORED_TOKENS.billed(Some(RESTORED_COST), Billing::Api),
    );

    app.apply_loaded_session(stored, &test_model()).unwrap();
    assert_eq!(app.state.cost, Some(RESTORED_COST));
    assert_eq!(app.chats[0].cost, Some(RESTORED_COST));

    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(main_turn());

    assert_eq!(app.state.cost, Some(RESTORED_COST + MAIN_COST.unwrap()));
}

#[test]
fn a_pick_for_a_stopped_task_waits_for_its_continuation() {
    let mut app = app_with_subagent();
    finish_subagent(&mut app, TASK_ID, false);
    app.subagent_history = Some(SubagentHistoryStore::seeded_with_specs(
        HashMap::from([(
            TASK_ID.into(),
            Arc::new(vec![Message::user(STOPPED_TASK_PROMPT.into())]),
        )]),
        HashMap::from([(
            TASK_ID.into(),
            caudra_storage::sessions::StoredSubagentTaskSpec::default(),
        )]),
    ));
    let mut model = other_model();
    let provider = caudra_providers::provider::from_model_fallback(
        &mut model,
        caudra_providers::Timeouts::default(),
    );

    app.switch_task(TASK_ID, SettingsChange::model(Arc::from(provider), model));

    let stored = &app.state.session.subagent_task_specs()[TASK_ID];
    assert_eq!(
        stored.model.as_deref(),
        Some(OTHER_MODEL_SPEC),
        "{STOPPED_TASK_NOT_RETARGETED}"
    );
    assert_eq!(app.chats[1].model_id.as_deref(), Some(OTHER_MODEL_SPEC));
}

/// The task's own lease may already have ended when the runtime live-switched it, so only
/// the runtime's answer tells the two apart.
#[test_case(false ; "a_live_switch_on_a_task_its_store_holds_stopped")]
#[test_case(true ; "a_retarget")]
fn a_remote_task_switch_shows_what_the_runtime_did(retargeted: bool) {
    let mut app = app_with_subagent();
    let stopped = caudra_storage::sessions::StoredSubagentTaskSpec::default();
    app.subagent_history = Some(SubagentHistoryStore::seeded_with_specs(
        HashMap::from([(TASK_ID.into(), Arc::new(Vec::new()))]),
        HashMap::from([(TASK_ID.into(), stopped)]),
    ));
    let change = SettingsChange::thinking(ThinkingConfig::Off);
    let spec = caudra_storage::sessions::StoredSubagentTaskSpec {
        thinking: Some(ThinkingConfig::Off.into()),
        ..Default::default()
    };
    let switched = if retargeted {
        TaskSwitched::Retargeted(spec.clone())
    } else {
        TaskSwitched::Live
    };

    app.task_switched(TASK_ID, change, &switched);

    let applies = if retargeted {
        live_switch::NEXT_CONTINUATION
    } else {
        live_switch::NEXT_REQUEST
    };
    assert!(
        app.status_bar
            .flash_text()
            .is_some_and(|flash| flash.ends_with(applies)),
        "{:?}",
        app.status_bar.flash_text()
    );
    assert_eq!(
        app.state.session.subagent_task_specs().get(TASK_ID),
        retargeted.then_some(&spec)
    );
}

const RESUME_PINS_BOTTOM: &str = "resuming must put the transcript back on its last line";

const RESUME_NEEDS_SCROLLBACK: &str = "the transcript must outgrow its viewport to scroll at all";

const NAV_KEYS_ARE_BARE: &str = "a modifier would put the key back out of the composer's reach";

enum ScrolledChat {
    Main,
    ReadOnlyTask,
    SteerableTask,
}

/// Scrolling is claimed in `handle_global_key`, ahead of the main/subagent
/// split, so one press moves whichever transcript is focused.
#[test_case(ScrolledChat::Main ; "main_chat")]
#[test_case(ScrolledChat::ReadOnlyTask ; "read_only_task")]
#[test_case(ScrolledChat::SteerableTask ; "steerable_task")]
fn transcript_scroll_keys_reach_every_chat(chat: ScrolledChat) {
    let (mut app, _steer_rx) = match chat {
        ScrolledChat::Main => (main_chat_app(), None),
        ScrolledChat::ReadOnlyTask => (read_only_task_app(), None),
        ScrolledChat::SteerableTask => {
            let (app, steer_rx) = steerable_task_app();
            (app, Some(steer_rx))
        }
    };
    fill_transcript(&mut app);
    let half = app.active_chat().half_page() as u32;

    // The first page press is what hands a composer-owning chat its focus.
    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    app.update(Msg::Key(kb::DOC_TOP.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), 0, "Home");
    assert!(!app.chats[app.active_chat].auto_scroll(), "Home must unpin");

    app.update(Msg::Key(kb::PAGE_DOWN.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), half, "PageDown");

    app.update(Msg::Key(kb::PAGE_UP.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), 0, "PageUp");

    app.update(Msg::Key(kb::DOC_BOTTOM.to_key_event()));
    assert!(app.chats[app.active_chat].auto_scroll(), "End");
}

#[test]
fn transcript_scroll_binds_use_the_navigation_keys() {
    assert_eq!(kb::PAGE_UP.code, KeyCode::PageUp);
    assert_eq!(kb::PAGE_DOWN.code, KeyCode::PageDown);
    assert_eq!(kb::DOC_TOP.code, KeyCode::Home);
    assert_eq!(kb::DOC_BOTTOM.code, KeyCode::End);
    for bind in [kb::PAGE_UP, kb::PAGE_DOWN, kb::DOC_TOP, kb::DOC_BOTTOM] {
        assert_eq!(bind.modifiers, KeyModifiers::NONE, "{NAV_KEYS_ARE_BARE}");
    }
}

/// The form is docked under the transcript rather than drawn over it, so the
/// chat behind it can still be read while it waits for an answer.
#[test]
fn the_transcript_scrolls_by_key_while_a_question_is_open() {
    let mut app = question_app();
    let _ = rendered(&mut app);
    app.active_chat().enable_auto_scroll();
    let half = app.active_chat().half_page() as u32;

    app.update(Msg::Key(kb::DOC_TOP.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), 0, "Home");
    assert!(!app.chats[0].auto_scroll(), "Home must unpin");

    app.update(Msg::Key(kb::PAGE_DOWN.to_key_event()));
    assert_eq!(app.active_chat().scroll_top(), half, "PageDown");

    app.update(Msg::Key(kb::DOC_BOTTOM.to_key_event()));
    assert!(app.chats[0].auto_scroll(), "End");
    assert!(app.question_form.is_open(), "and the question still stands");
}

/// The wheel already scrolls what the pointer is over, so letting it move the
/// focus as well would disarm Home in a half-typed draft.
#[test]
fn the_wheel_scrolls_the_transcript_without_taking_the_focus() {
    let mut app = main_chat_app();
    fill_transcript(&mut app);
    let msg_area = rendered_zone(&mut app, SelectionZone::Messages);
    app.active_chat().enable_auto_scroll();

    app.update(Msg::Scroll {
        column: msg_area.x,
        row: msg_area.y,
        delta: 1,
    });
    assert!(
        !app.chats[0].auto_scroll(),
        "the wheel moved the transcript"
    );
    assert_eq!(app.key_focus, KeyFocus::Composer, "{FOCUS_KEPT}");
}

#[test]
fn live_rows_receive_sources_when_history_is_merged() {
    let (_temp, _, _, mut app) = tempdir_app();
    app.main_chat().push_user_message("hello");
    let items = crate::history_items(&[Message::user("hello".into())]);
    publish_history(&mut app, items.clone());

    app.checkpoint_with(Duration::ZERO);

    assert_eq!(
        app.main_chat().message_at(0).unwrap().source,
        Some(DisplaySource::User(items[0].id))
    );
}

const IMAGE_PROMPT: &str = "what does this chart show";

const IMAGE_BOUND_MSG: &str = "a prompt with images must be bound to its history";

const IMAGE_RESTORED_MSG: &str = "a restored prompt must read as it was drawn";

const EARLIER_PROMPT: &str = "the turn the summary replaces";

const EARLIER_REPLY: &str = "an answer the summary covers";

const KEPT_PROMPT: &str = "the turn compaction keeps";

const KEPT_REPLY: &str = "an answer compaction keeps";

const COMPACTION_SUMMARY: &str = "## Objective";

const SEAM_BOUND_MSG: &str = "every row with history must stay bound across a compaction";

#[test]
fn a_prompt_with_images_is_bound_and_restores_as_drawn() {
    let (_temp, _, _, mut app) = tempdir_app();
    let actions = app.start_from_queue(&QueuedMessage {
        images: vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
        ..queued_msg(IMAGE_PROMPT)
    });
    let input = sent_input(&actions);
    let items = crate::history_items(&[Message::user_with_images(
        input.message.clone(),
        input.images.clone(),
    )]);
    publish_history(&mut app, items.clone());

    app.checkpoint_with(Duration::ZERO);

    assert_eq!(
        main_chat_sources(&mut app),
        [Some(DisplaySource::User(items[0].id))],
        "{IMAGE_BOUND_MSG}"
    );
    let drawn = app.main_chat().message_at(0).unwrap().text.clone();
    app.restore_display();
    assert_eq!(
        app.main_chat().message_at(0).map(|message| &message.text),
        Some(&drawn),
        "{IMAGE_RESTORED_MSG}"
    );
}

#[test]
fn queued_events_keep_their_generation_after_the_compaction_is_saved() {
    const COMPACTED: u64 = 1;
    let (_temp, _, _, mut app) = tempdir_app();
    let (tx, rx) = flume::unbounded();
    let sender = EventSender::new(tx, app.run_id);
    sender
        .send(AgentEvent::TextDelta {
            text: KEPT_REPLY.into(),
        })
        .unwrap();
    sender
        .send(AgentEvent::CompactionDone {
            rewrite_generation: COMPACTED,
        })
        .unwrap();
    sender
        .send(AgentEvent::TextDelta {
            text: EARLIER_REPLY.into(),
        })
        .unwrap();
    let snapshot = HistorySnapshot {
        rewrite_generation: COMPACTED,
        ..HistorySnapshot::new(crate::history_items(&[Message::user(KEPT_PROMPT.into())]))
    };
    app.state
        .session_mut()
        .merge_history(&snapshot, snapshot.messages.to_vec());
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(snapshot)));
    app.state.session_mut().save(&app.storage).unwrap();

    let epochs: Vec<_> = rx
        .try_iter()
        .map(|event| app.produced_in(&event.event))
        .collect();
    assert_eq!(epochs, [0, COMPACTED, COMPACTED]);
}

/// A compaction draws its summary below the turns it keeps, and the history
/// re-adds those turns below the summary with fresh ids. Turns the summary
/// replaced keep the sources they had.
#[test]
fn rows_with_history_stay_bound_across_a_compaction() {
    let (_temp, _, _, mut app) = tempdir_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    for (role, text) in [
        (DisplayRole::User, EARLIER_PROMPT),
        (DisplayRole::Assistant, EARLIER_REPLY),
        (DisplayRole::User, KEPT_PROMPT),
        (DisplayRole::Assistant, KEPT_REPLY),
    ] {
        app.main_chat().push(DisplayMessage::new(role, text.into()));
    }
    let turns = crate::history_items(&[
        Message::user(EARLIER_PROMPT.into()),
        assistant_message(EARLIER_REPLY),
        Message::user(KEPT_PROMPT.into()),
        assistant_message(KEPT_REPLY),
    ]);
    publish_history(&mut app, turns.clone());
    app.checkpoint_with(Duration::ZERO);

    app.update(agent_msg(AgentEvent::Compacting));
    app.update(agent_msg(AgentEvent::TextDelta {
        text: COMPACTION_SUMMARY.into(),
    }));
    app.update(agent_msg(AgentEvent::CompactionDone {
        rewrite_generation: 1,
    }));
    let mut compacted = crate::history_items(&[
        Message::synthetic(caudra_agent::COMPACTION_ANCHOR.into()),
        Message {
            is_compaction_summary: true,
            ..assistant_message(COMPACTION_SUMMARY)
        },
        Message::user(KEPT_PROMPT.into()),
        assistant_message(KEPT_REPLY),
    ]);
    compacted[0].supersedes = Some(turns[1].id);
    publish_history(&mut app, compacted.clone());
    app.checkpoint_with(Duration::ZERO);

    assert_eq!(
        main_chat_sources(&mut app),
        [
            Some(DisplaySource::User(turns[0].id)),
            Some(DisplaySource::AssistantText(turns[1].id)),
            Some(DisplaySource::User(compacted[2].id)),
            Some(DisplaySource::AssistantText(compacted[3].id)),
            None,
            Some(DisplaySource::AssistantText(compacted[1].id)),
        ],
        "{SEAM_BOUND_MSG}"
    );
}

#[test]
fn message_action_handle_requires_matching_press_and_release() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (column, row) = message_action_position(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column + 3,
        row,
    ));

    assert!(!app.message_actions.is_open());
    assert!(app.message_action_mouse_down.is_none());
}

#[test]
fn overlay_zone_wins_over_a_message_action_handle() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (column, row) = message_action_position(&mut app);
    set_zone(
        &mut app,
        SelectionZone::Overlay,
        Rect::new(column, row, 1, 1),
    );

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

    assert!(!app.message_actions.is_open());
    assert!(app.message_action_mouse_down.is_none());
}

#[test]
fn dragging_cancels_message_action_handle() {
    let mut app = test_app();
    let items = crate::history_items(&[Message::user("hello".into())]);
    app.state.session_mut().replace_messages(items);
    app.restore_display();
    let (column, row) = message_action_position(&mut app);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        column + 8,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column + 8,
        row,
    ));

    assert!(!app.message_actions.is_open());
    assert!(app.message_action_mouse_down.is_none());
}

#[test]
fn projection_of_an_unreadable_history_flashes_and_opens_nothing() {
    let mut app = btw_ready_app();
    let mut items = crate::history_items(&[Message::user(PROJECTION_QUESTION.into())]);
    items.push(items[0].clone());
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(items))));

    open_projection_modal(&mut app);

    assert!(!app.projection_modal.is_open());
    assert!(
        app.status_bar
            .flash_text()
            .is_some_and(|flash| flash.starts_with(HISTORY_UNREADABLE))
    );
}

/// The label is drawn only while the transcript has stopped following, so the
/// click that resumes it also takes the control away.
#[test]
fn clicking_the_paused_footer_resumes_auto_scroll() {
    let mut app = test_app();
    fill_transcript(&mut app);
    let _ = rendered(&mut app);
    let bottom = app.active_chat().scroll_top();
    assert!(bottom > 0, "{RESUME_NEEDS_SCROLLBACK}");

    app.update(Msg::Key(kb::SCROLL_TOP.to_key_event()));
    assert!(!app.chats[0].auto_scroll());
    let hit = status_hit(&mut app, StatusBarHitTarget::ResumeAutoScroll);
    app.update(mouse_event(MouseEventKind::Moved, hit.area.x, hit.area.y));
    assert_eq!(app.status_hover, Some(StatusBarHitTarget::ResumeAutoScroll));

    assert!(click_status(&mut app, StatusBarHitTarget::ResumeAutoScroll).is_empty());

    assert!(app.chats[0].auto_scroll());
    assert_eq!(app.status_hover, None);
    let _ = rendered(&mut app);
    assert_eq!(
        app.active_chat().scroll_top(),
        bottom,
        "{RESUME_PINS_BOTTOM}"
    );
    assert!(
        app.status_hits
            .iter()
            .all(|hit| hit.target != StatusBarHitTarget::ResumeAutoScroll)
    );
}

#[test]
fn a_resumed_transcript_follows_new_output() {
    let mut app = test_app();
    fill_transcript(&mut app);
    app.update(Msg::Key(kb::SCROLL_TOP.to_key_event()));
    click_status(&mut app, StatusBarHitTarget::ResumeAutoScroll);
    let _ = rendered(&mut app);
    let bottom = app.active_chat().scroll_top();

    app.active_chat()
        .push(DisplayMessage::new(DisplayRole::User, "one more".into()));
    let _ = rendered(&mut app);

    assert!(app.active_chat().scroll_top() > bottom);
}

/// A press that leaves the label before it is released is not a click, so the
/// transcript stays where the reader put it.
#[test]
fn releasing_off_the_resume_control_leaves_the_transcript_paused() {
    let mut app = test_app();
    fill_transcript(&mut app);
    app.update(Msg::Key(kb::SCROLL_TOP.to_key_event()));
    let hit = status_hit(&mut app, StatusBarHitTarget::ResumeAutoScroll);

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.area.right(),
        hit.area.y,
    ));

    assert!(!app.chats[0].auto_scroll());
}

#[test]
fn checkpoint_and_restore_preserve_separate_unsent_task_messages() {
    let mut app = test_app();
    app.unsent_subagent_steers.insert(
        TASK_ID.into(),
        ["first", "second"]
            .into_iter()
            .map(|text| PendingSteer {
                id: caudra_agent::QueueItemId::new(),
                text: text.into(),
                draft: InputDraft {
                    text: text.into(),
                    paste_ranges: Vec::new(),
                },
            })
            .collect(),
    );

    app.checkpoint();
    let stored = app.state.session.meta.unsent_subagent_messages.clone();
    assert_eq!(
        stored[TASK_ID]
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );

    let mut restored = test_app();
    restored.state.session_mut().meta.unsent_subagent_messages = stored;
    restored.restore_display();
    assert_eq!(
        restored.unsent_subagent_steers[TASK_ID]
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
}

#[test]
fn checkpoint_syncs_ephemeral_content_into_meta() {
    let mut app = test_app();
    app.checkpoint();
    assert!(!app.has_content());
    assert_eq!(
        app.state.session.meta.system_prompt_profile.as_deref(),
        Some("builtin")
    );

    app.state.system_prompt_profile_name = "review".into();
    app.checkpoint();
    assert!(app.has_content());
    app.state.system_prompt_profile_name = "builtin".into();
    app.checkpoint();
    assert!(!app.has_content());

    app.update(Msg::Key(key(KeyCode::Char('x'))));
    app.checkpoint();
    assert!(app.has_content());

    app.update(Msg::Key(key(KeyCode::Backspace)));
    app.checkpoint();
    assert!(app.state.session.meta.input_draft.is_none());
    assert!(!app.has_content());

    app.update(Msg::Key(key(KeyCode::Tab)));
    app.checkpoint();
    assert_eq!(app.state.session.meta.mode, Some(StoredMode::Build));
    assert!(app.has_content());

    let mut queued = app_with_queued_message();
    queued.checkpoint();
    let session = &queued.state.session;
    assert!(session.messages().is_empty());
    assert!(session.meta.input_draft.is_none());
    assert_eq!(session.meta.mode, Some(StoredMode::Plan));
    assert_eq!(
        session.meta.queued_messages,
        [stored_queued_prompt("queued")]
    );
    assert!(queued.has_content());
}

#[test]
fn invocation_profile_override_does_not_replace_stored_selection() {
    let mut app = test_app();
    app.state.session_mut().meta.system_prompt_profile = Some("stored".into());
    app.state.system_prompt_profile_name = "override".into();
    app.state.system_prompt_profile_override = true;

    app.checkpoint();

    assert_eq!(
        app.state.session.meta.system_prompt_profile.as_deref(),
        Some("stored")
    );
}

#[test_case(false; "experiment_disabled")]
#[test_case(true; "experiment_enabled")]
fn peer_controls_survive_checkpoint_and_reload(enabled: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.features = if enabled {
        FeatureFlags::NONE.with(Feature::AgentMessaging)
    } else {
        FeatureFlags::NONE
    };
    app.state.session_mut().meta.peer_controls = Some(stored_peer_controls());
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(PEER_CONTROL_PROMPT.into()),
    );
    app.checkpoint_now();
    let id = app.state.session.id;
    let features = app.features;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, &dir).unwrap();
    assert_eq!(loaded.meta.peer_controls, Some(stored_peer_controls()));

    let mut restored = test_app();
    restored.features = features;
    restored
        .apply_loaded_session(loaded, &test_model())
        .unwrap();
    restored.checkpoint_now();
    assert_eq!(
        restored.state.session.meta.peer_controls,
        Some(stored_peer_controls())
    );
}

#[test_case(StoredPeerControls { inbound: Some(StoredInboundPolicy::Hold), ..StoredPeerControls::default() }, false; "inbound_policy")]
#[test_case(StoredPeerControls { handle: Some(PEER_HANDLE.into()), ..StoredPeerControls::default() }, true; "messaging_name")]
#[test_case(StoredPeerControls { topics: vec![PEER_TOPIC.into()], ..StoredPeerControls::default() }, true; "topic")]
#[test_case(StoredPeerControls { broadcasts: true, ..StoredPeerControls::default() }, true; "broadcasts")]
#[test_case(StoredPeerControls { groups: vec![PEER_GROUP.into()], ..StoredPeerControls::default() }, true; "group")]
fn blank_session_is_saved_only_when_peers_can_reach_it(controls: StoredPeerControls, saved: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    app.state.session_mut().meta.peer_controls = Some(controls.clone());
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, &dir).ok();
    assert_eq!(
        loaded.map(|session| session.meta.peer_controls),
        saved.then_some(Some(controls))
    );
}

#[test]
fn peer_controls_survive_conversation_rewind() {
    let mut app = test_app();
    app.state.session_mut().meta.peer_controls = Some(stored_peer_controls());
    let _history = attach_live_history(
        &mut app,
        vec![
            Message::user(PEER_CONTROL_PROMPT.into()),
            Message::user(PEER_CONTROL_PROMPT.into()),
        ],
    );
    app.checkpoint_now();
    app.rewind_to(RewindEntry {
        turn_index: 1,
        prompt_preview: PEER_CONTROL_PROMPT.into(),
    });
    assert!(!app.restored_actions().is_empty());
    app.checkpoint_now();
    assert_eq!(
        app.state.session.meta.peer_controls,
        Some(stored_peer_controls())
    );
    assert!(app.automatic_wakes_suppressed);
    assert!(app.state.session.meta.automatic_wakes_suppressed);
}

#[test_case(WAKES_SUPPRESSED_RUN_CANCELLED, true, true; "cancelled_process_resume")]
#[test_case(WAKES_SUPPRESSED_RUN_MAX_TURNS, true, true; "exhausted_process_resume")]
#[test_case(WAKES_SUPPRESSED_RUN_CANCELLED, false, true; "cancelled_loaded_session")]
#[test_case(WAKES_SUPPRESSED_RUN_MAX_TURNS, false, true; "exhausted_loaded_session")]
#[test_case(WAKES_SUPPRESSED_RUN_CANCELLED, true, false; "disabled_process_resume")]
#[test_case(WAKES_SUPPRESSED_RUN_MAX_TURNS, false, false; "disabled_loaded_session")]
fn automatic_wake_suppression_survives_reload(reason: &str, startup: bool, messaging: bool) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(PEER_CONTROL_PROMPT.into()),
    );
    app.update(wakes_published(Some(reason)));
    assert!(app.wakes_held());
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, &dir).unwrap();
    assert!(loaded.meta.automatic_wakes_suppressed);

    let mut restored = test_app();
    restored.features = if messaging {
        FeatureFlags::NONE.with(Feature::AgentMessaging)
    } else {
        FeatureFlags::NONE
    };
    if startup {
        restored.state = SessionState::from_session(
            loaded,
            &test_model(),
            &restored.storage,
            &restored.model_policy,
            Mode::Plan,
        );
        restored.restore_resumed_session();
    } else {
        restored
            .apply_loaded_session(loaded, &test_model())
            .unwrap();
    }
    assert!(restored.wakes_held());
    assert!(!restored.automatic_wakes_suppressed);
    assert!(
        restored
            .start_mailbox_run(Vec::new(), StartedBy::Mailbox)
            .is_empty()
    );
    restored.checkpoint_now();
    assert!(restored.state.session.meta.automatic_wakes_suppressed);

    restored.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::active_session_history(&restored.state.session).unwrap(),
    ))));
    let actions = restored.execute_command(cmd("/continue"), 0);
    assert!(matches!(actions.as_slice(), [Action::SendMessage(input)] if input.resume));
    restored.update(wakes_published(None));
    assert!(!restored.wakes_held());
    restored.checkpoint_now();
    assert!(!restored.state.session.meta.automatic_wakes_suppressed);
}

#[test]
fn reload_persists_session_with_content_to_disk() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(app.state.session_mut(), Message::user("hello".into()));
    let actions = app.execute_command(cmd("/reload"), 0);
    assert_eq!(app.exit_request, ExitRequest::Reload);
    assert!(matches!(actions.as_slice(), [Action::ManualExit]));
    app.checkpoint();
    let id = app.state.session.id;
    drain_writer(app, writer);

    assert_eq!(AppSession::load(id, &dir).unwrap().messages().len(), 1);
}

#[test]
fn apply_loaded_session_defers_queued_messages_until_respawn() {
    let mut app = test_app();
    let mut session = AppSession::new("test-model", &app.state.session.cwd);
    session.meta.queued_messages = vec![stored_queued_prompt("deferred")];
    crate::push_history_message(&mut session, Message::user("hello".into()));

    let model = app.state.model.clone();
    app.apply_loaded_session(session, &model).unwrap();

    assert!(app.queue.is_empty());
    assert_eq!(
        app.state.session.meta.queued_messages,
        [stored_queued_prompt("deferred")]
    );
}

/// The toggle is session state like mode and thinking, so a checkpoint has to
/// mirror it or a resume silently downgrades the session's permissions.
#[test]
fn checkpoint_mirrors_the_yolo_toggle_into_meta() {
    let mut app = test_app();
    app.checkpoint();
    assert_eq!(app.state.session.meta.permission_mode, None);

    app.execute_command(cmd("/yolo"), 0);
    app.checkpoint();
    assert_eq!(
        app.state.session.meta.permission_mode,
        Some(PermissionMode::Yolo)
    );

    app.execute_command(cmd("/yolo"), 0);
    app.checkpoint();
    assert_eq!(
        app.state.session.meta.permission_mode,
        Some(PermissionMode::Ask)
    );
}

/// Conversation rules carry the real grants, so a dropped restore call has to
/// fail here rather than silently re-prompting for everything next session.
#[test]
fn checkpoint_and_resume_restore_structured_conversation_rules() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(RESUMED_PROMPT.into()),
    );
    let record = conversation_permission_record();
    app.permissions
        .load_structured_conversation_rules(vec![record.clone()]);
    app.checkpoint();
    let id = app.state.session.id;
    drain_writer(app, writer);

    let stored = AppSession::load(id, &dir).unwrap();
    assert_eq!(stored.meta.structured_permission_rules.len(), 1);
    let resumed_writer = Arc::new(test_writer(dir.clone()));
    let mut resumed = build_app(dir, Arc::clone(&resumed_writer));
    resumed.state.session = Arc::new(stored);
    resumed.restore_resumed_session();

    let restored = resumed.permissions.structured_conversation_rules_snapshot();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, record.id);
    assert_eq!(restored[0].rule, record.rule);
    drain_writer(resumed, resumed_writer);
}

/// `/new` deletes a session with nothing in it, so the runtime writing it gets no client state
/// to save first: that save could land after the delete, write the row back and fail the
/// reset. A session with something in it hands its runtime the client state as before.
#[test_case(false ; "empty")]
#[test_case(true ; "drafted")]
fn a_reset_hands_client_state_only_to_the_runtime_of_a_session_it_keeps(drafted: bool) {
    const HANDED: &str =
        "a reset must hand client state to the runtime of a session it keeps, never one it deletes";
    let (_tmp, _dir, writer, mut app) = tempdir_app();
    let (control, requests) = SessionController::channel(ControlCapabilities::all());
    app.record_writer = None;
    app.client_state_sink = Some(ClientStateSink::new(Arc::new(control)));
    if drafted {
        app.update(Msg::Paste(RESET_DRAFT.into()));
    }

    let reset = app.reset_session().pop();

    let handed = requests
        .try_iter()
        .filter(|request| {
            matches!(
                request,
                SessionRequest::Command(SessionCommand::SaveClientState { .. })
            )
        })
        .count();
    assert!(matches!(reset, Some(Action::NewSession(_))), "{HANDED}");
    assert_eq!(handed, usize::from(drafted), "{HANDED}");
    drain_writer(app, writer);
}

#[test_case(PermissionMode::Ask, None, PermissionMode::Ask; "inherit_ask")]
#[test_case(PermissionMode::Auto, None, PermissionMode::Auto; "inherit_auto")]
#[test_case(PermissionMode::Yolo, None, PermissionMode::Yolo; "inherit_yolo")]
#[test_case(PermissionMode::Ask, Some(PermissionMode::Yolo), PermissionMode::Yolo; "restore_yolo")]
#[test_case(PermissionMode::Yolo, Some(PermissionMode::Yolo), PermissionMode::Yolo; "preserve_yolo")]
#[test_case(PermissionMode::Yolo, Some(PermissionMode::Ask), PermissionMode::Ask; "ask_overrides_yolo")]
#[test_case(PermissionMode::Ask, Some(PermissionMode::Auto), PermissionMode::Auto; "restore_auto")]
#[test_case(PermissionMode::Yolo, Some(PermissionMode::Auto), PermissionMode::Auto; "auto_overrides_yolo")]
#[test_case(PermissionMode::Auto, Some(PermissionMode::Ask), PermissionMode::Ask; "ask_overrides_auto")]
#[test_case(PermissionMode::Auto, Some(PermissionMode::Yolo), PermissionMode::Yolo; "yolo_overrides_auto")]
fn permission_mode_restore_and_checkpoint(
    seed: PermissionMode,
    stored: Option<PermissionMode>,
    expected: PermissionMode,
) {
    for resume in [false, true] {
        let mut app = test_app();
        app.permissions.set_seed_mode(seed.clone());
        let mut session = AppSession::new("test-model", &app.state.session.cwd);
        session.meta.permission_mode = stored.clone();
        crate::push_history_message(&mut session, Message::user(RESUMED_PROMPT.into()));
        if resume {
            app.state.session = Arc::new(session);
            app.restore_resumed_session();
        } else {
            let model = app.state.model.clone();
            app.apply_loaded_session(session, &model).unwrap();
        }
        assert_eq!(app.permissions.mode(), expected);
        app.checkpoint();
        assert_eq!(app.state.session.meta.permission_mode, stored);
        let meta: SessionMeta =
            serde_json::from_str(&serde_json::to_string(&app.state.session.meta).unwrap()).unwrap();
        assert_eq!(meta.permission_mode, stored);
    }
}

#[test_case(PermissionMode::Ask, PermissionMode::Yolo; "ask_seed")]
#[test_case(PermissionMode::Auto, PermissionMode::Ask; "auto_seed")]
#[test_case(PermissionMode::Yolo, PermissionMode::Ask; "yolo_seed")]
fn reset_permission_mode_returns_to_seed(seed: PermissionMode, stored: PermissionMode) {
    let mut app = test_app();
    app.permissions.set_seed_mode(seed.clone());
    app.state.session_mut().meta.permission_mode = Some(stored.clone());
    app.restore_resumed_session();
    assert_eq!(app.permissions.mode(), stored);
    app.checkpoint();
    app.reset_session();
    app.checkpoint();
    assert_eq!(app.permissions.mode(), seed);
    assert_eq!(app.state.session.meta.permission_mode, None);
}

#[test_case(PermissionMode::Ask; "ask")]
#[test_case(PermissionMode::Auto; "auto")]
#[test_case(PermissionMode::Yolo; "yolo")]
fn permission_mode_survives_durable_checkpoint_and_resume(expected: PermissionMode) {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(
        app.state.session_mut(),
        Message::user(RESUMED_PROMPT.into()),
    );
    app.state.session_mut().meta.permission_mode = Some(expected.clone());
    app.permissions.set_seed_mode(PermissionMode::Auto);
    app.restore_resumed_session();
    app.checkpoint();
    let id = app.state.session.id;
    drain_writer(app, writer);

    let stored = AppSession::load(id, &dir).unwrap();
    assert_eq!(stored.meta.permission_mode, Some(expected.clone()));
    let resumed_writer = Arc::new(test_writer(dir.clone()));
    let mut resumed = build_app(dir, Arc::clone(&resumed_writer));
    resumed.permissions.set_seed_mode(PermissionMode::Yolo);
    resumed.state.session = Arc::new(stored);
    resumed.restore_resumed_session();
    assert_eq!(resumed.permissions.mode(), expected);
    drain_writer(resumed, resumed_writer);
}

#[test]
fn resetting_the_session_clears_conversation_rules() {
    let mut app = test_app();
    app.permissions
        .load_structured_conversation_rules(vec![conversation_permission_record()]);

    app.reset_session();
    app.checkpoint();

    assert!(
        app.permissions
            .structured_conversation_rules_snapshot()
            .is_empty()
    );
    assert!(
        app.state
            .session
            .meta
            .structured_permission_rules
            .is_empty()
    );
}

/// A wait is saved with the goal on wall-clock time, so a session resumed
/// before it is over keeps waiting, and one resumed after owes its check-in at once.
#[test_case(u64::MAX, false ; "resumed_before_the_wait_is_over")]
#[test_case(0, true ; "resumed_after_the_wait_is_over")]
fn a_resumed_waiting_goal_owes_its_checkin_once_its_wait_is_over(until_ms: u64, due: bool) {
    const WAIT_SURVIVES: &str = "a goal's wait must survive a resume";
    let mut app = test_app();
    app.state.session_mut().meta.active_goal = Some(Box::new(StoredActiveGoal {
        goal: 1,
        set_at_ms: 0,
        condition: GOAL_CONDITION.into(),
        evaluations: 1,
        elapsed_ms: 0,
        usage: StoredTokenUsage::default(),
        last_verdict: Some(StoredGoalVerdict::NotMet),
        last_reason: None,
        wait: Some(StoredGoalWait {
            attempt: 1,
            until_ms,
        }),
        kickoff_pending: false,
        stalled: false,
    }));
    let model = app.state.model.clone();
    let mut resumed = test_app();
    resumed.state = SessionState::from_session(
        Arc::unwrap_or_clone(app.state.session),
        &model,
        &resumed.storage,
        &resumed.model_policy,
        Mode::Plan,
    );

    assert_eq!(resumed.goal_waits(), !due, "{WAIT_SURVIVES}");
    assert_eq!(resumed.goal_checkin_due(), due, "{WAIT_SURVIVES}");
}

#[test]
fn active_goal_round_trips_through_session_metadata() {
    let continuation_limit = 24;
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    app.state.goal.set_continuation_limit(continuation_limit);
    app.checkpoint_with(Duration::ZERO);
    assert_eq!(
        app.state
            .session
            .meta
            .active_goal
            .as_ref()
            .map(|goal| goal.condition.as_str()),
        Some(GOAL_CONDITION)
    );
    assert_eq!(
        app.state.session.meta.goal_continuation_limit,
        Some(continuation_limit)
    );

    let model = app.state.model.clone();
    let state = SessionState::from_session(
        Arc::unwrap_or_clone(app.state.session),
        &model,
        &app.storage,
        &app.model_policy,
        Mode::Plan,
    );
    assert_eq!(
        state.goal.snapshot().unwrap().condition.as_ref(),
        GOAL_CONDITION
    );
    assert_eq!(state.goal.continuation_limit(), continuation_limit);
}

/// The panel reports spend, evaluations, elapsed time and the latest reason.
/// A resume that dropped them would report a goal that had done nothing, so
/// the whole progress record has to survive a write and a read.
#[test]
fn a_resumed_active_goal_keeps_its_spend_evaluations_and_clock() {
    let mut app = test_app();
    app.state.session_mut().meta.active_goal = Some(Box::new(StoredActiveGoal {
        goal: 1,
        set_at_ms: 0,
        condition: GOAL_CONDITION.into(),
        evaluations: GOAL_EVALUATIONS,
        elapsed_ms: GOAL_ELAPSED_MS,
        usage: StoredTokenUsage {
            input: GOAL_INPUT,
            output: GOAL_OUTPUT,
            cost: Some(GOAL_COST),
            ..Default::default()
        },
        last_verdict: Some(StoredGoalVerdict::NotMet),
        last_reason: Some(GOAL_REASON.into()),
        wait: None,
        kickoff_pending: false,
        stalled: false,
    }));

    let model = app.state.model.clone();
    let mut resumed = test_app();
    resumed.state = SessionState::from_session(
        Arc::unwrap_or_clone(app.state.session),
        &model,
        &resumed.storage,
        &resumed.model_policy,
        Mode::Plan,
    );

    let snapshot = resumed.state.goal.snapshot().expect(GOAL_PROGRESS_SURVIVES);
    assert_eq!(snapshot.condition.as_ref(), GOAL_CONDITION);
    assert_eq!(snapshot.usage.input, GOAL_INPUT, "{GOAL_PROGRESS_SURVIVES}");
    assert_eq!(snapshot.cost, Some(GOAL_COST), "{GOAL_PROGRESS_SURVIVES}");
    assert_eq!(
        snapshot.evaluations, GOAL_EVALUATIONS,
        "{GOAL_PROGRESS_SURVIVES}"
    );
    assert_eq!(snapshot.last_verdict, Some(GoalVerdict::NotMet));
    assert_eq!(snapshot.last_reason.as_deref(), Some(GOAL_REASON));
    assert!(
        snapshot.elapsed() >= Duration::from_millis(GOAL_ELAPSED_MS),
        "the clock must carry on from what was stored, not restart"
    );

    // Spend that lands after the resume adds to what was restored rather than
    // replacing it, and the next checkpoint keeps the sum.
    resumed.state.goal.record_external_usage(
        TokenUsage {
            input: GOAL_INPUT,
            ..Default::default()
        },
        Some(GOAL_COST),
        Billing::Api,
    );
    resumed.checkpoint_with(Duration::ZERO);

    let stored = resumed
        .state
        .session
        .meta
        .active_goal
        .clone()
        .expect(GOAL_PROGRESS_SURVIVES);
    assert_eq!(
        stored.usage.input,
        GOAL_INPUT * 2,
        "{GOAL_PROGRESS_SURVIVES}"
    );
    assert_eq!(
        stored.usage.cost,
        Some(GOAL_COST * 2.0),
        "{GOAL_PROGRESS_SURVIVES}"
    );
    assert_eq!(
        stored.evaluations, GOAL_EVALUATIONS,
        "{GOAL_PROGRESS_SURVIVES}"
    );
    assert_eq!(
        stored.last_verdict,
        Some(StoredGoalVerdict::NotMet),
        "an unmet verdict must not be stored as impossible"
    );
    assert_eq!(stored.last_reason.as_deref(), Some(GOAL_REASON));
    assert!(
        stored.elapsed_ms >= GOAL_ELAPSED_MS,
        "the stored clock must never go backwards across a resume"
    );
}

/// A resumed goal is status, not a trigger. Reopening a session must not spend
/// money on a turn the user did not ask for.
#[test]
fn resuming_an_active_goal_starts_no_work_on_its_own() {
    let mut app = test_app();
    app.state.goal.set(GOAL_CONDITION).unwrap();
    app.checkpoint_with(Duration::ZERO);

    let session = Arc::unwrap_or_clone(app.state.session.clone());
    let model = app.state.model.clone();
    let mut resumed = test_app();
    resumed.state = SessionState::from_session(
        session,
        &model,
        &resumed.storage,
        &resumed.model_policy,
        Mode::Plan,
    );
    resumed.restore_resumed_session();

    assert!(resumed.state.goal.snapshot().is_some());
    assert_eq!(
        resumed.status,
        Status::Idle,
        "a resumed goal must wait for the next message"
    );
}

#[test]
fn new_session_clears_goal_and_restores_the_default_continuation_limit() {
    let mut app = test_app();
    app.state.goal.set("old session only").unwrap();
    app.state.goal.set_continuation_limit(24);

    app.reset_session();

    assert!(app.state.goal.status().is_none());
    assert_eq!(
        app.state.goal.continuation_limit(),
        caudra_agent::DEFAULT_GOAL_CONTINUATION_LIMIT
    );
    assert!(app.state.session.meta.active_goal.is_none());
}

#[test_case(false; "retained")]
#[test_case(true; "dismissed")]
fn completed_goal_round_trips_through_session_metadata(clear: bool) {
    const CONDITION: &str = "persist result";
    const REASON: &str = "verified";
    let mut app = test_app();
    app.state.goal.restore_finished(GoalResult {
        goal: 1,
        set_at_ms: 0,
        condition: Arc::from(CONDITION),
        verdict: GoalVerdict::Met,
        reason: Arc::from(REASON),
        evaluations: 3,
        duration: Duration::from_secs(42),
        usage: TokenUsage {
            input: 100,
            output: 20,
            ..Default::default()
        },
        cost: Some(0.25),
        subscription_cost: None,
    });
    app.checkpoint_with(Duration::ZERO);
    assert!(app.state.session.meta.goal_result.is_some());
    if clear {
        app.clear_goal_state(|_, cleared| assert_eq!(cleared.unwrap().as_deref(), Some(CONDITION)));
        assert!(app.state.session.meta.goal_result.is_none());
    }

    let model = app.state.model.clone();
    let state = SessionState::from_session(
        Arc::unwrap_or_clone(app.state.session),
        &model,
        &app.storage,
        &app.model_policy,
        Mode::Plan,
    );
    if clear {
        assert!(state.goal.status().is_none());
        return;
    }
    let Some(GoalStatus::Finished(result)) = state.goal.status() else {
        panic!("completed goal was not restored");
    };
    assert_eq!(result.condition.as_ref(), CONDITION);
    assert_eq!(result.reason.as_ref(), REASON);
    assert_eq!(result.cost, Some(0.25));
}

#[test]
fn remote_cd_persistence_failure_preserves_live_state() {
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
    let binding = StoredWorkspaceBinding::new_with_cursor(
        workspace.binding().clone(),
        workspace.cursor().clone(),
        None,
    )
    .unwrap();
    app.state.session = Arc::new(AppSession::new_with_workspace("test", ".", binding.clone()));
    app.workspace_session = Some(workspace.clone());
    let old_session = Arc::clone(&app.state.session);
    let old_context = smol::block_on(
        caudra_agent::remote_project_context::load_remote_project_context(&workspace),
    )
    .unwrap();
    app.remote_project_context = Some(Arc::clone(&old_context));
    let old_policy: Vec<_> = app
        .permissions
        .active_policy()
        .into_iter()
        .map(|entry| (entry.origin, entry.rule))
        .collect();
    let temp = TempDir::new().unwrap();
    let blocked = temp.path().join("not-a-directory");
    std::fs::write(&blocked, b"blocked").unwrap();
    let blocked_writer = Arc::new(test_writer(StateDir::from_path(blocked)));
    app.storage_writer = Arc::clone(&blocked_writer);
    app.record_writer = Some(blocked_writer);
    let candidate_cursor = WorkspaceCursor::new(
        workspace.binding(),
        workspace.cursor().scope().clone(),
        workspace.cursor().generation(),
        caudra_workspace::CwdHandle::new("candidate").unwrap(),
    );
    let binding = binding.with_cursor(candidate_cursor.clone()).unwrap();
    let workspace = WorkspaceSession::new(
        workspace.workspace().clone(),
        workspace.binding().clone(),
        candidate_cursor,
    )
    .unwrap();
    let receipt = TransitionReceipt {
        boundary_run_id: app.run_id,
        rewrite_generation: 0,
    };
    app.save_remote_working_directory(
        Box::new(super::shell::RemoteDirectoryChange {
            workspace,
            binding,
            context: Arc::clone(&old_context),
            display_path: "nested".into(),
        }),
        receipt,
    )
    .unwrap();
    let landed = app.step.as_ref().unwrap().wait();
    let error = app.land_step(landed).unwrap_err();
    assert_eq!(error.to_string(), super::step::REMOTE_CD_UNSAVED);
    assert!(!app.stepping());
    assert!(Arc::ptr_eq(&app.state.session, &old_session));
    assert!(Arc::ptr_eq(
        app.remote_project_context.as_ref().unwrap(),
        &old_context
    ));
    assert_eq!(
        app.workspace_session.as_ref().unwrap().cursor(),
        original.cursor()
    );
    assert_eq!(
        app.permissions
            .active_policy()
            .into_iter()
            .map(|entry| (entry.origin, entry.rule))
            .collect::<Vec<_>>(),
        old_policy
    );
}

#[test]
fn cd_lifecycle_guard_is_deferred_to_the_multi_session_event_loop() {
    let mut cancelling = test_app();
    let cancelling_cwd = cancelling.state.session.cwd.clone();
    cancelling.status = Status::Streaming;
    cancelling.run_id = 1;
    cancelling.handle_cancel();

    let actions = cancelling.execute_command(
        ParsedCommand {
            name: "/cd".into(),
            args: "/".into(),
        },
        0,
    );

    assert_eq!(cancelling.state.session.cwd, cancelling_cwd);
    assert!(matches!(
        actions.as_slice(),
        [Action::ChangeWorkingDirectory(_)]
    ));

    let mut reverted = build_rewind_app();
    reverted.rewind_to(rewind_to_second_turn());
    reverted.restored_actions();
    let reverted_cwd = reverted.state.session.cwd.clone();
    let actions = reverted.execute_command(
        ParsedCommand {
            name: "/cd".into(),
            args: "/".into(),
        },
        0,
    );

    assert_eq!(reverted.state.session.cwd, reverted_cwd);
    assert!(matches!(
        actions.as_slice(),
        [Action::ChangeWorkingDirectory(_)]
    ));
}

#[test]
fn rewind_to_middle_stages_head_move_and_populates_input() {
    let mut app = build_rewind_app();
    let old_run_id = app.run_id;
    let original_head = crate::session_history_head(&app.state.session);
    app.rewind_to(rewind_to_second_turn());
    let actions = app.restored_actions();

    assert_eq!(app.state.session.messages().len(), 6);
    assert_eq!(
        crate::active_session_history(&app.state.session)
            .unwrap()
            .len(),
        3
    );
    assert!(app.state.session.tool_outputs().contains_key("tool-1"));
    assert_eq!(app.input_box.buffer.value(), "second prompt");
    assert_eq!(app.run_id, old_run_id);
    let pending = app.state.session.meta.pending_revert.as_ref().unwrap();
    assert_eq!(pending.original_head, original_head);
    assert_eq!(pending.target_head, app.state.session.meta.history_head);

    let Action::LoadSession(ref loaded) = actions[0] else {
        panic!("expected LoadSession");
    };
    assert_eq!(loaded.messages.len(), 3);
}

#[test]
fn rewind_picker_defers_restore_to_event_loop_quiescence_dispatch() {
    let mut app = build_rewind_app();
    app.open_rewind_picker();

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(matches!(actions.as_slice(), [Action::RewindSession(_)]));
    assert!(app.state.session.meta.pending_revert.is_none());
}

/// Dropping two short messages may shave a few tokens off the gauge, never the
/// baseline underneath it. A session that never ran a turn has no baseline, so
/// there the rough estimate is all we get.
#[test_case(MEASURED_CONTEXT, MEASURED_CONTEXT - SMALL_HISTORY ; "keeps_measured_baseline")]
#[test_case(0,                0                                ; "falls_back_to_estimate")]
fn rewind_recomputes_context_size(measured: u32, floor: u32) {
    let mut app = build_rewind_app();
    app.state.context_size = measured;
    app.rewind_to(rewind_to_second_turn());
    app.restored_actions();

    let size = app.state.context_size;
    assert!(
        size > floor && size < floor + SMALL_HISTORY,
        "context {size} left the {floor}..{} window",
        floor + SMALL_HISTORY
    );
    assert_eq!(app.chats[0].context_size, size);
}

#[test]
fn rewind_to_first_turn_selects_empty_root_without_deleting_state() {
    let mut app = build_rewind_app();
    app.state.context_size = MEASURED_CONTEXT;
    app.state.token_usage.input = 500;
    app.state.token_usage.output = 200;
    let entry = RewindEntry {
        turn_index: 0,
        prompt_preview: "1: first".into(),
    };
    app.rewind_to(entry);
    let actions = app.restored_actions();

    assert_eq!(app.state.session.messages().len(), 6);
    assert!(
        crate::active_session_history(&app.state.session)
            .unwrap()
            .is_empty()
    );
    assert!(app.state.session.tool_outputs().contains_key("tool-1"));
    assert_eq!(app.state.token_usage.input, 500);
    assert_eq!(app.state.token_usage.output, 200);
    assert_eq!(app.state.context_size, 0);
    assert_eq!(app.chats[0].context_size, 0);
    assert!(matches!(&actions[0], Action::LoadSession(_)));
}

/// The reminders a turn is given trail it, so cutting the turn cuts them too.
/// Leaving them behind opened the transcript on two orphaned blocks, put the
/// next message underneath them, and let the stale announcements suppress the
/// fresh ones the new turn was owed.
#[test]
fn reverting_the_first_turn_takes_its_reminders_with_it() {
    const ORPHANED_MSG: &str = "a reverted turn must leave no reminder behind";
    let mut app = test_app();
    let items = crate::history_items(&[
        Message::user("first prompt".into()),
        Message::observation(caudra_agent::prompt::ENVIRONMENT_MARKER.into()),
        Message::observation(caudra_agent::prompt::PLAN_MODE_MARKER.into()),
        assistant_message("response"),
    ]);
    let first_user = items[0].id;
    app.state.session_mut().replace_messages(items);

    app.revert_to(first_user, RestoreMode::Conversation);
    app.restored_actions();

    assert!(
        crate::active_session_history(&app.state.session)
            .unwrap()
            .is_empty(),
        "{ORPHANED_MSG}"
    );
    assert_eq!(app.input_box.buffer.value(), "first prompt");
}

/// The other half of the same rule. A shell result landed before the prompt and
/// nothing else still holds it, so the rewind has to spare it; the environment
/// is re-sent whenever the transcript lacks it, so the rewind takes it.
#[test]
fn reverting_a_turn_keeps_the_arrivals_that_preceded_it() {
    const KEPT_MSG: &str = "an arrival is the only copy left, so a rewind must spare it";
    const SHELL_RESULT: &str = "I ran: $ ls\n\nOutput:\na.rs";
    let mut app = test_app();
    let items = crate::history_items(&[
        Message::user(SHELL_RESULT.into()),
        Message::user("first prompt".into()),
        Message::observation(caudra_agent::prompt::ENVIRONMENT_MARKER.into()),
        assistant_message("response"),
    ]);
    let prompt = items[1].id;
    app.state.session_mut().replace_messages(items);

    app.revert_to(prompt, RestoreMode::Conversation);
    app.restored_actions();

    let active = crate::active_session_history(&app.state.session).unwrap();
    let texts: Vec<_> = active
        .iter()
        .filter_map(|item| match &item.kind {
            caudra_providers::HistoryItemKind::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, [SHELL_RESULT], "{KEPT_MSG}");
    assert_eq!(app.input_box.buffer.value(), "first prompt");
}

#[test]
fn unrevert_restores_exact_original_head_and_clears_the_rewound_draft() {
    let mut app = build_rewind_app();
    let original_head = crate::session_history_head(&app.state.session);
    let expected = crate::active_session_history(&app.state.session).unwrap();
    app.rewind_to(rewind_to_second_turn());
    app.restored_actions();

    app.unrevert();
    let actions = app.restored_actions();

    assert_eq!(
        crate::session_history_head(&app.state.session),
        original_head
    );
    assert_eq!(
        crate::active_session_history(&app.state.session).unwrap(),
        expected
    );
    assert_eq!(app.state.session.meta.pending_revert, None);
    assert!(app.input_box.buffer.value().is_empty());
    let Action::LoadSession(loaded) = &actions[0] else {
        panic!("expected LoadSession");
    };
    assert_eq!(loaded.messages, expected);
}

#[test]
fn fork_and_revert_through_parallel_result_include_the_whole_result_group() {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user("run tools".into()),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::tool_use("call-1", "read", serde_json::json!({})),
                ContentBlock::tool_use("call-2", "read", serde_json::json!({})),
            ],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "call-1".into(),
                    content: "one".into(),
                    is_error: false,
                    output_ref: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call-2".into(),
                    content: "two".into(),
                    is_error: false,
                    output_ref: None,
                },
            ],
            ..Default::default()
        },
    ]);
    let first_result = items[3].id;
    let last_result = items[4].id;
    app.state.session_mut().replace_messages(items.clone());

    let forked = app
        .fork_at(DisplaySource::ToolResult(first_result))
        .unwrap();
    assert_eq!(forked.session.messages(), items);
    assert_eq!(
        project_messages(forked.session.messages()).unwrap()[2]
            .content
            .iter()
            .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
            .count(),
        2
    );

    app.revert_to(first_result, RestoreMode::Conversation);
    app.restored_actions();
    assert_eq!(
        crate::session_history_head(&app.state.session),
        Some(last_result)
    );
    assert_eq!(
        project_messages(&crate::active_session_history(&app.state.session).unwrap()).unwrap()[2]
            .content
            .iter()
            .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
            .count(),
        2
    );
}

#[test]
fn fork_at_unfinished_tool_is_inclusive_and_does_not_continue_automatically() {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user("run".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "call-1",
                "read",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
    ]);
    let source = DisplaySource::ToolCall {
        id: items[1].id,
        result_id: None,
    };
    app.state.session_mut().replace_messages(items.clone());
    app.open_message_actions_at(source, None);
    app.update(Msg::Key(key(KeyCode::Down)));

    let actions = app.update(Msg::Key(key(KeyCode::Enter)));

    let actions = finish_fork_request(&mut app, actions);
    assert!(matches!(actions.as_slice(), [Action::ForkSession(_)]));
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::SendMessage(_)))
    );
    let Action::ForkSession(forked) = &actions[0] else {
        unreachable!()
    };
    assert_eq!(forked.session.messages(), items);
}

const FORK_RUNNING_PROMPT: &str = "running prompt";

#[test]
fn fork_command_leaves_the_running_turn_behind() {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user(FORK_FIRST_PROMPT.into()),
        fork_reply(FORK_FIRST_REPLY),
        Message::user(FORK_RUNNING_PROMPT.into()),
        fork_call(),
    ]);
    app.state.session_mut().replace_messages(items.clone());
    let head = crate::session_history_head(&app.state.session);
    app.status = Status::Streaming;
    app.run_id = 1;

    let forked = forked_by_command(&mut app);

    assert_eq!(forked.session.messages(), &items[..2]);
    assert_eq!(forked.draft.unwrap().text, FORK_RUNNING_PROMPT);
    assert_eq!(app.state.session.messages(), items);
    assert_eq!(crate::session_history_head(&app.state.session), head);
}

#[test_case(Status::Idle ; "idle")]
#[test_case(Status::Streaming ; "streaming")]
fn fork_command_with_nothing_to_fork_says_so(status: Status) {
    let (_temp, _, _, mut app) = tempdir_app();
    app.status = status;

    let actions = app.execute_command(cmd(FORK_COMMAND), 0);
    let actions = finish_fork_request(&mut app, actions);

    assert!(actions.is_empty());
    assert_eq!(
        app.status_bar.flash_text(),
        Some(super::session::NOTHING_TO_FORK)
    );
}

#[test]
fn fork_command_follows_a_pending_revert() {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user(FORK_FIRST_PROMPT.into()),
        fork_reply(FORK_FIRST_REPLY),
        Message::user(FORK_RUNNING_PROMPT.into()),
        fork_reply(FORK_FIRST_REPLY),
    ]);
    app.state.session_mut().replace_messages(items.clone());
    app.revert_to(items[2].id, RestoreMode::Conversation);
    app.restored_actions();
    assert!(app.state.session.meta.pending_revert.is_some());

    let forked = forked_by_command(&mut app);

    assert_eq!(forked.session.messages(), &items[..2]);
    assert!(forked.draft.is_none());
}

#[test]
fn fork_command_waits_for_a_cancellation() {
    let (_temp, _, _, mut app) = tempdir_app();
    app.state
        .session_mut()
        .replace_messages(crate::history_items(&ending_on_reply()));
    app.cancelling_run = Some(1);

    let actions = app.execute_command(cmd(FORK_COMMAND), 0);
    let actions = finish_fork_request(&mut app, actions);

    assert!(actions.is_empty());
    assert_eq!(app.status_bar.flash_text(), Some(REVERT_BUSY_MSG));
}

#[test]
fn fork_copies_only_reachable_tool_and_subagent_state_without_mutating_source() {
    let (_temp, _, _, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user("delegate".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "task-live",
                "task",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "task-live".into(),
                content: "done".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
        Message::user("later".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "task-late",
                "task",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
    ]);
    let subagent = crate::history_items(&[
        Message::user("inspect".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "nested-tool",
                "read",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
    ]);
    let session = app.state.session_mut();
    session.replace_messages(items.clone());
    session.set_subagent_messages("task-live".into(), subagent.clone());
    session.set_subagent_messages(
        "task-late".into(),
        crate::history_items(&[Message::user("late".into())]),
    );
    for id in ["task-live", "nested-tool", "task-late"] {
        session.insert_tool_output(id.into(), ToolOutput::Plain(id.into()));
    }
    session.set_subagents(vec![
        StoredSubagent {
            tool_use_id: "task-live".into(),
            parent_tool_use_id: Some("task-live".into()),
            root_tool_use_id: Some("task-live".into()),
            name: "live".into(),
            model: Some("test-model".into()),
            thinking: None,
            fast: false,
            outcome: StoredSubagentOutcome::Done,
        },
        StoredSubagent {
            tool_use_id: "task-late".into(),
            parent_tool_use_id: Some("task-late".into()),
            root_tool_use_id: Some("task-late".into()),
            name: "late".into(),
            model: None,
            thinking: None,
            fast: false,
            outcome: StoredSubagentOutcome::Unknown,
        },
    ]);
    let (kept_turn, later_turn) = (items[0].group_id, items[3].group_id);
    session.set_turn_totals(kept_turn, TurnTotals::default());
    session.set_turn_totals(later_turn, TurnTotals::default());
    let before = serde_json::to_value(&*app.state.session).unwrap();

    let forked = app
        .fork_at(DisplaySource::ToolCall {
            id: items[1].id,
            result_id: Some(items[2].id),
        })
        .unwrap();

    assert_eq!(serde_json::to_value(&*app.state.session).unwrap(), before);
    assert_eq!(forked.session.messages(), &items[..3]);
    assert_eq!(
        forked.session.subagent_messages()["task-live"].as_ref(),
        &subagent
    );
    assert!(!forked.session.subagent_messages().contains_key("task-late"));
    assert_eq!(forked.session.subagents().len(), 1);
    assert!(forked.session.tool_outputs().contains_key("task-live"));
    assert!(forked.session.tool_outputs().contains_key("nested-tool"));
    assert!(!forked.session.tool_outputs().contains_key("task-late"));
    assert_eq!(
        forked.session.turn_totals().keys().collect::<Vec<_>>(),
        [&kept_turn]
    );
    assert_eq!(forked.session.token_usage, TokenUsage::default());
    assert!(forked.session.meta.pending_revert.is_none());
    assert!(forked.session.meta.queued_messages.is_empty());
    assert!(forked.session.meta.active_goal.is_none());
}

#[test_case(false; "typed_direct_launch")]
#[test_case(true; "typed_batch_launch")]
fn typed_task_outputs_select_launch_versions_for_restore_and_fork(batch: bool) {
    const TASK: &str = "neat-wanted-cowbird";
    const FIRST_CALL: &str = "first-launch";
    const NEXT_CALL: &str = "next-launch";
    const FIRST_TEXT: &str = "initial investigation";
    const NEXT_TEXT: &str = "continued investigation";
    const PRIVATE_INVOCATION: &str = "not-a-history-version";
    let (_temp, _, _, mut app) = tempdir_app();
    let tool = if batch { "batch" } else { "task" };
    let mut messages = Vec::new();
    for call in [FIRST_CALL, NEXT_CALL] {
        messages.push(Message::user(call.into()));
        messages.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(call, tool, serde_json::json!({}))],
            ..Default::default()
        });
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        });
        let launch = if batch {
            format!("{call}:0")
        } else {
            call.into()
        };
        let card = serde_json::from_value(serde_json::json!({
            "task_id": TASK, "invocation_id": PRIVATE_INVOCATION,
            "call_id": launch, "root_call_id": call, "label": RESEARCH_NAME,
            "state": "succeeded", "background": true, "mode": "build",
            "generation": 1, "created_at": 1, "updated_at": 2
        }))
        .unwrap();
        let mut output = ToolOutput::Tasks(vec![card]);
        if batch {
            let AgentEvent::ToolStart(event) = batch_roster(call, 1) else {
                unreachable!()
            };
            let Some(ToolOutput::Batch { mut entries, .. }) = event.output else {
                unreachable!()
            };
            entries[0].output = Some(output);
            entries[0].status = caudra_agent::BatchToolStatus::Success;
            output = ToolOutput::Batch {
                entries,
                text: String::new(),
            };
        }
        app.state
            .session_mut()
            .insert_tool_output(call.into(), output);
        app.state.session_mut().set_subagent_history(
            launch,
            crate::history_items(&[Message::user(
                if call == FIRST_CALL {
                    FIRST_TEXT
                } else {
                    NEXT_TEXT
                }
                .into(),
            )]),
            Some(caudra_storage::sessions::StoredSubagentTaskSpec::version()),
        );
    }
    let items = crate::history_items(&messages);
    app.state.session_mut().replace_messages(items.clone());
    app.state.session_mut().set_subagent_history(
        TASK.into(),
        crate::history_items(&[Message::user(FIRST_TEXT.into())]),
        Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
    );
    app.state.session_mut().set_subagents(vec![StoredSubagent {
        tool_use_id: TASK.into(),
        parent_tool_use_id: Some(if batch {
            format!("{NEXT_CALL}:0")
        } else {
            NEXT_CALL.into()
        }),
        root_tool_use_id: Some(NEXT_CALL.into()),
        name: RESEARCH_NAME.into(),
        model: None,
        thinking: None,
        fast: false,
        outcome: StoredSubagentOutcome::Done,
    }]);
    for (index, expected) in [(1, FIRST_TEXT), (4, NEXT_TEXT)] {
        let forked = app
            .fork_at(DisplaySource::ToolCall {
                id: items[index].id,
                result_id: Some(items[index + 1].id),
            })
            .unwrap();
        let history =
            caudra_agent::History::restored(forked.session.subagent_messages()[TASK].to_vec())
                .unwrap();
        assert_eq!(history.as_slice()[0].first_text_content(), Some(expected));
    }
    app.reset_ui_chrome();
    app.restore_display();
    app.focus_task(TASK).unwrap();
    assert_eq!(
        app.chats[app.active_chat].message_at(0).unwrap().text,
        NEXT_TEXT
    );
    app.state.session_mut().meta.history_head = Some(items[2].id);
    let mut missing = AppSession::new(&app.state.session.model, &app.state.session.cwd);
    missing.replace_messages(crate::active_session_history(&app.state.session).unwrap());
    for (call, output) in app.state.session.tool_outputs() {
        missing.insert_tool_output(call.clone(), output.as_ref().clone());
    }
    missing.set_subagents(app.state.session.subagents().to_vec());
    missing.set_subagent_history(
        TASK.into(),
        crate::history_items(&[Message::user(NEXT_TEXT.into())]),
        Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
    );
    app.state.session = Arc::new(missing);
    app.reset_ui_chrome();
    app.restore_display();
    assert!(app.focus_task(TASK).is_err());
    let forked = app
        .fork_at(DisplaySource::ToolCall {
            id: items[1].id,
            result_id: Some(items[2].id),
        })
        .unwrap();
    assert!(!forked.session.subagent_messages().contains_key(TASK));
}

/// A reloaded card has only its stored output to derive an annotation from,
/// so the model comes back from the task's own record instead, on the card
/// that launched it or on its batch's roster.
#[test_case(false; "task_card")]
#[test_case(true; "batch_child")]
fn a_restored_task_names_its_model_on_the_call_that_launched_it(batch: bool) {
    const TASK: &str = "calm-brave-otter";
    const CALL: &str = "launch-call";
    const MODEL: &str = "openai/gpt-6.1-sol";
    const PROMPT: &str = "investigate";
    let (_temp, _, _, mut app) = tempdir_app();
    let launch = if batch {
        format!("{CALL}:0")
    } else {
        CALL.into()
    };
    let messages = [
        Message::user(PROMPT.into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                CALL,
                if batch { "batch" } else { "task" },
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
    ];
    let session = app.state.session_mut();
    session.replace_messages(crate::history_items(&messages));
    session.set_subagent_history(
        launch.clone(),
        crate::history_items(&[Message::user(PROMPT.into())]),
        Some(caudra_storage::sessions::StoredSubagentTaskSpec::version()),
    );
    session.set_subagent_history(
        TASK.into(),
        crate::history_items(&[Message::user(PROMPT.into())]),
        Some(caudra_storage::sessions::StoredSubagentTaskSpec::default()),
    );
    session.set_subagents(vec![StoredSubagent {
        tool_use_id: TASK.into(),
        parent_tool_use_id: Some(launch.clone()),
        root_tool_use_id: Some(CALL.into()),
        name: PROMPT.into(),
        model: Some(MODEL.into()),
        thinking: None,
        fast: false,
        outcome: StoredSubagentOutcome::Done,
    }]);

    app.reset_ui_chrome();
    app.restore_display();

    assert_eq!(app.chats.len(), 2);
    assert_eq!(app.chats[0].tool_model(&launch), Some(MODEL));
}

#[test]
fn fork_copies_only_reachable_managed_outputs_including_nested_subagents() {
    let (_temp, storage, _, mut app) = tempdir_app();
    let source_session_id = app.state.session.id;
    app.state.session_mut().save(&storage).unwrap();
    let store = ToolOutputStore::new(storage.clone());
    let main_ref = store.put(source_session_id, "main full output").unwrap();
    let subagent_ref = store
        .put(source_session_id, "subagent full output")
        .unwrap();
    let nested_ref = store.put(source_session_id, "nested full output").unwrap();
    let outside_ref = store.put(source_session_id, "outside full output").unwrap();
    let items = crate::history_items(&[
        Message::user("delegate".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "task-live",
                "task",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "task-live".into(),
                content: "main preview".into(),
                is_error: false,
                output_ref: Some(main_ref.clone()),
            }],
            ..Default::default()
        },
        Message::user("later".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "outside",
                "read",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "outside".into(),
                content: "outside preview".into(),
                is_error: false,
                output_ref: Some(outside_ref.clone()),
            }],
            ..Default::default()
        },
    ]);
    let subagent = crate::history_items(&[
        Message::user("inspect".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "task-nested",
                "task",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "task-nested".into(),
                content: "subagent preview".into(),
                is_error: false,
                output_ref: Some(subagent_ref.clone()),
            }],
            ..Default::default()
        },
    ]);
    let nested_subagent = crate::history_items(&[
        Message::user("inspect deeper".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "nested-read",
                "read",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "nested-read".into(),
                content: "nested preview".into(),
                is_error: false,
                output_ref: Some(nested_ref.clone()),
            }],
            ..Default::default()
        },
    ]);
    let session = app.state.session_mut();
    session.replace_messages(items.clone());
    session.set_subagent_messages("task-live".into(), subagent.clone());
    session.set_subagent_messages("task-nested".into(), nested_subagent.clone());

    let mut forked = app.fork_at(DisplaySource::ToolResult(items[2].id)).unwrap();
    forked.session.save(&storage).unwrap();

    assert_eq!(forked.session.messages(), &items[..3]);
    assert_eq!(
        forked.session.subagent_messages()["task-live"].as_ref(),
        &subagent
    );
    assert_eq!(
        forked.session.subagent_messages()["task-nested"].as_ref(),
        &nested_subagent
    );
    for (output_ref, expected) in [
        (&main_ref, "main full output"),
        (&subagent_ref, "subagent full output"),
        (&nested_ref, "nested full output"),
    ] {
        assert_eq!(
            store
                .read(forked.session.id, output_ref.id.clone(), 1, 10)
                .unwrap()
                .text,
            expected
        );
    }
    assert!(matches!(
        store.read(forked.session.id, outside_ref.id, 1, 10),
        Err(ToolOutputError::NotFound { .. })
    ));
}

#[test_case(false; "single_reference")]
#[test_case(true; "duplicate_references")]
fn fork_reloads_truncated_task_observation_without_output_retrieval(duplicate: bool) {
    const TASK: &str = "bright-calm-wren";
    const INVOCATION: &str = "private-background-invocation";
    const EVENT: &str = "private-background-event";
    const OUTCOME: &str =
        r#"{"output":"Complete background result beyond the preview","success":true}"#;
    const UNRELATED: &str = "Unrelated output mentioned only in prose";
    const ACK: &str = "The background task finished.";
    let (_temp, storage, _, mut app) = tempdir_app();
    let source = app.state.session.id;
    app.state.session_mut().save(&storage).unwrap();
    let store = ToolOutputStore::new(storage.clone());
    let reference = store.put(source, OUTCOME).unwrap();
    let unrelated = store.put(source, UNRELATED).unwrap();
    let origin = TaskEventOrigin {
        task_id: TASK.into(),
        invocation_id: INVOCATION.into(),
        event_id: EVENT.into(),
    };
    let delivery = format!(
        "Task {TASK}: success.\n\nResult preview truncated.\nRead full outcome: tool_output {}\nMentioned only: {}",
        reference.id, unrelated.id,
    );
    let mut observation = Message::task_observation(delivery.clone(), origin.clone());
    observation.retained_output_refs = vec![reference.clone()];
    if duplicate {
        observation.retained_output_refs.push(reference.clone());
    }
    let mut messages = vec![
        Message::user("Run a background task".into()),
        observation.clone(),
    ];
    if duplicate {
        let mut repeated = observation;
        repeated
            .task_event
            .as_mut()
            .unwrap()
            .event_id
            .push_str("-next");
        messages.push(repeated);
    }
    messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: ACK.into() }],
        ..Default::default()
    });
    let items = crate::history_items(&messages);
    let head = items.last().unwrap().id;
    app.state.session_mut().replace_messages(items);
    app.state.session_mut().save(&storage).unwrap();
    app.state.session = Arc::new(AppSession::load(source, &storage).unwrap());
    let mut forked = app.fork_at(DisplaySource::AssistantText(head)).unwrap();
    let target = forked.session.id;
    forked.session.save(&storage).unwrap();
    let reloaded = AppSession::load(target, &storage).unwrap();
    let projected = project_messages(reloaded.messages()).unwrap();
    let delivered = projected
        .iter()
        .find(|message| message.task_event.as_ref() == Some(&origin))
        .unwrap();
    assert_eq!(delivered.retained_output_refs, from_ref(&reference));
    assert_eq!(delivered.first_text_content(), Some(delivery.as_str()));
    let read = store.read(target, reference.id.clone(), 1, 10).unwrap();
    assert_eq!(read.text, OUTCOME);
    assert_eq!(read.total_bytes, OUTCOME.len());
    assert!(matches!(
        store.read(target, unrelated.id, 1, 10),
        Err(ToolOutputError::NotFound { .. })
    ));
    app.state.session = Arc::new(reloaded);
    app.reset_ui_chrome();
    app.restore_display();
    let chat = app.main_chat();
    let display = (0..chat.message_count()).filter_map(|index| chat.message_at(index)).find(|message| {
        matches!(&message.role, DisplayRole::TaskDelivery(saved) if **saved == origin)
    }).unwrap();
    assert_eq!(display.text, delivery);
}

#[test]
fn compacted_fork_copies_subagent_artifacts_without_top_level_refs() {
    let (_temp, storage, _, mut app) = tempdir_app();
    app.state.session_mut().save(&storage).unwrap();
    let store = ToolOutputStore::new(storage.clone());
    let output_ref = store
        .put(app.state.session.id, "nested full output")
        .unwrap();
    let items = crate::history_items(&[
        Message::user("What did we do so far?".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: format!("Nested output ID: {}", output_ref.id),
            }],
            retained_subagent_ids: vec!["old-task".into()],
            is_compaction_summary: true,
            ..Default::default()
        },
    ]);
    let subagent = crate::history_items(&[Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "nested-read".into(),
            content: "preview".into(),
            is_error: false,
            output_ref: Some(output_ref.clone()),
        }],
        ..Default::default()
    }]);
    let session = app.state.session_mut();
    session.replace_messages(items.clone());
    session.set_subagent_messages("old-task".into(), subagent.clone());

    let mut forked = app
        .fork_at(DisplaySource::AssistantText(items[1].id))
        .unwrap();
    forked.session.save(&storage).unwrap();

    assert_eq!(
        forked.session.subagent_messages()["old-task"].as_ref(),
        &subagent
    );
    assert_eq!(
        store
            .read(forked.session.id, output_ref.id, 1, 10)
            .unwrap()
            .text,
        "nested full output"
    );
}

#[test]
fn fork_save_fails_when_referenced_managed_output_is_missing() {
    let (_temp, storage, _, mut app) = tempdir_app();
    let source_session_id = app.state.session.id;
    app.state.session_mut().save(&storage).unwrap();
    let store = ToolOutputStore::new(storage.clone());
    let missing_ref = store.put(source_session_id, "missing full output").unwrap();
    store.delete(source_session_id, &missing_ref.id).unwrap();
    let items = crate::history_items(&[
        Message::user("inspect".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                "read-1",
                "read",
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "read-1".into(),
                content: "preview".into(),
                is_error: false,
                output_ref: Some(missing_ref.clone()),
            }],
            ..Default::default()
        },
    ]);
    app.state.session_mut().replace_messages(items.clone());

    let mut forked = app.fork_at(DisplaySource::ToolResult(items[2].id)).unwrap();
    let error = forked.session.save(&storage).unwrap_err().to_string();

    assert!(error.contains(&missing_ref.id.to_string()));
    assert!(error.contains(&source_session_id.to_string()));
    assert!(AppSession::load(forked.session.id, &storage).is_err());
}

/// The task history of a fork shows the runs its history keeps, transcripts
/// included, and none its source ran past the point it was forked at.
#[test]
fn fork_keeps_the_task_runs_of_the_calls_it_keeps() {
    const TASK: &str = "calm-kept-task";
    const KEPT_CALL: &str = "task-kept-call";
    const LATE_CALL: &str = "task-late-call";
    const KEPT_RUN: &str = "kept-run";
    const LATE_RUN: &str = "late-run";
    const TRANSCRIPT: &str = r#"[{"role":"user","content":"inspect"}]"#;
    let (_temp, storage, _, mut app) = tempdir_app();
    let task_call = |id: &str| Message {
        role: Role::Assistant,
        content: vec![ContentBlock::tool_use(id, "task", serde_json::json!({}))],
        ..Default::default()
    };
    let items = crate::history_items(&[
        Message::user("delegate".into()),
        task_call(KEPT_CALL),
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: KEPT_CALL.into(),
                content: "done".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
        Message::user("later".into()),
        task_call(LATE_CALL),
    ]);
    let session = app.state.session_mut();
    session.replace_messages(items.clone());
    session.set_subagent_messages(
        TASK.into(),
        crate::history_items(&[Message::user("inspect".into())]),
    );
    session.set_subagents(vec![StoredSubagent {
        tool_use_id: TASK.into(),
        parent_tool_use_id: Some(KEPT_CALL.into()),
        root_tool_use_id: Some(KEPT_CALL.into()),
        name: TASK.into(),
        model: None,
        thinking: None,
        fast: false,
        outcome: StoredSubagentOutcome::Done,
    }]);
    session.save(&storage).unwrap();
    let source = session.id;
    let database = SessionDatabase::open(&storage).unwrap();
    let retry = RuntimeRetry::new(None, &|| false);
    for (sequence, (run, call)) in (1..).zip([(KEPT_RUN, KEPT_CALL), (LATE_RUN, LATE_CALL)]) {
        let record = TaskRecord {
            payload: Default::default(),
            owner: Default::default(),
            created_at: sequence,
            updated_at: sequence,
            sequence,
            task_id: TASK.into(),
            invocation_id: run.into(),
            root_call_id: call.into(),
            generation: 1,
            state: "succeeded".into(),
            background: false,
            receipt_accepted: true,
            mode: "build".into(),
            request: serde_json::json!({"call_id": call}),
            outcome: Some(serde_json::json!({"success": true})),
            output_ref: None,
            spec: serde_json::json!({}),
            events: Vec::new(),
        };
        let transcript = TranscriptWrite::Save(StoredTranscript::new(TRANSCRIPT).unwrap());
        database
            .save_background_task_runtime(source, &record, &transcript, &retry)
            .unwrap();
    }

    let mut forked = app
        .fork_at(DisplaySource::ToolCall {
            id: items[1].id,
            result_id: Some(items[2].id),
        })
        .unwrap();
    forked.session.save(&storage).unwrap();

    let fork = forked.session.id;
    let task = BackgroundLookup::Task {
        task_id: TASK,
        version: None,
    };
    let kept = database.background_lookup(fork, &task).unwrap();
    assert_eq!(
        kept.map(|record| record.invocation_id).as_deref(),
        Some(KEPT_RUN)
    );
    assert_eq!(
        database
            .background_transcript(fork, KEPT_RUN)
            .unwrap()
            .as_deref(),
        Some(TRANSCRIPT)
    );
    let late = BackgroundLookup::Invocation(LATE_RUN);
    assert!(database.background_lookup(fork, &late).unwrap().is_none());
}

#[test_case(kb::MOVE_SESSION, false; "move_current")]
#[test_case(kb::MIGRATE_SESSIONS, true; "migrate_directory")]
fn session_picker_relocation_keys_request_runtime_preflight(bind: Bind, bulk: bool) {
    let mut app = test_app();
    app.sessions_browse();
    let actions = app.update(Msg::Key(bind.to_key_event()));
    assert!(matches!(
        &actions[..],
        [Action::OpenSessionRelocation { bulk: actual_bulk, destination: None }]
            if *actual_bulk == bulk
    ));
    assert!(!app.session_picker.is_open());
    assert!(!app.session_relocation_picker.is_open());
    assert!(!app.btw.is_open(), "the picker keeps its F2");
}

/// The picker's live half never moves for a session this process does not
/// have open, so a delete that only the writer thread can finish left the row
/// on screen for as long as the picker stayed up.
#[test]
fn deleting_a_stored_session_drops_it_from_the_open_picker() {
    let (_temp, storage, writer, mut app) = tempdir_app();
    let mut stored = AppSession::new(&app.state.session.model, &app.state.session.cwd);
    let id = stored.id;
    stored.save(&storage).unwrap();
    app.sessions_browse();
    assert!(app.session_picker.ids().contains(&id), "{PICKER_MISSED_IT}");
    assert_eq!(app.refresh_session_picker(), Dirty::NO, "{QUIET}");

    writer.delete_sync(id).unwrap();

    assert_eq!(app.refresh_session_picker(), Dirty::YES, "{OWED}");
    assert!(!app.session_picker.ids().contains(&id), "{PICKER_KEPT_IT}");
    assert_eq!(app.refresh_session_picker(), Dirty::NO, "{QUIET}");
}

/// The transcript binds hand every key to the open overlay, so this walks the
/// whole chain, not just the list. With nothing typed in the filter, bare
/// `Home` and `End` are the list's too.
#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn the_list_end_keys_reach_an_open_picker_list(kind: KeyEventKind) {
    let (_temp, storage, _writer, mut app) = tempdir_app();
    for _ in 0..PICKER_ROWS {
        let mut stored = AppSession::new(&app.state.session.model, &app.state.session.cwd);
        stored.save(&storage).unwrap();
    }
    app.sessions_browse();
    let last = app.session_picker.ids().len() - 1;
    assert!(last > 0, "{PICKER_NEEDS_ROWS}");

    dispatch_reported_key(&mut app, key(KeyCode::End), kind);
    assert_eq!(app.session_picker.selected_index(), Some(last));

    dispatch_reported_key(&mut app, key(KeyCode::Home), kind);
    assert_eq!(app.session_picker.selected_index(), Some(0));

    dispatch_reported_key(&mut app, workbench_keys::LIST_LAST.to_key_event(), kind);
    assert_eq!(app.session_picker.selected_index(), Some(last));

    dispatch_reported_key(&mut app, workbench_keys::LIST_FIRST.to_key_event(), kind);
    assert_eq!(app.session_picker.selected_index(), Some(0));
}

#[test]
fn retitling_a_stored_session_refreshes_the_open_picker() {
    let (_temp, storage, writer, mut app) = tempdir_app();
    let mut stored = AppSession::new(&app.state.session.model, &app.state.session.cwd);
    let id = stored.id;
    stored.save(&storage).unwrap();
    app.sessions_browse();
    assert_eq!(app.refresh_session_picker(), Dirty::NO, "{QUIET}");
    let mut renamed = AppSession::load(id, &storage).unwrap();
    renamed.set_title(GENERATED_TITLE.into());

    writer.save_sync(Arc::new(renamed)).unwrap();

    assert_eq!(app.refresh_session_picker(), Dirty::YES, "{OWED}");
}

#[test]
fn fork_copies_execution_settings_but_resets_conversation_state() {
    let (_temp, _, _, mut app) = tempdir_app();
    let plan = PathBuf::from(&app.state.session.cwd).join(HANDOFF_PLAN_FILE);
    PlanFile::new(plan.clone())
        .unwrap()
        .write(HANDOFF_PLAN_CONTENT)
        .unwrap();
    app.state.mode = Mode::Plan;
    app.state.plan = PlanState::Ready(plan.clone());
    app.state.thinking = ThinkingConfig::Adaptive;
    app.state.fast = true;
    app.state.system_prompt_profile_name = "review".into();
    app.permissions
        .load_structured_conversation_rules(vec![conversation_permission_record()]);
    app.permissions.set_session_mode(Some(PermissionMode::Yolo));
    app.state.token_usage.input = 42;
    app.state.session_mut().meta.input_draft = Some("old draft".into());
    app.state.session_mut().meta.queued_messages = vec![stored_queued_prompt("queued")];
    app.state.session_mut().meta.active_goal = Some(Box::new(StoredActiveGoal {
        goal: 1,
        set_at_ms: 0,
        condition: GOAL_CONDITION.into(),
        evaluations: 0,
        elapsed_ms: 0,
        usage: StoredTokenUsage::default(),
        last_verdict: None,
        last_reason: None,
        wait: None,
        kickoff_pending: false,
        stalled: false,
    }));
    let items = crate::history_items(&[Message::user("prompt".into())]);
    let source = DisplaySource::User(items[0].id);
    app.state.session_mut().replace_messages(items);

    let forked = app.fork_at(source).unwrap();
    let child = forked.session;

    assert_eq!(child.model, app.state.session.model);
    assert_eq!(child.cwd, app.state.session.cwd);
    assert_eq!(child.meta.mode, Some(StoredMode::Plan));
    let copy = PathBuf::from(child.meta.plan_path.as_deref().unwrap());
    assert_ne!(copy, plan);
    assert_eq!(
        PlanFile::new(copy).unwrap().read().unwrap(),
        HANDOFF_PLAN_CONTENT
    );
    assert!(child.meta.plan_written);
    assert_eq!(child.meta.thinking, Some(StoredThinking::Adaptive));
    assert!(child.meta.fast);
    assert_eq!(child.meta.system_prompt_profile.as_deref(), Some("review"));
    assert!(child.meta.structured_permission_rules.is_empty());
    assert_eq!(child.meta.permission_mode, Some(PermissionMode::Yolo));
    assert_eq!(child.token_usage, TokenUsage::default());
    assert!(child.usage_by_model().is_empty());
    assert!(child.meta.input_draft.is_none());
    assert!(child.meta.input_draft_images.is_empty());
    assert!(child.meta.queued_messages.is_empty());
    assert!(child.meta.active_goal.is_none());
    assert!(child.meta.goal_result.is_none());
    assert!(child.meta.pending_revert.is_none());
}

#[test_case(PermissionMode::Ask, Some(PermissionMode::Yolo), PermissionMode::Yolo, PermissionMode::Ask; "stored_yolo")]
#[test_case(PermissionMode::Yolo, None, PermissionMode::Yolo, PermissionMode::Ask; "seed_yolo")]
#[test_case(PermissionMode::Yolo, Some(PermissionMode::Ask), PermissionMode::Ask, PermissionMode::Yolo; "ask_overrides_yolo")]
#[test_case(PermissionMode::Ask, None, PermissionMode::Ask, PermissionMode::Yolo; "seed_ask")]
#[test_case(PermissionMode::Ask, Some(PermissionMode::Auto), PermissionMode::Auto, PermissionMode::Ask; "stored_auto")]
#[test_case(PermissionMode::Auto, None, PermissionMode::Auto, PermissionMode::Ask; "seed_auto")]
fn fork_permission_mode_survives_save_and_resume(
    seed: PermissionMode,
    stored: Option<PermissionMode>,
    expected: PermissionMode,
    destination_seed: PermissionMode,
) {
    let (_temp, dir, writer, mut app) = tempdir_app();
    app.permissions.set_seed_mode(seed);
    app.permissions.set_session_mode(stored.clone());
    let record = conversation_permission_record();
    app.permissions
        .load_structured_conversation_rules(vec![record.clone()]);
    let items = crate::history_items(&[
        Message::user(RESUMED_PROMPT.into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: HANDOFF_PLAN_CONTENT.into(),
            }],
            ..Default::default()
        },
    ]);
    let source = DisplaySource::AssistantText(items[1].id);
    app.state.session_mut().replace_messages(items);
    let parent_meta = serde_json::to_value(&app.state.session.meta).unwrap();

    let forked = app.fork_at(source).unwrap();
    assert_eq!(forked.session.meta.permission_mode, Some(expected.clone()));
    assert!(forked.session.meta.structured_permission_rules.is_empty());
    assert_eq!(app.permissions.mode(), expected);
    assert_eq!(app.permissions.persisted_mode(), stored);
    assert_eq!(
        serde_json::to_value(&app.state.session.meta).unwrap(),
        parent_meta
    );
    let rules = app.permissions.structured_conversation_rules_snapshot();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].id, record.id);
    assert_eq!(rules[0].rule, record.rule);

    let id = forked.session.id;
    writer.save_sync(Arc::new(forked.session)).unwrap();
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    assert_eq!(saved.meta.permission_mode, Some(expected.clone()));
    let resumed_writer = Arc::new(test_writer(dir.clone()));
    let mut resumed = build_app(dir, Arc::clone(&resumed_writer));
    resumed.permissions.set_seed_mode(destination_seed);
    resumed.state.session = Arc::new(saved);
    resumed.restore_resumed_session();
    assert_eq!(resumed.permissions.mode(), expected);
    assert!(
        resumed
            .permissions
            .structured_conversation_rules_snapshot()
            .is_empty()
    );
    drain_writer(resumed, resumed_writer);
}

/// The text of the plan `target` names, read as `owner`, the session whose
/// document it is.
fn plan_text(app: &App, owner: &str, target: &PlanTarget) -> String {
    match target {
        PlanTarget::Local(path) => PlanFile::new(Path::new(&app.state.session.cwd).join(path))
            .unwrap()
            .read()
            .unwrap(),
        PlanTarget::Remote(reference) => {
            let store = app.local_documents.as_ref().unwrap();
            let document = LocalDocumentRef::Plan(reference.clone());
            store
                .read(store.project_key(), Some(owner), &document)
                .unwrap()
                .content
        }
    }
}

fn write_plan_text(app: &App, owner: &str, target: &PlanTarget, text: &str) {
    match target {
        PlanTarget::Local(path) => {
            PlanFile::new(Path::new(&app.state.session.cwd).join(path))
                .unwrap()
                .write(text)
                .unwrap();
        }
        PlanTarget::Remote(reference) => {
            let store = app.local_documents.as_ref().unwrap();
            let document = LocalDocumentRef::Plan(reference.clone());
            store
                .write(store.project_key(), Some(owner), &document, text)
                .unwrap();
        }
    }
}

fn fork_after_first_prompt(app: &mut App) -> ForkedSession {
    let items = crate::history_items(&[Message::user("prompt".into())]);
    let source = DisplaySource::User(items[0].id);
    app.state.session_mut().replace_messages(items);
    app.fork_at(source).unwrap()
}

/// A fork revises a plan of its own, drafting or ready as its parent's is, so
/// neither session's writes reach the other's.
#[test_case(false, false ; "local_drafting")]
#[test_case(false, true ; "local_ready")]
#[test_case(true, false ; "remote_drafting")]
#[test_case(true, true ; "remote_ready")]
fn fork_copies_the_plan_into_a_document_of_its_own(remote: bool, ready: bool) {
    let mut app = if remote {
        remote_plan_app()
    } else {
        plan_app()
    };
    if !ready {
        app.state.plan.mark_drafting();
    }
    let parent = app.state.plan.target().unwrap();

    let forked = fork_after_first_prompt(&mut app);

    let child = &forked.session;
    assert!(forked.warning.is_none());
    assert_eq!(child.meta.plan_written, ready);
    assert_eq!(child.meta.plan_path.is_some(), !remote);
    let copy = PlanTarget::from(child.meta.plan_target.as_ref().unwrap());
    let owner = child.id.to_string();
    assert_eq!(plan_text(&app, &owner, &copy), HANDOFF_PLAN_CONTENT);
    write_plan_text(&app, &owner, &copy, HANDOFF_PLAN_CHANGED);
    assert_eq!(
        plan_text(&app, &app.state.session.id.to_string(), &parent),
        HANDOFF_PLAN_CONTENT
    );
}

/// A plan that cannot be copied does not stop the fork: it goes ahead without
/// one, and says so.
#[test_case(false ; "local_unreadable")]
#[test_case(true ; "remote_store_unavailable")]
fn a_fork_whose_plan_cannot_be_copied_has_none(remote: bool) {
    let mut app = if remote {
        remote_plan_app()
    } else {
        plan_app()
    };
    if remote {
        app.local_documents = None;
    } else {
        let path = Path::new(&app.state.session.cwd).join(HANDOFF_PLAN_FILE);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
    }

    let forked = fork_after_first_prompt(&mut app);

    let meta = &forked.session.meta;
    assert!(meta.plan_target.is_none());
    assert!(meta.plan_path.is_none());
    assert!(!meta.plan_written);
    assert!(
        forked
            .warning
            .as_deref()
            .is_some_and(|warning| warning.starts_with(PLAN_COPY_FAILED))
    );
}

#[test]
fn revert_is_rejected_while_streaming() {
    let mut app = build_rewind_app();
    let source = DisplaySource::AssistantText(app.state.session.messages()[1].id);
    let head = crate::session_history_head(&app.state.session);
    app.status = Status::Streaming;

    app.revert_at(source, RestoreMode::Conversation);
    let actions = app.restored_actions();

    assert!(actions.is_empty());
    assert_eq!(crate::session_history_head(&app.state.session), head);
    assert_eq!(app.status_bar.flash_text(), Some(REVERT_BUSY_MSG));
}

#[test]
fn revert_and_unrevert_are_rejected_while_cancellation_is_pending() {
    let mut reverting = build_rewind_app();
    let second_user = reverting.state.session.messages()[3].id;
    let original_head = crate::session_history_head(&reverting.state.session);
    reverting.status = Status::Streaming;
    reverting.run_id = 1;
    let _reverting_receiver = attach_processing_queue(&mut reverting);
    reverting.handle_cancel();

    reverting.revert_to(second_user, RestoreMode::Conversation);
    assert!(reverting.restored_actions().is_empty());
    assert_eq!(
        crate::session_history_head(&reverting.state.session),
        original_head
    );

    let mut unreverting = build_rewind_app();
    unreverting.revert_to(second_user, RestoreMode::Conversation);
    unreverting.restored_actions();
    let reverted_head = crate::session_history_head(&unreverting.state.session);
    unreverting.status = Status::Streaming;
    unreverting.run_id = 1;
    let _unreverting_receiver = attach_processing_queue(&mut unreverting);
    unreverting.handle_cancel();

    unreverting.unrevert();
    assert!(unreverting.restored_actions().is_empty());
    assert_eq!(
        crate::session_history_head(&unreverting.state.session),
        reverted_head
    );
}

#[test]
fn auth_restored_clears_only_the_matching_waiter() {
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

    app.update(subagent_msg(
        AgentEvent::AuthRestored,
        "sub1",
        Some("research"),
    ));

    assert_eq!(
        app.pending_input,
        PendingInput::AuthRetry {
            waiters: HashMap::from([(None, main_rx.request_id().to_owned())])
        }
    );
    app.update(agent_msg(AgentEvent::AuthRestored));
    assert_eq!(app.pending_input, PendingInput::None);
}

#[test_case(42, false ; "restores_scroll_position")]
#[test_case(0,  true  ; "restores_auto_scroll")]
fn search_escape_restores_scroll(scroll_top: u32, auto_scroll: bool) {
    let mut app = test_app();
    app.active_chat().restore_scroll(scroll_top, auto_scroll);

    app.update(Msg::Key(kb::SEARCH.to_key_event()));
    app.update(Msg::Key(key(KeyCode::Esc)));

    assert!(!app.search_modal.is_open());
    assert_eq!(app.active_chat().scroll_top(), scroll_top);
    assert_eq!(app.active_chat().auto_scroll(), auto_scroll);
}

#[test]
fn a_new_session_forgets_the_unsent_btw_question() {
    let mut app = ask_draft_typed();
    app.update(Msg::Key(key(KeyCode::Esc)));

    app.reset_session();
    app.task_host = Some(btw_host());
    press_ask_btw(&mut app);

    assert!(app.btw.is_open());
    assert!(btw_input(&app).is_empty());
}

const SEARCH_SCROLL_TOP: u32 = 3;

const RESTORED_SCROLL: &str = "dismissing the search owes the transcript its scroll back";

#[test]
fn a_press_outside_the_search_modal_restores_the_scroll_it_saved() {
    let mut app = test_app();
    app.main_chat().push(DisplayMessage::new(
        DisplayRole::Assistant,
        "searchable item".into(),
    ));
    let _ = rendered(&mut app);
    app.search_modal.open(SEARCH_SCROLL_TOP, false);
    let _ = rendered(&mut app);
    let (column, row) = OUTSIDE_MODAL;
    assert!(!app.search_modal.contains(Position::new(column, row)));

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(!app.search_modal.is_open(), "{LEFT_STANDING}");
    assert_eq!(
        app.chats[0].scroll_top(),
        SEARCH_SCROLL_TOP,
        "{RESTORED_SCROLL}"
    );
    assert!(!app.chats[0].auto_scroll(), "{RESTORED_SCROLL}");
}

/// The stale event is dropped, yet the cancelled turn still reaches disk: the
/// next frame's checkpoint syncs the mirror whatever event arrived.
#[test_case(done() ; "stale_done")]
#[test_case(
    AgentEvent::Error { message: "timeout".into() } ; "stale_error"
)]
fn checkpoint_after_cancel_persists_the_cancelled_turn(event: AgentEvent) {
    let mut app = streaming_app_with_history();
    let old_run_id = app.run_id;
    cancel_app(&mut app);
    assert_ne!(app.run_id, old_run_id);
    assert!(app.state.session.messages().is_empty());

    app.update(agent_msg_with_run_id(event, old_run_id));
    app.checkpoint();
    assert_eq!(app.state.session.messages().len(), 2);
}

#[test]
fn parent_error_refreshes_picker_and_persists_only_completed_children() {
    let mut app = streaming_app_with_history();
    app.update(subagent_msg_with_model(
        AgentEvent::TextDelta { text: "one".into() },
        "task1",
        "first",
        "model-a",
    ));
    finish_subagent(&mut app, "task1", false);
    app.update(subagent_msg_with_model(
        AgentEvent::TextDelta { text: "two".into() },
        "task2",
        "second",
        "model-b",
    ));
    app.update(subagent_msg_with_model(
        AgentEvent::TextDelta {
            text: "three".into(),
        },
        "task3",
        "third",
        "model-c",
    ));
    finish_subagent(&mut app, "task3", false);

    app.update(agent_msg(AgentEvent::Error {
        message: "boom".into(),
    }));

    app.checkpoint();
    let saved: Vec<_> = app
        .state
        .session
        .subagents()
        .iter()
        .map(|subagent| {
            (
                subagent.tool_use_id.as_str(),
                subagent.name.as_str(),
                subagent.model.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        saved,
        vec![
            ("task1", "first", Some("model-a")),
            ("task3", "third", Some("model-c")),
        ]
    );
}

#[test_case(false ; "implement")]
#[test_case(true ; "clear_and_implement")]
fn blocked_plan_submission_preserves_state(clear: bool) {
    let mut app = plan_app();
    app.cancelling_run = Some(app.run_id);
    let plan = app.state.plan.clone();
    assert!(app.implement_plan(clear).is_empty());
    assert_eq!(app.state.plan, plan);
    assert_eq!(app.state.mode, Mode::Plan);
    assert!(app.plan_form.is_visible());
    assert_eq!(app.status_bar.flash_text(), Some(REVERT_BUSY_MSG));
}

#[test]
fn reset_session_closes_plan_form() {
    let mut app = plan_app();
    assert!(app.plan_form.is_visible());

    app.reset_session();
    assert!(!app.plan_form.is_visible());
}

/// The level has to reach disk on the way through, or the next session opens
/// on whatever the last one happened to leave in its own meta.
#[test]
fn a_chosen_reasoning_effort_reaches_the_next_session() {
    let (_tmp, dir, _writer, mut app) = tempdir_app();
    let spec = app.state.model.spec();
    assert_eq!(
        caudra_storage::thinking::read(&dir, &spec),
        None,
        "{LEVEL_UNSET}"
    );

    app.set_thinking("high").unwrap();
    prefs::flushed().recv().unwrap();
    assert_eq!(
        caudra_storage::thinking::read(&dir, &spec),
        Some(StoredThinking::Effort {
            level: "high".into()
        }),
        "{LEVEL_UNSAVED}"
    );

    app.update(Msg::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)));
    prefs::flushed().recv().unwrap();
    assert_eq!(
        caudra_storage::thinking::read(&dir, &spec),
        Some(app.state.thinking.clone().into()),
        "{LEVEL_UNSAVED}"
    );
}

#[test_case(None, None, SETUP_MEDIUM_EFFORT ; "first_setup_uses_medium")]
#[test_case(Some(SETUP_HIGH_EFFORT), None, SETUP_HIGH_EFFORT ; "remembered_effort_wins")]
#[test_case(Some(SETUP_OFF), None, SETUP_OFF ; "remembered_off_wins")]
#[test_case(None, Some(SETUP_OFF), SETUP_OFF ; "explicit_session_or_config_off_wins")]
#[test_case(Some(SETUP_HIGH_EFFORT), Some(SETUP_OFF), SETUP_OFF ; "explicit_override_beats_remembered")]
fn openai_setup_selects_model_and_restores_thinking(
    remembered: Option<&str>,
    explicit: Option<&str>,
    expected: &str,
) {
    let (_tmp, dir, _writer, mut app) = tempdir_app();
    let model = Model::from_spec(OPENAI_SETUP_MODEL).unwrap();
    if let Some(remembered) = remembered {
        app.prefs.remember_thinking(
            OPENAI_SETUP_MODEL,
            StoredThinking::parse_setting(remembered).unwrap(),
        );
    }
    if let Some(explicit) = explicit {
        app.state.session_mut().meta.thinking =
            Some(StoredThinking::parse_setting(explicit).unwrap());
        app.state = SessionState::from_session(
            app.state.session.as_ref().clone(),
            &app.state.model,
            &dir,
            &ModelPolicy::default(),
            Mode::Plan,
        );
    }
    app.checkpoint();

    let actions = app.handle_login_picker_action(LoginPickerAction::Authenticated {
        model_spec: OPENAI_SETUP_MODEL.into(),
    });
    assert!(matches!(
        actions.as_slice(),
        [Action::CompleteProviderSetup(spec), Action::RefreshModels] if spec == OPENAI_SETUP_MODEL
    ));
    app.select_setup_model(&model);

    let expected: ThinkingConfig = StoredThinking::parse_setting(expected).unwrap().into();
    assert_eq!(app.state.model.spec(), OPENAI_SETUP_MODEL);
    assert_eq!(app.state.thinking, expected);
    app.checkpoint();
    let restored = SessionState::from_session(
        app.state.session.as_ref().clone(),
        &model,
        &dir,
        &ModelPolicy::default(),
        Mode::Plan,
    );
    assert_eq!(restored.thinking, expected);
    prefs::flushed().recv().unwrap();
    assert_eq!(
        caudra_storage::thinking::read(&dir, OPENAI_SETUP_MODEL),
        Some(StoredThinking::parse_setting(remembered.unwrap_or(SETUP_MEDIUM_EFFORT)).unwrap()),
    );
}

#[test]
fn thinking_restored_from_session_meta() {
    let tmp = TempDir::new().unwrap();
    let storage = StateDir::from_path(tmp.path().to_path_buf());
    let mut session = AppSession::new("test-model", "/tmp/test");
    session.meta.thinking = Some(StoredThinking::Budget { tokens: 4096 });

    let state = SessionState::from_session(
        session,
        &test_model(),
        &storage,
        &caudra_config::ModelPolicy::default(),
        Mode::Plan,
    );
    assert_eq!(state.thinking, ThinkingConfig::Budget(4096));
}

#[test]
fn fast_restored_from_session_meta() {
    let tmp = TempDir::new().unwrap();
    let storage = StateDir::from_path(tmp.path().to_path_buf());
    let mut session = AppSession::new("anthropic/claude-opus-4-8", "/tmp/test");
    session.meta.fast = true;

    let state = SessionState::from_session(
        session,
        &test_model(),
        &storage,
        &caudra_config::ModelPolicy::default(),
        Mode::Plan,
    );
    assert!(state.fast);
}

#[test]
fn fast_normalized_off_when_restored_onto_ineligible_model() {
    let tmp = TempDir::new().unwrap();
    let storage = StateDir::from_path(tmp.path().to_path_buf());
    // Saved as fast=true, but sonnet cannot do fast mode, so restoring must drop
    // it to false or the UI would show a phantom [fast] badge.
    let mut session = AppSession::new(SONNET_SPEC, "/tmp/test");
    session.meta.fast = true;

    let state = SessionState::from_session(
        session,
        &test_model(),
        &storage,
        &caudra_config::ModelPolicy::default(),
        Mode::Plan,
    );
    assert!(!state.fast);
}

#[test_case(KeyEventKind::Repeat; "repeat")]
#[test_case(KeyEventKind::Release; "release")]
fn session_title_generation_requires_a_fresh_press(kind: KeyEventKind) {
    let mut app = test_app();
    open_repeat_test_session_picker(&mut app);
    assert!(dispatch_reported_key(&mut app, kb::GENERATE_TITLE.to_key_event(), kind).is_empty());
    assert!(app.session_picker.is_open());
    assert!(dispatch_reported_key(&mut app, kb::GENERATE_TITLE.to_key_event(), KeyEventKind::Press)
        .iter()
        .any(|action| matches!(action, Action::GenerateSessionTitle(id) if *id == app.state.session.id)));
}

#[test_case(KeyEventKind::Press; "press")]
#[test_case(KeyEventKind::Repeat; "repeat")]
fn session_rename_preserves_text_and_backspace_repeats(kind: KeyEventKind) {
    let mut app = test_app();
    open_repeat_test_session_picker(&mut app);
    app.update(Msg::Key(kb::RENAME_SESSION.to_key_event()));
    dispatch_reported_key(&mut app, key(KeyCode::Char('X')), kind);
    assert!(rendered(&mut app).contains(&format!("{REPEAT_FIELD_TEXT}X")));
    for _ in 0..2 {
        dispatch_reported_key(&mut app, key(KeyCode::Backspace), kind);
    }
    assert!(dispatch_reported_key(&mut app, key(KeyCode::Enter), KeyEventKind::Repeat).is_empty());
    let actions = app.update(Msg::Key(key(KeyCode::Enter)));
    assert!(actions.iter().any(|action| matches!(action,
        Action::SetSessionTitle { id, title } if *id == app.state.session.id && title == REPEAT_FIELD_EDITED)));
    assert!(app.input_box.is_empty());
}

const UNSENT_DRAFT: &str = "half typed thought";

const LIVE_AGENT_TEXT: &str = "live agent turn";

const STORED_SESSION_TEXT: &str = "other session talk";

const SWITCHED_DRAFT: &str = "draft typed after switching";

const BUMP_TITLE: &str = "title bump ";

const TOOL_IDS: [&str; 2] = ["tool-a", "tool-b"];

const FINISHED_TASK_ID: &str = "task-finished";

const UNFINISHED_TASK_ID: &str = "task-unfinished";

#[cfg(unix)]
#[test_case(false, PaneState::Working; "reconciling")]
#[test_case(true, PaneState::Blocked(Some(BlockKind::Permission)); "permission_during_reconciliation")]
fn pane_status_network_reconciliation(permission: bool, expected: PaneState) {
    let (_directory, store, _manager) = sandbox_manager_fixture();
    let mut app = test_app();
    let (_sender, receiver) = flume::bounded(1);
    app.sandbox_live.network_reply =
        Some((store.load().unwrap().saved().revision().clone(), receiver));
    if permission {
        app.permission_prompt.open(
            PREVIEW_PERMISSION_ID.into(),
            ToolKey::Wildcard,
            Vec::new(),
            None,
        );
    }
    assert_eq!(
        app.pane_status().state,
        expected,
        "{PROGRAM_STATUS_DECISION}"
    );
}

fn tool_text(id: &str) -> String {
    format!("output of {id}")
}

const MERGE_FIRST_MSG: &str = "the first checkpoint has nothing to compare against and must merge";

const MERGE_SKIP_MSG: &str = "an unchanged history must not walk the graph again";

const MERGE_PUSH_MSG: &str = "a message the producer appended must bring the merge back";

const MERGE_REINSTALL_MSG: &str = "installing a different history must bring the merge back";

/// The event loop checkpoints every frame, so the merge behind it has to cost
/// nothing while both sides hold still. It used to allocate a set of every
/// message id, deep-clone the message vector and deep-compare it ten times a
/// second, which is what made an idle session burn a quarter of a core.
#[test]
fn an_unchanged_history_skips_the_merge() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let mut history = attach_live_history(&mut app, vec![Message::user("go".into())]);
    let snapshot = app.shared_history.as_ref().unwrap().load_full();
    assert!(app.history_moved(&snapshot), "{MERGE_FIRST_MSG}");

    app.checkpoint();
    let snapshot = app.shared_history.as_ref().unwrap().load_full();
    assert!(!app.history_moved(&snapshot), "{MERGE_SKIP_MSG}");

    history.push(tool_use_msg("t1"));
    let snapshot = app.shared_history.as_ref().unwrap().load_full();
    assert!(app.history_moved(&snapshot), "{MERGE_PUSH_MSG}");
}

const MERGE_MESSAGES_ONLY_MSG: &str =
    "only the session's own messages moving may bring the merge back";

const MERGE_USAGE_MODEL: &str = "usage-model";

/// Every tool call lands an output and every response a usage record, and
/// neither changes what the merge reads. Keyed on the content revision, each
/// one used to walk the whole transcript again.
#[test_case(|session| session.insert_tool_output("t1".into(), ToolOutput::Plain(tool_text("t1").into())), false ; "a_tool_output")]
#[test_case(|session| session.add_model_usage(MERGE_USAGE_MODEL, LedgerPurpose::Chat, StoredTokenUsage::default()), false ; "a_usage_record")]
#[test_case(|session| session.truncate_messages(1), true ; "a_truncation")]
fn only_the_sessions_messages_bring_the_merge_back(mutate: fn(&mut AppSession), moves: bool) {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let _history = attach_live_history(
        &mut app,
        vec![
            Message::user("go".into()),
            tool_use_msg("t1"),
            tool_result_msg("t1", &tool_text("t1")),
        ],
    );
    app.checkpoint();

    mutate(app.state.session_mut());

    let snapshot = app.shared_history.as_ref().unwrap().load_full();
    assert_eq!(
        app.history_moved(&snapshot),
        moves,
        "{MERGE_MESSAGES_ONLY_MSG}"
    );
}

const APPENDED_REPLY: &str = "the appended reply";

const APPEND_FAST_PATH_MSG: &str = "a producer that only appended must take the fast path";

const APPEND_ORACLE_MSG: &str = "the fast path must store exactly what the full merge would";

const APPEND_BOUND_MSG: &str = "a row the fast path appended must still learn its source";

/// The fast path appends without walking the graph, so the full merge is its
/// oracle, and the rows it adds must still be bound to their items.
#[test]
fn an_appended_history_stores_what_the_full_merge_would() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let mut history = attach_live_history(&mut app, vec![Message::user("go".into())]);
    app.main_chat().push_user_message("go");
    app.checkpoint();
    let before = app.state.session.messages().to_vec();

    history.push(tool_use_msg("t1"));
    history.push(tool_result_msg("t1", &tool_text("t1")));
    history.push(assistant_message(APPENDED_REPLY));
    app.main_chat().push(DisplayMessage::new(
        DisplayRole::Assistant,
        APPENDED_REPLY.into(),
    ));
    let snapshot = app.shared_history.as_ref().unwrap().load_full();
    assert_eq!(
        app.appended_since_merge(&snapshot),
        Some(before.len()),
        "{APPEND_FAST_PATH_MSG}"
    );

    app.checkpoint();

    let mut expected = before;
    merge_history_items(&mut expected, &snapshot.archived, &snapshot.messages).unwrap();
    assert_eq!(
        app.state.session.messages(),
        expected.as_slice(),
        "{APPEND_ORACLE_MSG}"
    );
    let reply = snapshot.messages.last().unwrap().id;
    assert_eq!(
        app.main_chat().message_at(1).unwrap().source,
        Some(DisplaySource::AssistantText(reply)),
        "{APPEND_BOUND_MSG}"
    );
}

/// Pointer identity cannot notice a whole history being swapped underneath the
/// app, so every install has to drop the memo by hand.
#[test]
fn reinstalling_a_history_brings_the_merge_back() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let _history = attach_live_history(&mut app, vec![Message::user("go".into())]);
    app.checkpoint();

    let _replacement = attach_live_history(&mut app, vec![Message::user("again".into())]);
    app.forget_merged_history();
    let snapshot = app.shared_history.as_ref().unwrap().load_full();
    assert!(app.history_moved(&snapshot), "{MERGE_REINSTALL_MSG}");
}

#[test]
fn restored_unfinished_batch_checkpoint_keeps_pending_unrevert_until_real_work() {
    let (_tmp, _dir, _writer, mut app) = tempdir_app();
    let items = crate::history_items(&[
        Message::user("go".into()),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::tool_use("t1", "read", serde_json::json!({})),
                ContentBlock::tool_use("t2", "read", serde_json::json!({})),
            ],
            ..Default::default()
        },
    ]);
    let first_call = items[1].id;
    let unfinished_head = items.last().unwrap().id;
    app.state.session_mut().replace_messages(items);
    let forked = app
        .fork_at(DisplaySource::ToolCall {
            id: first_call,
            result_id: None,
        })
        .unwrap();
    assert_eq!(forked.session.messages().len(), 3);
    assert!(caudra_agent::History::restored(forked.session.messages().to_vec()).is_ok());

    app.revert_to(first_call, RestoreMode::Conversation);
    app.restored_actions();
    assert!(app.state.session.meta.pending_revert.is_some());
    assert_eq!(
        crate::session_history_head(&app.state.session),
        Some(unfinished_head)
    );

    let mirror: caudra_agent::SharedHistory =
        Arc::new(ArcSwap::from_pointee(HistorySnapshot::default()));
    let mut history =
        caudra_agent::History::restored(crate::active_session_history(&app.state.session).unwrap())
            .unwrap()
            .with_mirror(Arc::clone(&mirror));
    app.shared_history = Some(mirror);

    app.checkpoint();

    assert!(app.state.session.meta.pending_revert.is_some());
    assert_ne!(
        crate::session_history_head(&app.state.session),
        Some(unfinished_head)
    );

    history.push(Message::user("actual work".into()));
    app.checkpoint();
    assert!(app.state.session.meta.pending_revert.is_none());
}

/// A staged head move is durable without deleting the inactive tail.
#[test]
fn checkpoint_after_rewind_persists_head_and_inactive_tail() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let _live = attach_live_history(
        &mut app,
        vec![
            Message::user("first prompt".into()),
            Message::user("second prompt".into()),
        ],
    );
    app.checkpoint();

    let entry = RewindEntry {
        turn_index: 1,
        prompt_preview: "2: second".into(),
    };
    app.rewind_to(entry);
    app.restored_actions();
    assert!(app.shared_history.is_none(), "mirror handle is dropped");
    app.checkpoint();

    let id = app.state.session.id;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, &dir).unwrap();
    assert_eq!(loaded.messages().len(), 2);
    assert_eq!(crate::active_session_history(&loaded).unwrap().len(), 1);
    assert!(loaded.meta.pending_revert.is_some());
}

#[test]
fn branched_checkpoint_and_restart_retain_the_abandoned_tail() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let _live = attach_live_history(
        &mut app,
        vec![
            Message::user("first prompt".into()),
            Message::user("abandoned prompt".into()),
        ],
    );
    app.checkpoint();
    let abandoned_id = app.state.session.messages()[1].id;
    app.rewind_to(RewindEntry {
        turn_index: 1,
        prompt_preview: "2: abandoned".into(),
    });
    app.restored_actions();

    let mut branch = crate::active_session_history(&app.state.session).unwrap();
    let parent_id = branch.last().map(|item| item.id);
    branch.extend(expand_message(
        &Message::user("replacement prompt".into()),
        parent_id,
    ));
    let branch_head = branch.last().unwrap().id;
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(
        caudra_agent::HistorySnapshot::new(branch),
    )));
    app.checkpoint();

    assert_eq!(app.state.session.meta.pending_revert, None);
    assert_eq!(app.state.session.meta.history_head, Some(branch_head));
    let id = app.state.session.id;
    drain_writer(app, writer);

    let loaded = AppSession::load(id, &dir).unwrap();
    assert_eq!(loaded.messages().len(), 3);
    assert!(loaded.messages().iter().any(|item| item.id == abandoned_id));
    assert_eq!(crate::session_history_head(&loaded), Some(branch_head));
    assert_eq!(crate::active_session_history(&loaded).unwrap().len(), 2);
    assert_eq!(loaded.meta.pending_revert, None);
}

#[test]
fn reset_session_never_writes_the_old_conversation_under_the_new_id() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let _live = attach_live_history(&mut app, vec![Message::user("old talk".into())]);
    app.checkpoint();
    let old_id = app.state.session.id;

    app.reset_session();
    app.checkpoint();
    let new_id = app.state.session.id;
    assert_ne!(new_id, old_id);

    drain_writer(app, writer);
    assert_eq!(AppSession::load(old_id, &dir).unwrap().messages().len(), 1);
    assert!(
        AppSession::load(new_id, &dir).is_err(),
        "an empty session has no content to persist",
    );
}

/// Two traps in one switch. `install_local_history` has to drop the mirror
/// handle, or the old agent's messages land under the freshly loaded id. And
/// `revision` is `#[serde(skip)]`, so the loaded session starts back at zero and
/// can collide with the revision already sent for the one it replaced, which
/// only keying `last_sent` by id survives.
#[test]
fn load_session_persists_the_new_session_and_leaks_no_history_into_it() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let mut stored = AppSession::new("test-model", &app.state.session.cwd);
    crate::push_history_message(&mut stored, Message::user(STORED_SESSION_TEXT.into()));
    stored.save(&dir).unwrap();

    let _live = attach_live_history(&mut app, vec![Message::user(LIVE_AGENT_TEXT.into())]);
    app.input_box.set_input(UNSENT_DRAFT.into());
    app.checkpoint();
    let (live_id, sent_revision) = (app.state.session.id, app.state.session.revision());

    app.load_session(stored.id);
    assert_eq!(app.state.session.id, stored.id);
    // Walk the loaded session up to the revision already sent for the live one,
    // so the checkpoint below lands on the exact collision.
    let session = app.state.session_mut();
    while session.revision() + 1 < sent_revision {
        session.set_title(format!("{BUMP_TITLE}{}", session.revision()));
    }
    app.input_box.set_input(SWITCHED_DRAFT.into());
    app.checkpoint();
    assert_eq!(
        app.state.session.revision(),
        sent_revision,
        "both sessions must sit at the same revision for this to test anything"
    );

    drain_writer(app, writer);
    let loaded = AppSession::load(stored.id, &dir).unwrap();
    assert_eq!(loaded.meta.input_draft.as_deref(), Some(SWITCHED_DRAFT));
    assert_eq!(loaded.messages().len(), 1);
    assert!(matches!(
        &loaded.messages()[0].kind,
        HistoryItemKind::User { text, .. } if text == STORED_SESSION_TEXT
    ));
    let previous = AppSession::load(live_id, &dir).unwrap();
    assert!(matches!(
        &previous.messages()[0].kind,
        HistoryItemKind::User { text, .. } if text == LIVE_AGENT_TEXT
    ));
}

const ELSEWHERE_TITLE: &str = "carried on in an Orca pane";

const RESUMED_TITLE: &str = "saved after resuming here";

/// `ctrl-x n` releases a session another Caudra may then carry on. Resuming it
/// here, as the picker does, must save on top of that instead of failing every
/// write with "modified concurrently".
#[test]
fn resuming_after_new_session_saves_what_another_process_advanced() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let _live = attach_live_history(&mut app, vec![Message::user(LIVE_AGENT_TEXT.into())]);
    app.checkpoint();
    let id = app.state.session.id;
    assert!(!app.reset_session().is_empty());
    let mut elsewhere = AppSession::load(id, &dir).unwrap();
    elsewhere.set_title(ELSEWHERE_TITLE.into());
    elsewhere.save(&dir).unwrap();

    let (resumed, cursor) = crate::open_app_session_with_cursor(id, &dir).unwrap();
    writer.adopt_cursor(cursor);
    let model = app.state.model.clone();
    app.apply_loaded_session(resumed, &model).unwrap();
    app.state.session_mut().set_title(RESUMED_TITLE.into());

    writer.save_sync(Arc::clone(&app.state.session)).unwrap();
    assert_eq!(AppSession::load(id, &dir).unwrap().title, RESUMED_TITLE);
}

#[test]
fn idle_checkpoint_changes_nothing() {
    let mut app = test_app();
    crate::push_history_message(app.state.session_mut(), Message::user("hello".into()));
    app.checkpoint();
    let (revision, updated_at) = (app.state.session.revision(), app.state.session.updated_at);

    app.checkpoint();
    app.checkpoint();

    assert_eq!(app.state.session.revision(), revision);
    assert_eq!(app.state.session.updated_at, updated_at);
}

/// Issue #675: a crash between a keystroke and submit threw the draft away,
/// because nothing was written until the turn ended. The first key lands within
/// a frame now, and the keys behind it ride along on a later write rather than
/// each costing an `fsync`.
#[test]
fn first_draft_keystroke_lands_and_the_rest_coalesce() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let first = type_draft_leaving_last_key_waiting(&mut app);
    assert_eq!(
        app.last_sent.as_ref(),
        Some(&first),
        "a keystroke on its own waits instead of costing a write",
    );

    app.checkpoint_with(Duration::ZERO);
    assert_ne!(
        app.last_sent.as_ref(),
        Some(&first),
        "and lands once the delay is up"
    );

    let id = app.state.session.id;
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    assert_eq!(saved.meta.input_draft.as_deref(), Some(TYPED_DRAFT));
    assert!(saved.messages().is_empty());
}

#[test]
fn a_content_change_writes_the_waiting_draft_with_it() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    type_draft_leaving_last_key_waiting(&mut app);

    crate::push_history_message(
        app.state.session_mut(),
        Message::user(LIVE_AGENT_TEXT.into()),
    );
    app.checkpoint_with(SOFT_DELAY_HELD);

    let id = app.state.session.id;
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    assert_eq!(saved.messages().len(), 1, "content never waits");
    assert_eq!(saved.meta.input_draft.as_deref(), Some(TYPED_DRAFT));
}

#[test]
fn shutdown_writes_a_draft_that_is_still_waiting() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    type_draft_leaving_last_key_waiting(&mut app);

    app.checkpoint_now();

    let id = app.state.session.id;
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    assert_eq!(saved.meta.input_draft.as_deref(), Some(TYPED_DRAFT));
}

/// Submitting empties the draft a frame before the agent mirrors the prompt
/// back. Delete the session in that gap and the user loses the one they were
/// just starting.
#[test]
fn submitting_the_draft_keeps_the_session_on_disk() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    type_draft_leaving_last_key_waiting(&mut app);
    let id = app.state.session.id;

    app.update(Msg::Key(key(KeyCode::Enter)));
    app.checkpoint();
    assert!(!app.has_content(), "the submit window is what this covers");

    drain_writer(app, writer);
    assert!(AppSession::load(id, &dir).is_ok());
}

/// The draft put the session on disk, and deleting it leaves nothing worth
/// keeping. Without the delete the file survives with the abandoned draft in
/// it, and the picker offers an empty session to resume.
#[test]
fn deleting_the_draft_takes_the_session_off_disk() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    type_draft_leaving_last_key_waiting(&mut app);
    let id = app.state.session.id;

    for _ in TYPED_DRAFT.chars() {
        app.update(Msg::Key(key(KeyCode::Backspace)));
    }
    app.checkpoint();
    assert!(app.last_sent.is_none(), "nothing is on disk to stamp");

    drain_writer(app, writer);
    assert!(AppSession::load(id, &dir).is_err());
}

/// The second result goes through the append cursor the first one opened, so a
/// stale cursor would quietly drop or duplicate it.
#[test]
fn two_tool_results_checkpointed_separately_both_reach_disk() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    crate::push_history_message(app.state.session_mut(), Message::user("prompt".into()));
    app.status = Status::Streaming;
    app.run_id = 1;

    for tool_id in TOOL_IDS {
        app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            id: tool_id.into(),
            tool: "bash".into(),
            output: ToolOutput::Plain(tool_text(tool_id).into()),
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
        app.checkpoint();
    }

    let id = app.state.session.id;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, &dir).unwrap();
    for tool_id in TOOL_IDS {
        match loaded.tool_outputs().get(tool_id).map(Arc::as_ref) {
            Some(ToolOutput::Plain(out)) => assert_eq!(out.text, tool_text(tool_id)),
            other => panic!("missing plain output for {tool_id}: {other:?}"),
        }
    }
}

/// The `Done` path clears `chat_index` right after pruning it, so nothing can
/// rebuild the tabs later. Only the `sync_subagents` call inside
/// `retain_resolved_subagents` carries the survivors over.
#[test]
fn turn_end_keeps_only_the_subagents_that_finished() {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    for (task_id, name) in [
        (FINISHED_TASK_ID, "finished child"),
        (UNFINISHED_TASK_ID, "open child"),
    ] {
        app.update(subagent_msg(
            AgentEvent::TextDelta { text: "x".into() },
            task_id,
            Some(name),
        ));
    }
    finish_subagent(&mut app, FINISHED_TASK_ID, false);
    assert_eq!(app.state.session.subagents().len(), 2);

    app.update(done_event());
    assert!(app.chat_index.is_empty());
    app.checkpoint();

    let ids: Vec<_> = app
        .state
        .session
        .subagents()
        .iter()
        .map(|sa| sa.tool_use_id.as_str())
        .collect();
    assert_eq!(ids, [FINISHED_TASK_ID]);
}

#[test]
fn clicking_a_popup_row_completes_the_mention_it_shows() {
    let dir = TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join("target.rs"), "body\n").expect("a file");
    let mut app = test_app();

    mention_popup_at(&mut app, dir.path(), "see @targ");
    let (row, column) = screen_hit(&mut app, "target.rs");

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

    assert_eq!(app.input_box.buffer.display_text(), "see @target.rs");
    assert!(!app.mention_popup.is_open(), "{MENTION_POPUP_LINGERED}");
}

#[test]
fn clicking_a_mention_in_the_transcript_opens_the_workbench() {
    let mut app = test_app();
    let (_dir, row, column) = transcript_mention(&mut app);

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

    assert!(app.workbench.is_open(), "{MENTION_NOT_OPENED}");
    assert!(
        rendered(&mut app).contains(MENTIONED_FILE),
        "{MENTION_NOT_OPENED}"
    );
}

/// Clicking away moves the caret out of the query, and the popup has no
/// business outliving it.
#[test]
fn clicking_the_composer_closes_the_mention_popup() {
    let dir = TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join("target.rs"), "body\n").expect("a file");
    let mut app = test_app();

    mention_popup_at(&mut app, dir.path(), "see @targ");
    let (row, column) = screen_hit(&mut app, "see @targ");

    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));

    assert!(!app.mention_popup.is_open(), "{MENTION_POPUP_LINGERED}");
}

/// A remote workspace has no log this process can walk, so the request goes to
/// the workbench, which owns the only client that can page one.
#[test]
fn a_remote_session_asks_the_workbench_for_its_log_rather_than_reading_locally() {
    let mut app = test_app();
    app.workspace_session = Some(remote_workspace_session());

    app.update(Msg::Key(key(KeyCode::Char('#'))));

    assert!(
        matches!(app.commit_reload, CommitReload::Workbench),
        "{COMMIT_READ_LOCALLY}"
    );
}

#[test]
fn a_pasted_image_saves_in_the_draft_as_a_reference() {
    let (_tmp, dir, writer, mut app) = tempdir_app();
    let _image = paste_image(&mut app);
    app.checkpoint_now();

    let id = app.state.session.id;
    drain_writer(app, writer);
    let saved = AppSession::load(id, &dir).unwrap();
    assert!(
        all_references(&saved.meta.input_draft_images),
        "{PASTED_IMAGE_INLINE}"
    );
}

#[test]
fn stash_list_restores_the_chosen_entry_and_drops_it() {
    let (_tmp, mut app) = stash_app();
    for text in ["older", "newer"] {
        app.update(Msg::Paste(text.into()));
        app.execute_command(cmd("/stash"), 0);
    }
    app.execute_command(cmd("/stash list"), 0);
    assert!(app.stash_picker.is_open());

    app.update(Msg::Key(key(KeyCode::Down)));
    app.update(Msg::Key(key(KeyCode::Enter)));

    assert!(!app.stash_picker.is_open());
    assert_eq!(app.input_box.buffer.value(), "older");
    assert_eq!(stash_entries(&app)[0].text, "newer");
}

const WHEEL_MISROUTED: &str =
    "the wheel must reach the open workbench, not the transcript behind it";

const SIDEBAR_CHORD_LOST: &str =
    "an open workbench must take Ctrl+X b for its sidebar ahead of the transcript";

/// Both spend `b` under the leader, and the workbench answers first, so the
/// transcript hidden behind it stays where it was.
#[test]
fn the_sidebar_chord_reaches_an_open_workbench_before_the_transcript() {
    let mut app = open_workbench();
    app.active_chat().scroll_to_top();

    press_chord(
        &mut app,
        Bind::from_workbench(workbench_keys::TOGGLE_SIDEBAR),
    );

    assert!(
        app.workbench.layout().sidebar_collapsed,
        "{SIDEBAR_CHORD_LOST}"
    );
    assert!(!app.chats[0].auto_scroll(), "{SIDEBAR_CHORD_LOST}");
}

/// The wheel is aggregated into `Msg::Scroll` before `handle_mouse` runs, so
/// the workbench needs its own branch there. Without it the transcript scrolled
/// under an open workbench and none of its panes moved.
#[test]
fn the_wheel_reaches_an_open_workbench_rather_than_the_transcript() {
    let mut app = open_workbench();
    set_zone(&mut app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));
    app.active_chat().enable_auto_scroll();

    app.update(Msg::Scroll {
        column: 10,
        row: 10,
        delta: 3,
    });

    assert!(app.chats[0].auto_scroll(), "{WHEEL_MISROUTED}");
}
