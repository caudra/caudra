//! A point in a conversation a controller names by what it shows rather than by the item
//! behind it: a prompt, a reply's text, one run of its thinking, or a tool call. Each resolves
//! to the item the TUI's row for it reverts and forks at.

use caudra_providers::{
    HistoryItem, HistoryItemKind, HistoryProjectionError, active_history_items,
};
use caudra_storage::id::{ItemId, MessageId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryAnchor {
    Item {
        item_id: ItemId,
    },
    /// Before the prompt committed as `message`, which comes back as the draft.
    Prompt {
        message: MessageId,
    },
    /// Through the text of the assistant message `message`.
    Reply {
        message: MessageId,
    },
    /// Through the `part`th run of thinking of the assistant message `message`, counted from 0
    /// as its chunks number them.
    Thought {
        message: MessageId,
        part: usize,
    },
    /// Through the result of the call `call_id`, and the results of the calls made beside it.
    ToolCall {
        call_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnchorError {
    #[error("{0} is no prompt in the conversation")]
    NoPrompt(MessageId),
    #[error("{0} is no reply with text in the conversation")]
    NoReply(MessageId),
    #[error("{message} has no thinking run {part} in the conversation")]
    NoThought { message: MessageId, part: usize },
    #[error("{0} is no tool call in the conversation")]
    NoToolCall(String),
    #[error("Tool call {0} has no result yet")]
    UnresolvedToolCall(String),
    #[error("{0} names more than one tool call in the conversation")]
    AmbiguousToolCall(String),
    /// The conversation cannot go back to the item the anchor names.
    #[error("{0}")]
    Target(String),
    #[error("Failed to read session history: {0}")]
    History(#[from] HistoryProjectionError),
}

impl From<ItemId> for HistoryAnchor {
    fn from(item_id: ItemId) -> Self {
        Self::Item { item_id }
    }
}

impl HistoryAnchor {
    /// The item this anchor names on the active branch of `items`, whose head is `head`, as
    /// the TUI's row for it names one: a prompt's first item, a reply's last text, a thinking
    /// run's last block, or a call's result. A call without a result names nothing to go back
    /// to, and neither does a call id the conversation holds more than once.
    pub fn item(&self, items: &[HistoryItem], head: Option<ItemId>) -> Result<ItemId, AnchorError> {
        let active = || active_history_items(items, head);
        match self {
            Self::Item { item_id } => Ok(*item_id),
            Self::Prompt { message } => in_group(&active()?, *message)
                .find(|item| matches!(item.kind, HistoryItemKind::User { .. }))
                .map(|item| item.id)
                .ok_or(AnchorError::NoPrompt(*message)),
            Self::Reply { message } => in_group(&active()?, *message)
                .rfind(|item| matches!(item.kind, HistoryItemKind::AssistantText { .. }))
                .map(|item| item.id)
                .ok_or(AnchorError::NoReply(*message)),
            Self::Thought { message, part } => {
                thought_run_end(in_group(&active()?, *message), *part).ok_or(
                    AnchorError::NoThought {
                        message: *message,
                        part: *part,
                    },
                )
            }
            Self::ToolCall { call_id } => tool_result(&active()?, call_id),
        }
    }
}

fn in_group(
    active: &[HistoryItem],
    message: MessageId,
) -> impl DoubleEndedIterator<Item = &HistoryItem> {
    active.iter().filter(move |item| item.group_id == message)
}

/// The result of the one call `call_id` names among `active`.
fn tool_result(active: &[HistoryItem], call_id: &str) -> Result<ItemId, AnchorError> {
    let mut calls = active.iter().enumerate().filter(|(_, item)| {
        matches!(&item.kind, HistoryItemKind::ToolCall { call_id: id, .. } if id == call_id)
    });
    let (call, _) = calls
        .next()
        .ok_or_else(|| AnchorError::NoToolCall(call_id.to_owned()))?;
    if calls.next().is_some() {
        return Err(AnchorError::AmbiguousToolCall(call_id.to_owned()));
    }
    active[call..]
        .iter()
        .find(|item| {
            matches!(&item.kind, HistoryItemKind::ToolResult { call_id: id, .. } if id == call_id)
        })
        .map(|item| item.id)
        .ok_or_else(|| AnchorError::UnresolvedToolCall(call_id.to_owned()))
}

/// Numbers the runs of thinking of one assistant message from 0, as its chunks name them live
/// and on replay: a run is what streams as one thought.
#[derive(Debug, Default)]
pub struct ThoughtRuns {
    runs: usize,
    thinking: bool,
    /// Whether the open run holds any text yet.
    said: bool,
}

impl ThoughtRuns {
    pub fn chunk_index(&self) -> usize {
        self.runs - usize::from(self.thinking)
    }

    /// The run a streamed chunk of thinking belongs to: the open one, else a new one.
    pub fn chunk(&mut self, text: &str) -> usize {
        if !self.thinking {
            self.thinking = true;
            self.said = false;
            self.runs += 1;
        }
        self.said |= !text.is_empty();
        self.chunk_index()
    }

    /// The run a stored reasoning block belongs to. Live, a block that says anything after
    /// another block that said anything streamed behind a boundary, so it opens a run of its
    /// own. An empty block streamed nothing and splits nothing, but after text or a tool it
    /// still opens a run, as [`Self::chunk`] does.
    pub fn block(&mut self, text: &str) -> usize {
        if self.said && !text.is_empty() {
            self.interrupt();
        }
        self.chunk(text)
    }

    /// Something other than thinking came between, so the next thought opens a new run.
    pub fn interrupt(&mut self) {
        self.thinking = false;
    }
}

/// The last block of the `part`th run of thinking among one assistant message's `items`,
/// numbered by [`ThoughtRuns`] as a replay of the message numbers its chunks.
fn thought_run_end<'a>(
    items: impl Iterator<Item = &'a HistoryItem>,
    part: usize,
) -> Option<ItemId> {
    let mut runs = ThoughtRuns::default();
    let mut end = None;
    for item in items {
        match &item.kind {
            HistoryItemKind::Reasoning {
                text,
                redacted: false,
                ..
            } => {
                if runs.block(text) == part {
                    end = Some(item.id);
                }
            }
            _ => runs.interrupt(),
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use caudra_providers::{ContentBlock, Message, Role};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::History;

    const PROMPT: &str = "fix the build";
    const FIRST_THOUGHT: &str = "reading";
    const SECOND_THOUGHT: &str = "still reading";
    const AFTER_TEXT_THOUGHT: &str = "and then";
    const REPLY: &str = "on it";
    const CALL: &str = "call-read";
    const UNKNOWN_CALL: &str = "call-missing";
    const RESULT: &str = "contents";

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content,
            ..Default::default()
        }
    }

    fn thought(text: &str) -> ContentBlock {
        ContentBlock::thinking(text.into(), None)
    }

    /// A prompt, then a reply that thinks twice in a row (two runs: a block that says
    /// something after one that did), writes, thinks again, and calls a tool, then the
    /// tool's result.
    fn conversation() -> Vec<HistoryItem> {
        History::new(vec![
            Message::user(PROMPT.into()),
            assistant(vec![
                thought(FIRST_THOUGHT),
                thought(SECOND_THOUGHT),
                ContentBlock::Text { text: REPLY.into() },
                thought(AFTER_TEXT_THOUGHT),
                ContentBlock::ToolUse {
                    id: CALL.into(),
                    name: "file_read".into(),
                    input: json!({}),
                    thought_signature: None,
                },
            ]),
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: CALL.into(),
                    content: RESULT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ])
        .into_items()
    }

    /// The item at `index` of the reply message, whose group is the second.
    fn reply_item(items: &[HistoryItem], index: usize) -> ItemId {
        let reply = items[1].group_id;
        items
            .iter()
            .filter(|item| item.group_id == reply)
            .nth(index)
            .unwrap()
            .id
    }

    enum Expected {
        Prompt,
        ReplyItem(usize),
        Result,
    }

    #[test_case(|items| HistoryAnchor::Prompt { message: items[0].group_id }, Expected::Prompt ; "prompt")]
    #[test_case(|items| HistoryAnchor::Reply { message: items[1].group_id }, Expected::ReplyItem(2) ; "reply_text")]
    #[test_case(|items| HistoryAnchor::Thought { message: items[1].group_id, part: 0 }, Expected::ReplyItem(0) ; "first_thought_run")]
    #[test_case(|items| HistoryAnchor::Thought { message: items[1].group_id, part: 1 }, Expected::ReplyItem(1) ; "thought_that_said_after_one_that_did")]
    #[test_case(|items| HistoryAnchor::Thought { message: items[1].group_id, part: 2 }, Expected::ReplyItem(3) ; "thought_after_text")]
    #[test_case(|_| HistoryAnchor::ToolCall { call_id: CALL.into() }, Expected::Result ; "tool_call")]
    fn an_anchor_names_the_item_its_row_stands_for(
        anchor: fn(&[HistoryItem]) -> HistoryAnchor,
        expected: Expected,
    ) {
        let items = conversation();
        let head = items.last().map(|item| item.id);

        let named = anchor(&items).item(&items, head).unwrap();

        let expected = match expected {
            Expected::Prompt => items[0].id,
            Expected::ReplyItem(index) => reply_item(&items, index),
            Expected::Result => items[items.len() - 1].id,
        };
        assert_eq!(named, expected);
    }

    #[test]
    fn a_call_without_a_result_is_refused() {
        let items = conversation();
        let call = reply_item(&items, 4);

        let named = HistoryAnchor::ToolCall {
            call_id: CALL.into(),
        }
        .item(&items, Some(call));

        assert_eq!(named, Err(AnchorError::UnresolvedToolCall(CALL.into())));
    }

    #[test]
    fn a_call_id_the_conversation_holds_twice_is_refused() {
        let call = || ContentBlock::ToolUse {
            id: CALL.into(),
            name: "file_read".into(),
            input: json!({}),
            thought_signature: None,
        };
        let result = || Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: RESULT.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        let items = History::new(vec![
            Message::user(PROMPT.into()),
            assistant(vec![call()]),
            result(),
            assistant(vec![call()]),
            result(),
        ])
        .into_items();
        let head = items.last().map(|item| item.id);

        let named = HistoryAnchor::ToolCall {
            call_id: CALL.into(),
        }
        .item(&items, head);

        assert_eq!(named, Err(AnchorError::AmbiguousToolCall(CALL.into())));
    }

    #[test_case(|items| HistoryAnchor::Prompt { message: items[1].group_id }, |items| AnchorError::NoPrompt(items[1].group_id) ; "reply_as_prompt")]
    #[test_case(|items| HistoryAnchor::Reply { message: items[0].group_id }, |items| AnchorError::NoReply(items[0].group_id) ; "prompt_as_reply")]
    #[test_case(|items| HistoryAnchor::Thought { message: items[1].group_id, part: 3 }, |items| AnchorError::NoThought { message: items[1].group_id, part: 3 } ; "thought_past_the_last")]
    #[test_case(|_| HistoryAnchor::ToolCall { call_id: UNKNOWN_CALL.into() }, |_| AnchorError::NoToolCall(UNKNOWN_CALL.into()) ; "unknown_call")]
    fn an_anchor_the_conversation_lacks_is_refused(
        anchor: fn(&[HistoryItem]) -> HistoryAnchor,
        expected: fn(&[HistoryItem]) -> AnchorError,
    ) {
        let items = conversation();
        let head = items.last().map(|item| item.id);

        assert_eq!(anchor(&items).item(&items, head), Err(expected(&items)));
    }

    #[test]
    fn an_anchor_past_the_active_head_is_refused() {
        let items = conversation();
        let prompt_head = Some(items[0].id);

        let named = HistoryAnchor::ToolCall {
            call_id: CALL.into(),
        }
        .item(&items, prompt_head);

        assert_eq!(named, Err(AnchorError::NoToolCall(CALL.into())));
    }

    #[test_case(json!({"kind": "item", "item_id": "itm_01k8zpx2scfn79y451pb1x9sfp"}) ; "item")]
    #[test_case(json!({"kind": "thought", "message": "msg_01k8zpx2scfn79y451pb1x9sfp", "part": 2}) ; "thought")]
    #[test_case(json!({"kind": "tool_call", "call_id": CALL}) ; "tool_call")]
    fn an_anchor_reads_back_as_written(wire: Value) {
        let anchor: HistoryAnchor = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(anchor).unwrap(), wire);
    }
}
