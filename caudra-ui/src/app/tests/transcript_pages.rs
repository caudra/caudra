use std::ops::Range;

use caudra_agent::session::SessionSnapshot;
use caudra_agent::{AgentEvent, Envelope};
use caudra_providers::transcript_pages::{TAIL_MAX_UNITS, TRANSCRIPT_PAGE_MESSAGES};
use caudra_providers::{ContentBlock, HistoryItem, Message, Role};

use super::{
    App, Msg, SONNET_SPEC, agent_msg, app_with_subagent_id, assistant_message, observed,
    rendered_visible_text, subagent_closed, subagent_msg, test_app, tool_result_msg, tool_use_msg,
};
use crate::chat::{COMPACTION_BORDER_TEXT, Chat};

const MAIN_CHAT: usize = 0;

const TURNS_BEFORE_SUMMARY: usize = 80;

const TURNS_AFTER_SUMMARY: usize = 80;

const LAST_TURN: usize = TURNS_BEFORE_SUMMARY + TURNS_AFTER_SUMMARY - 1;

const SUMMARY: &str = "## Objective";

const LIVE_REPLY: &str = "a reply that arrived after the restore";

/// More pages than the session has, so a loop that never ends fails instead.
const PAGE_LIMIT: usize = 16;

const WHOLE_TRANSCRIPT_BUILT: &str = "a long session must open on its tail, not on every row";

const TAIL_MISSING: &str = "the restored chat must end on the session's last reply";

const SEAM_UNREACHED: &str =
    "scrolling up must reach the first prompt across the compaction border";

const BORDER_MISSING: &str =
    "the compaction border must separate the summary from what it replaced";

const ANCHOR_MOVED: &str =
    "the row the reader was on must stay put when the page above it is built";

const LIVE_REPLY_LOST: &str = "an event after the restore must land after the restored rows";

const TASK_ID: &str = "toolu_paged";

const TASK_TURNS: usize = 3;

const TASK_ROWS_BUILT_EARLY: &str = "a restored task must build its rows only once it is drawn";

const TASK_ROWS_MISSING: &str = "a restored task must show its transcript once it is drawn";

const RELOAD_STALE: &str = "a reload after a cut must reopen the transcript on its tail";

const CUT_TURNS: usize = 5;

const CUT_KEPT: &str = "a reload after a cut must drop every row the cut removed";

/// Past the furthest a tail reaches back for its turn's prompt.
const TOOL_ONLY_UNITS: usize = TAIL_MAX_UNITS + 1;

const CALL_PREFIX: &str = "call_";

const REPLY_BUILT_EARLY: &str = "the reply must sit before the tail for this test to mean anything";

const REPLY_UNREACHED: &str = "copying the reply must find it before a tail of tool calls";

fn prompt(turn: usize) -> String {
    format!("turn {turn} asks")
}

fn reply(turn: usize) -> String {
    format!("turn {turn} answers")
}

fn turns(range: Range<usize>) -> Vec<Message> {
    range
        .flat_map(|turn| [Message::user(prompt(turn)), assistant_message(&reply(turn))])
        .collect()
}

/// A session whose first turns a summary replaced, restored into the main chat.
fn restored_compacted_session() -> App {
    let mut app = test_app();
    replace_history(&mut app, compacted_history(LAST_TURN));
    app.restore_display();
    app
}

fn replace_history(app: &mut App, items: Vec<HistoryItem>) {
    let head = items.last().map(|item| item.id);
    let session = app.state.session_mut();
    session.replace_messages(items);
    session.meta.history_head = head;
}

/// The turns up to `last`, the first of them replaced by a summary.
fn compacted_history(last: usize) -> Vec<HistoryItem> {
    let mut items = crate::history_items(&turns(0..TURNS_BEFORE_SUMMARY));
    let superseded = items.last().unwrap().id;
    let mut after = vec![
        Message::synthetic(caudra_agent::COMPACTION_ANCHOR.into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: SUMMARY.into(),
            }],
            is_compaction_summary: true,
            ..Default::default()
        },
    ];
    after.extend(turns(TURNS_BEFORE_SUMMARY..last + 1));
    let mut compacted = crate::history_items(&after);
    compacted[0].supersedes = Some(superseded);
    items.extend(compacted);
    items
}

fn texts(app: &App) -> Vec<String> {
    chat_texts(&app.chats[MAIN_CHAT])
}

fn chat_texts(chat: &Chat) -> Vec<String> {
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .map(|message| message.text.clone())
        .collect()
}

/// Scrolls the main chat to its top and lets the app build what it wants
/// there, as a reader holding the scroll key would.
fn scroll_to_top(app: &mut App) {
    app.main_chat().scroll_to_top();
    rendered_visible_text(app);
    let _ = app.tick();
}

fn scroll_to_first_row(app: &mut App) {
    for _ in 0..PAGE_LIMIT {
        if !app.chats[MAIN_CHAT].has_unbuilt_rows() {
            return;
        }
        scroll_to_top(app);
    }
}

fn screen_row(screen: &str, text: &str) -> Option<usize> {
    screen.lines().position(|line| line.contains(text))
}

#[test]
fn a_long_compacted_session_restores_only_its_tail() {
    let app = restored_compacted_session();

    let texts = texts(&app);
    assert!(
        app.chats[MAIN_CHAT].has_unbuilt_rows(),
        "{WHOLE_TRANSCRIPT_BUILT}"
    );
    assert!(
        texts.len() <= 2 * TRANSCRIPT_PAGE_MESSAGES,
        "{WHOLE_TRANSCRIPT_BUILT}: {} rows",
        texts.len()
    );
    assert!(!texts.contains(&prompt(0)), "{WHOLE_TRANSCRIPT_BUILT}");
    assert_eq!(texts.last(), Some(&reply(LAST_TURN)), "{TAIL_MISSING}");
}

#[test]
fn scrolling_up_reaches_the_first_prompt_across_the_compaction_border() {
    let mut app = restored_compacted_session();

    scroll_to_first_row(&mut app);

    assert!(!app.chats[MAIN_CHAT].has_unbuilt_rows(), "{SEAM_UNREACHED}");
    let texts = texts(&app);
    assert_eq!(texts.first(), Some(&prompt(0)), "{SEAM_UNREACHED}");
    assert_eq!(texts.last(), Some(&reply(LAST_TURN)), "{TAIL_MISSING}");
    let border = texts
        .iter()
        .position(|text| text == COMPACTION_BORDER_TEXT)
        .expect(BORDER_MISSING);
    assert_eq!(
        texts[border - 1],
        reply(TURNS_BEFORE_SUMMARY - 1),
        "{BORDER_MISSING}"
    );
    assert_eq!(texts[border + 1], SUMMARY, "{BORDER_MISSING}");
    let prompts = texts.iter().filter(|text| text.ends_with(" asks")).count();
    assert_eq!(prompts, LAST_TURN + 1, "{SEAM_UNREACHED}");
}

#[test]
fn building_the_page_above_keeps_the_reader_on_the_same_row() {
    let mut app = restored_compacted_session();
    app.main_chat().scroll_to_top();
    let before = rendered_visible_text(&mut app);
    let top = texts(&app).remove(0);
    let held = app.chats[MAIN_CHAT].message_count();

    let _ = app.tick();
    let after = rendered_visible_text(&mut app);

    assert!(
        app.chats[MAIN_CHAT].message_count() > held,
        "{ANCHOR_MOVED}"
    );
    assert_eq!(
        screen_row(&after, &top),
        screen_row(&before, &top),
        "{ANCHOR_MOVED}\nbefore:\n{before}\nafter:\n{after}"
    );
    assert!(screen_row(&after, &top).is_some(), "{ANCHOR_MOVED}");
}

#[test]
fn an_event_after_the_restore_lands_after_every_restored_row() {
    let mut app = restored_compacted_session();

    app.update(agent_msg(AgentEvent::TextDelta {
        text: LIVE_REPLY.into(),
    }));
    app.main_chat().flush();
    scroll_to_first_row(&mut app);

    let texts = texts(&app);
    assert_eq!(texts.first(), Some(&prompt(0)), "{SEAM_UNREACHED}");
    assert_eq!(
        texts.last().map(String::as_str),
        Some(LIVE_REPLY),
        "{LIVE_REPLY_LOST}"
    );
}

/// An app restored with a finished task, and the task's chat.
fn restored_task() -> (App, usize) {
    let mut app = app_with_subagent_id(TASK_ID);
    let closed = Envelope {
        event: AgentEvent::SubagentHistory {
            task_id: TASK_ID.into(),
            parent_tool_use_id: TASK_ID.into(),
            root_tool_use_id: TASK_ID.into(),
            name: "task".into(),
            model: SONNET_SPEC.into(),
            messages: turns(0..TASK_TURNS),
            spec: None,
        },
        ..subagent_closed(TASK_ID)
    };
    observed(&mut app, Msg::Agent(Box::new(closed)));
    app.reset_ui_chrome();
    app.restore_display();
    let task = task_chat(&app);
    (app, task)
}

fn task_chat(app: &App) -> usize {
    app.chats
        .iter()
        .position(|chat| chat.task_id().is_some_and(|id| &**id == TASK_ID))
        .unwrap()
}

#[test]
fn a_restored_task_builds_its_rows_once_it_is_drawn() {
    let (mut app, task) = restored_task();
    assert!(app.chats[task].tail_pending(), "{TASK_ROWS_BUILT_EARLY}");

    app.focus_task(TASK_ID).unwrap();
    rendered_visible_text(&mut app);

    assert!(!app.chats[task].tail_pending(), "{TASK_ROWS_MISSING}");
    let texts = chat_texts(&app.chats[task]);
    for turn in 0..TASK_TURNS {
        assert!(
            texts.contains(&reply(turn)),
            "{TASK_ROWS_MISSING}: {texts:?}"
        );
    }
}

#[test]
fn a_reload_after_a_cut_reopens_the_transcript_on_its_tail() {
    let mut app = restored_compacted_session();
    scroll_to_first_row(&mut app);
    let restored = texts(&app);

    app.reload_after_cut(&SessionSnapshot::default());

    assert!(app.chats[MAIN_CHAT].has_unbuilt_rows(), "{RELOAD_STALE}");
    assert_eq!(
        texts(&app).last(),
        Some(&reply(LAST_TURN)),
        "{RELOAD_STALE}"
    );
    scroll_to_first_row(&mut app);
    assert_eq!(texts(&app), restored, "{RELOAD_STALE}");
}

#[test]
fn a_reload_after_a_cut_drops_what_the_cut_removed_from_partly_built_pages() {
    let mut app = restored_compacted_session();
    scroll_to_top(&mut app);
    assert!(
        app.chats[MAIN_CHAT].has_unbuilt_rows(),
        "{WHOLE_TRANSCRIPT_BUILT}"
    );
    let kept = LAST_TURN - CUT_TURNS;
    replace_history(&mut app, compacted_history(kept));

    app.reload_after_cut(&SessionSnapshot::default());

    assert!(app.chats[MAIN_CHAT].has_unbuilt_rows(), "{RELOAD_STALE}");
    assert_eq!(texts(&app).last(), Some(&reply(kept)), "{RELOAD_STALE}");
    scroll_to_first_row(&mut app);
    let texts = texts(&app);
    assert_eq!(texts.first(), Some(&prompt(0)), "{SEAM_UNREACHED}");
    assert!(!texts.contains(&prompt(LAST_TURN)), "{CUT_KEPT}");
    let prompts = texts.iter().filter(|text| text.ends_with(" asks")).count();
    assert_eq!(prompts, kept + 1, "{CUT_KEPT}");
}

#[test]
fn a_resumed_task_draws_what_arrived_before_its_first_frame_after_its_history() {
    let (mut app, _) = restored_task();

    app.update(subagent_msg(
        AgentEvent::TextDelta {
            text: LIVE_REPLY.into(),
        },
        TASK_ID,
        None,
    ));
    let task = task_chat(&app);
    app.chats[task].flush();
    app.focus_task(TASK_ID).unwrap();
    rendered_visible_text(&mut app);

    let texts = chat_texts(&app.chats[task]);
    assert_eq!(texts.first(), Some(&prompt(0)), "{TASK_ROWS_MISSING}");
    assert_eq!(
        texts.last().map(String::as_str),
        Some(LIVE_REPLY),
        "{LIVE_REPLY_LOST}: {texts:?}"
    );
}

#[test]
fn the_newest_reply_before_a_tail_of_tool_calls_is_still_copied() {
    let mut app = test_app();
    let mut messages = turns(0..1);
    for call in 0..TOOL_ONLY_UNITS {
        let id = format!("{CALL_PREFIX}{call}");
        messages.push(tool_use_msg(&id));
        messages.push(tool_result_msg(&id, &id));
    }
    replace_history(&mut app, crate::history_items(&messages));

    app.restore_display();

    let chat = &app.chats[MAIN_CHAT];
    assert!(!chat_texts(chat).contains(&reply(0)), "{REPLY_BUILT_EARLY}");
    assert_eq!(
        chat.last_reply_source(),
        Some(reply(0)),
        "{REPLY_UNREACHED}"
    );
}
