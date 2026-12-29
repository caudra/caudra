//! What a history picker previews of a session: the first and the last prompt
//! its person typed, the first line of the agent's latest reply, and its
//! model. Items are scanned from either end, and a payload is decompressed
//! whole only once its head shows the kind sought.

use std::io::Read;

use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::history_search::strip_reminders;
use crate::id::SessionId;
use crate::sessions::{
    DEFAULT_TITLE, SessionDatabase, SessionError, decompress_payload, derived_title,
    deserialize_json, payload_decoder, split_fork_title,
};

/// The longest prompt preview, in characters.
const PROMPT_PREVIEW_CHARS: usize = 280;
/// Enough of a payload to reach its kind tag, which only its ids precede.
const KIND_PROBE_BYTES: u64 = 512;
const KIND_TAG: &[u8] = br#""type":""#;
const USER_KIND: &str = "user";
const ASSISTANT_KIND: &str = "assistant_text";
const COMPLETE_STATE: &str = "complete";
const STATE_FIELD: &str = "state";
const COMPACTION_FIELD: &str = "is_compaction_summary";
/// What a reply's first line may start with that only formats it.
const LINE_MARKS: &[char] = &['#', '>'];
const TURN_ORIGIN: &str = "turn";
const TYPE_FIELD: &str = "type";
const ORIGIN_FIELD: &str = "origin";
const TEXT_FIELD: &str = "text";
const DISPLAY_TEXT_FIELD: &str = "display_text";
const PAYLOAD_FIELD: &str = "main_history_items.payload";
const MODEL_QUERY: &str = "SELECT model FROM sessions WHERE id = ?1";
const FIRST_ITEMS: &str =
    "SELECT payload FROM main_history_items WHERE session_id = ?1 ORDER BY ordinal ASC";
const LAST_ITEMS: &str =
    "SELECT payload FROM main_history_items WHERE session_id = ?1 ORDER BY ordinal DESC";
#[cfg(debug_assertions)]
const SPOIL_HISTORY: &str = "UPDATE main_history_items SET payload = X'00' WHERE session_id = ?1";
#[cfg(debug_assertions)]
const SPOIL_HISTORY_INDEX: &str =
    "UPDATE history_search_docs SET ordinal = -1 WHERE session_id = ?1";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionPreview {
    pub model: Option<String>,
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    /// The first line of the agent's latest complete reply.
    pub last_reply: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SessionName {
    Title(String),
    Prompt(String),
    #[default]
    Untitled,
}

impl SessionName {
    pub fn title(title: Option<String>) -> Self {
        title
            .filter(|title| !title.trim().is_empty() && title != DEFAULT_TITLE)
            .map_or(Self::Untitled, Self::Title)
    }
}

impl SessionDatabase {
    /// A session's model, its first and last typed prompt, and the first
    /// line of its latest reply, trimmed, cut to [`PROMPT_PREVIEW_CHARS`],
    /// and without images, mentions, or the reminders Caudra adds.
    pub fn session_preview(&self, id: SessionId) -> Result<SessionPreview, SessionError> {
        let session = id.as_bytes().as_slice();
        let model = self
            .connection()
            .query_row(MODEL_QUERY, params![session], |row| row.get::<_, String>(0))
            .optional()?
            .filter(|model| !model.is_empty());
        let first_prompt = self.newest(session, FIRST_ITEMS, USER_KIND, prompt_text)?;
        let (last_prompt, last_reply) = match first_prompt {
            Some(_) => (
                self.newest(session, LAST_ITEMS, USER_KIND, prompt_text)?,
                self.newest(session, LAST_ITEMS, ASSISTANT_KIND, reply_line)?,
            ),
            None => (None, None),
        };
        Ok(SessionPreview {
            model,
            first_prompt,
            last_prompt,
            last_reply,
        })
    }

    /// What to call a session where a person must tell it apart: its title,
    /// else the first line of its first typed prompt, as the session lists
    /// name it. A title derived from that prompt is prompt text, so it names
    /// the session as the prompt does. `Untitled` for a session with
    /// neither, the placeholder title counting as none.
    pub fn session_name(&self, id: SessionId) -> Result<SessionName, SessionError> {
        let session = id.as_bytes().as_slice();
        if let SessionName::Title(title) = SessionName::title(self.session_title(id)?)
            && !self.derived_from_first_prompt(session, &title)?
        {
            return Ok(SessionName::Title(title));
        }
        let first = self.newest(session, FIRST_ITEMS, USER_KIND, prompt_text)?;
        Ok(first
            .and_then(|prompt| {
                prompt
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_owned)
            })
            .map_or(SessionName::Untitled, SessionName::Prompt))
    }

    /// Spoils every stored history item of `id`, as a damaged store holds
    /// them, so none of its prompts reads back.
    #[cfg(debug_assertions)]
    pub fn spoil_history(&self, id: SessionId) -> Result<(), SessionError> {
        self.connection()
            .execute(SPOIL_HISTORY, params![id.as_bytes().as_slice()])?;
        Ok(())
    }

    /// Spoils what the search index holds of `id`, so reading a timeline
    /// with it fails.
    #[cfg(debug_assertions)]
    pub fn spoil_history_index(&self, id: SessionId) -> Result<(), SessionError> {
        self.connection()
            .execute(SPOIL_HISTORY_INDEX, params![id.as_bytes().as_slice()])?;
        Ok(())
    }

    /// Whether `title`, without a fork's number, is the one Caudra derives
    /// from the first prompt of `session`, which a fork shares with its
    /// source.
    fn derived_from_first_prompt(&self, session: &[u8], title: &str) -> Result<bool, SessionError> {
        let first = self.newest(session, FIRST_ITEMS, USER_KIND, title_text)?;
        Ok(derived_title(first.as_deref()) == split_fork_title(title).0)
    }

    /// What `read` makes of the first item of `kind` in the order `items`
    /// selects that it makes anything of.
    fn newest(
        &self,
        session: &[u8],
        items: &str,
        kind: &str,
        read: fn(&Value) -> Option<String>,
    ) -> Result<Option<String>, SessionError> {
        let mut statement = self.connection().prepare_cached(items)?;
        let mut rows = statement.query(params![session])?;
        while let Some(row) = rows.next()? {
            let stored = row.get_ref(0)?.as_blob().map_err(rusqlite::Error::from)?;
            if known_not(stored, kind) {
                continue;
            }
            let payload: Value =
                deserialize_json(&decompress_payload(stored, PAYLOAD_FIELD)?, PAYLOAD_FIELD)?;
            if let Some(text) = read(&payload) {
                return Ok(Some(text));
            }
        }
        Ok(None)
    }
}

/// Whether a payload's head already shows another kind than `kind`: its
/// kind tag is found before any nested value and is complete.
fn known_not(stored: &[u8], kind: &str) -> bool {
    let mut head = Vec::new();
    let probed = payload_decoder(stored)
        .and_then(|decoder| decoder.take(KIND_PROBE_BYTES).read_to_end(&mut head));
    if probed.is_err() {
        return false;
    }
    let Some(tag) = head
        .windows(KIND_TAG.len())
        .position(|window| window == KIND_TAG)
    else {
        return false;
    };
    if head
        .get(1..tag)
        .is_none_or(|before| before.iter().any(|byte| matches!(byte, b'{' | b'[')))
    {
        return false;
    }
    let found = &head[tag + KIND_TAG.len()..];
    found
        .iter()
        .position(|&byte| byte == b'"')
        .is_some_and(|end| &found[..end] != kind.as_bytes())
}

/// What the person typed, as the title reads it: the display text when there
/// is one, else the text without reminders.
fn prompt_text(payload: &Value) -> Option<String> {
    if !typed(payload) {
        return None;
    }
    let mut text = match payload[DISPLAY_TEXT_FIELD].as_str() {
        Some(display) => display.trim().to_owned(),
        None => strip_reminders(payload[TEXT_FIELD].as_str()?),
    };
    cut(&mut text);
    (!text.is_empty()).then_some(text)
}

/// What a title derived from the first prompt reads of an item, as a
/// history item tells it: its display text, an empty one skipping the item,
/// else its text unless blank.
fn title_text(payload: &Value) -> Option<String> {
    if !typed(payload) {
        return None;
    }
    match payload[DISPLAY_TEXT_FIELD].as_str() {
        Some(display) => (!display.is_empty()).then(|| display.to_owned()),
        None => payload[TEXT_FIELD]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned),
    }
}

/// Whether the item is a prompt the person typed.
fn typed(payload: &Value) -> bool {
    payload[TYPE_FIELD] == USER_KIND && payload[ORIGIN_FIELD] == TURN_ORIGIN
}

/// The first line of a complete reply that says something, without the
/// marks that only format it.
fn reply_line(payload: &Value) -> Option<String> {
    if payload[TYPE_FIELD] != ASSISTANT_KIND
        || payload[STATE_FIELD] != COMPLETE_STATE
        || payload[COMPACTION_FIELD] == true
    {
        return None;
    }
    let mut line = payload[TEXT_FIELD]
        .as_str()?
        .lines()
        .map(|line| line.trim_start_matches(LINE_MARKS).trim())
        .find(|line| !line.is_empty())?
        .to_owned();
    cut(&mut line);
    Some(line)
}

fn cut(text: &mut String) {
    if let Some((end, _)) = text.char_indices().nth(PROMPT_PREVIEW_CHARS) {
        text.truncate(end);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::id::ItemId;
    use crate::sessions::database::compress_payload;
    use crate::sessions::lease::SessionLease;
    use crate::sessions::{FORK_NUMBER_CLOSE, FORK_NUMBER_OPEN, Session, truncate_title};

    type TestSession = Session<Value, Value, Value>;

    const MODEL: &str = "anthropic/claude-sonnet-4-5";
    const CWD: &str = "/project";
    const FIRST: &str = "fix the flaky retry test";
    const LAST: &str = "now run the whole suite";
    const TYPED: &str = "explain @src/lib.rs";
    const EXPANDED: &str = "explain src/lib.rs\n<file>fn main() {}</file>";
    const REMINDER: &str = "<system-reminder>\n# Environment\n</system-reminder>";
    const ANSWER: &str = "The retry loop sleeps too long.";
    const EARLIER: &str = "The test passes on its own.";
    const WIDE_CHAR: &str = "é";
    const TITLE: &str = "Retry test fix";
    /// What a title derived from [`EXPANDED`] reads.
    const EXPANDED_TITLE: &str = "explain src/lib.rs <file>fn main() {}</file>";
    const LONG_WORD: &str = "retry ";
    /// Enough words that a title derived from them is cut short.
    const LONG_REPEATS: usize = 30;
    const FORK_NUMBER: u32 = 2;

    fn user(text: &str) -> Value {
        json!({"type": USER_KIND, "text": text, "origin": TURN_ORIGIN})
    }

    fn shown_as(text: &str, display: &str) -> Value {
        json!({"type": USER_KIND, "text": text, DISPLAY_TEXT_FIELD: display, "origin": TURN_ORIGIN})
    }

    fn forked(title: &str) -> String {
        format!("{title}{FORK_NUMBER_OPEN}{FORK_NUMBER}{FORK_NUMBER_CLOSE}")
    }

    fn long_prompt() -> String {
        LONG_WORD.repeat(LONG_REPEATS).trim_end().to_owned()
    }

    fn with_id(mut item: Value) -> Value {
        item["id"] = json!(ItemId::generate().to_string());
        item
    }

    fn preview(items: Vec<Value>) -> SessionPreview {
        let temp = TempDir::new().unwrap();
        let mut database =
            SessionDatabase::open(&StateDir::from_path(temp.path().to_path_buf())).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.replace_messages(items.into_iter().map(with_id).collect());
        database.save(&session, None).unwrap();
        database.session_preview(session.id).unwrap()
    }

    #[test]
    fn previews_the_first_and_last_typed_prompt_and_the_model() {
        let synthetic = json!({"type": USER_KIND, "text": ANSWER, "origin": "synthetic"});
        let previewed = preview(vec![
            synthetic.clone(),
            user(&format!("{REMINDER}\n  {FIRST}  ")),
            json!({"type": "assistant_text", "text": ANSWER, "state": "complete"}),
            user(LAST),
            json!({"type": "tool_call", "call_id": "c1", "name": "shell", "input": {"type": USER_KIND}}),
            json!({"type": "tool_result", "call_id": "c1", "content": ANSWER, "is_error": false}),
            synthetic,
        ]);

        assert_eq!(
            previewed,
            SessionPreview {
                model: Some(MODEL.to_owned()),
                first_prompt: Some(FIRST.to_owned()),
                last_prompt: Some(LAST.to_owned()),
                last_reply: Some(ANSWER.to_owned()),
            }
        );
    }

    #[test_case(vec![json!({"type": "assistant_text", "text": ANSWER, "state": "complete"})]; "assistant_only")]
    #[test_case(vec![user(REMINDER)]; "reminder_only")]
    #[test_case(vec![json!({"type": USER_KIND, "text": ANSWER, "origin": "mention"})]; "mention_only")]
    #[test_case(Vec::new(); "empty")]
    fn a_session_without_a_typed_prompt_previews_none(items: Vec<Value>) {
        let previewed = preview(items);

        assert_eq!(previewed.first_prompt, None);
        assert_eq!(previewed.last_prompt, None);
        assert_eq!(previewed.last_reply, None);
    }

    fn reply(text: &str, state: &str) -> Value {
        json!({"type": ASSISTANT_KIND, "text": text, "state": state})
    }

    #[test_case(reply(&format!("\n## {ANSWER}\nMore detail."), COMPLETE_STATE), Some(ANSWER); "first_line_without_its_heading")]
    #[test_case(reply(ANSWER, "interrupted"), Some(EARLIER); "interrupted_reply_skipped")]
    #[test_case(json!({"type": ASSISTANT_KIND, "text": ANSWER, "state": COMPLETE_STATE, COMPACTION_FIELD: true}), Some(EARLIER); "compaction_summary_skipped")]
    #[test_case(reply("  \n> ", COMPLETE_STATE), Some(EARLIER); "blank_reply_skipped")]
    #[test_case(user(LAST), Some(EARLIER); "prompt_after_the_reply")]
    fn previews_the_latest_reply_that_says_something(last: Value, expected: Option<&str>) {
        let previewed = preview(vec![user(FIRST), reply(EARLIER, COMPLETE_STATE), last]);

        assert_eq!(previewed.last_reply.as_deref(), expected);
    }

    #[test]
    fn a_long_prompt_is_cut_to_the_cap_on_a_char_boundary() {
        let long = WIDE_CHAR.repeat(PROMPT_PREVIEW_CHARS + 1);

        let previewed = preview(vec![user(&long)]);

        let expected = WIDE_CHAR.repeat(PROMPT_PREVIEW_CHARS);
        assert_eq!(previewed.first_prompt.as_deref(), Some(expected.as_str()));
        assert_eq!(previewed.last_prompt.as_deref(), Some(expected.as_str()));
    }

    #[test]
    fn images_are_left_out_and_the_display_text_wins() {
        let image = json!({"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="});
        let previewed = preview(vec![json!({
            "images": [image],
            "type": USER_KIND,
            "text": EXPANDED,
            "display_text": TYPED,
            "origin": TURN_ORIGIN,
        })]);

        assert_eq!(previewed.first_prompt.as_deref(), Some(TYPED));
    }

    #[test_case(Some(TITLE), vec![user(FIRST)], SessionName::Title(TITLE.into()); "titled")]
    #[test_case(Some("  "), vec![user(&format!("{REMINDER}\n{FIRST}\n{LAST}"))], SessionName::Prompt(FIRST.into()); "blank_title_named_by_the_first_line_typed")]
    #[test_case(None, vec![user(FIRST), user(LAST)], SessionName::Prompt(FIRST.into()); "untitled_named_by_the_first_prompt")]
    #[test_case(None, Vec::new(), SessionName::Untitled; "nothing_to_name_it_by")]
    #[test_case(Some(FIRST), vec![user(FIRST), user(LAST)], SessionName::Prompt(FIRST.into()); "title_derived_from_the_first_prompt")]
    #[test_case(Some(&format!("{FIRST} {LAST}")), vec![user(&format!("  {FIRST}\n{LAST} "))], SessionName::Prompt(FIRST.into()); "title_derived_from_a_prompt_of_two_lines")]
    #[test_case(Some(&truncate_title(&long_prompt())), vec![user(&long_prompt())], SessionName::Prompt(long_prompt()); "title_derived_from_a_long_prompt")]
    #[test_case(Some(&forked(FIRST)), vec![user(FIRST), user(LAST)], SessionName::Prompt(FIRST.into()); "a_fork_of_a_session_titled_by_its_prompt")]
    #[test_case(Some(&forked(TITLE)), vec![user(FIRST)], SessionName::Title(forked(TITLE)); "a_fork_of_a_session_with_its_own_title")]
    #[test_case(Some(LAST), vec![user(FIRST)], SessionName::Title(LAST.into()); "renamed_after_the_prompt")]
    #[test_case(Some(TYPED), vec![shown_as(EXPANDED, TYPED)], SessionName::Prompt(TYPED.into()); "title_derived_from_the_display_text")]
    #[test_case(Some(EXPANDED_TITLE), vec![shown_as(EXPANDED, TYPED)], SessionName::Title(EXPANDED_TITLE.into()); "the_expanded_text_behind_a_display_text_is_a_title")]
    #[test_case(Some(FIRST), vec![shown_as(ANSWER, ""), user(FIRST)], SessionName::Prompt(FIRST.into()); "an_item_shown_as_nothing_is_skipped")]
    #[test_case(Some(ANSWER), vec![shown_as(ANSWER, ""), user(FIRST)], SessionName::Title(ANSWER.into()); "the_text_of_an_item_shown_as_nothing_is_a_title")]
    fn a_session_is_named_by_its_title_else_its_first_prompt(
        title: Option<&str>,
        items: Vec<Value>,
        expected: SessionName,
    ) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let mut database = SessionDatabase::open(&state).unwrap();
        let mut session = TestSession::new(MODEL, CWD);
        session.replace_messages(items.into_iter().map(with_id).collect());
        database.save(&session, None).unwrap();
        if let Some(title) = title {
            let lease = SessionLease::acquire(&state, session.id).unwrap();
            database.rename(&lease, title).unwrap();
        }

        assert_eq!(database.session_name(session.id).unwrap(), expected);
    }

    #[test_case(json!({"id": "a", "type": "tool_result", "content": ANSWER}), true; "other_kind")]
    #[test_case(json!({"id": "a", "type": USER_KIND, "text": FIRST}), false; "user")]
    #[test_case(json!({"images": [{"type": "base64"}], "type": USER_KIND}), false; "nested_tag_first")]
    #[test_case(json!({"text": "x".repeat(KIND_PROBE_BYTES as usize), "type": "tool_result"}), false; "tag_past_the_probe")]
    fn the_probe_rules_out_only_what_its_head_proves(payload: Value, expected: bool) {
        let stored = compress_payload(&payload.to_string()).unwrap();

        assert_eq!(known_not(&stored, USER_KIND), expected);
    }
}
