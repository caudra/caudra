//! A transcript counted in units, the boundaries every reader that pages a
//! long session shares: a unit is a message with the message of tool results
//! that answers it, a page holds [`TRANSCRIPT_PAGE_MESSAGES`] units starting at
//! a multiple of it, and a session opens on its tail.

use std::borrow::Borrow;
use std::ops::Range;

use crate::{HistoryItem, HistoryItemKind, MessageId, UserOrigin};

/// How many units one page of a transcript holds. Pages start at multiples of
/// it, so a full page stays the same as the transcript grows.
pub const TRANSCRIPT_PAGE_MESSAGES: usize = 50;
/// How far back from the end a tail reaches for the prompt of its last turn.
pub const TAIL_MAX_UNITS: usize = 4 * TRANSCRIPT_PAGE_MESSAGES;

/// Where the page holding unit `unit` starts.
pub fn page_start(unit: usize) -> usize {
    unit / TRANSCRIPT_PAGE_MESSAGES * TRANSCRIPT_PAGE_MESSAGES
}

/// The units of a transcript's items, every stretch a compaction archived and
/// then the active history. Units are counted from the first, so a compaction
/// renumbers none.
#[derive(Debug, Default)]
pub struct TranscriptUnits {
    stretches: Vec<Stretch>,
    total: usize,
    items: usize,
    turn: Option<usize>,
}

/// One chain of the transcript: a stretch a compaction archived, or the active
/// history.
#[derive(Debug)]
pub struct Stretch {
    pub items: Range<usize>,
    /// Where each of its units starts, counted from its first item.
    pub units: Vec<usize>,
    pub first_unit: usize,
}

impl TranscriptUnits {
    pub fn new(items: &[impl Borrow<HistoryItem>]) -> Self {
        let mut stretches: Vec<Stretch> = Vec::new();
        let mut total = 0;
        let mut turn = None;
        for (at, item) in items.iter().map(Borrow::borrow).enumerate() {
            let previous = at.checked_sub(1).map(|before| items[before].borrow());
            let seam = previous.is_none_or(|previous| item.parent_id != Some(previous.id));
            if seam {
                stretches.push(Stretch {
                    items: at..at,
                    units: Vec::new(),
                    first_unit: total,
                });
            }
            let Some(stretch) = stretches.last_mut() else {
                continue;
            };
            let message =
                seam || previous.is_some_and(|previous| previous.group_id != item.group_id);
            if message && (seam || !answers_calls(item.group_id, &items[at..])) {
                stretch.units.push(at - stretch.items.start);
                if starts_turn(item) {
                    turn = Some(total);
                }
                total += 1;
            }
            stretch.items.end = at + 1;
        }
        Self {
            stretches,
            total,
            items: items.len(),
            turn,
        }
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn stretches(&self) -> &[Stretch] {
        &self.stretches
    }

    /// Where a session opens: at the page before the last, or earlier at the
    /// prompt that started the last turn, but never more than
    /// [`TAIL_MAX_UNITS`] before the end.
    pub fn tail_start(&self) -> usize {
        tail_from(self.total, self.turn)
    }

    /// The item unit `unit` starts at, the transcript's end for its total.
    pub fn unit_item(&self, unit: usize) -> usize {
        let at = self
            .stretches
            .partition_point(|stretch| stretch.first_unit + stretch.units.len() <= unit);
        self.stretches.get(at).map_or(self.items, |stretch| {
            stretch.items.start + stretch.units[unit - stretch.first_unit]
        })
    }

    /// The unit item `item` belongs to.
    pub fn item_unit(&self, item: usize) -> usize {
        let at = self
            .stretches
            .partition_point(|stretch| stretch.items.end <= item);
        self.stretches.get(at).map_or(self.total, |stretch| {
            let local = item.saturating_sub(stretch.items.start);
            stretch.first_unit + stretch.units.partition_point(|start| *start <= local) - 1
        })
    }
}

/// Whether the message of group `group`, which `items` start with, holds a
/// tool result, so it belongs with the calls before it.
fn answers_calls(group: MessageId, items: &[impl Borrow<HistoryItem>]) -> bool {
    items
        .iter()
        .map(Borrow::borrow)
        .take_while(|item| item.group_id == group)
        .any(|item| matches!(item.kind, HistoryItemKind::ToolResult { .. }))
}

fn starts_turn(item: &HistoryItem) -> bool {
    matches!(
        item.kind,
        HistoryItemKind::User {
            origin: UserOrigin::Turn,
            steering: None,
            ..
        }
    )
}

fn tail_from(total: usize, turn: Option<usize>) -> usize {
    let pages = page_start(total.saturating_sub(1)).saturating_sub(TRANSCRIPT_PAGE_MESSAGES);
    turn.map_or(pages, |turn| turn.min(pages))
        .max(total.saturating_sub(TAIL_MAX_UNITS))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        HistoryItem, TAIL_MAX_UNITS, TRANSCRIPT_PAGE_MESSAGES, TranscriptUnits, tail_from,
    };
    use crate::{ContentBlock, Message, Role, expand_message};

    const PAGE: usize = TRANSCRIPT_PAGE_MESSAGES;
    const CALL: &str = "call";
    const TEXT: &str = "text";

    fn items(messages: &[Message]) -> Vec<HistoryItem> {
        let mut items = Vec::new();
        for message in messages {
            items.extend(expand_message(
                message,
                items.last().map(|item: &HistoryItem| item.id),
            ));
        }
        items
    }

    fn assistant() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: TEXT.into() }],
            ..Default::default()
        }
    }

    #[test_case(10, Some(8) => 0 ; "a_short_session")]
    #[test_case(2 * PAGE, Some(2 * PAGE - 2) => 0 ; "an_exact_page_multiple")]
    #[test_case(2 * PAGE + 3, Some(2 * PAGE + 2) => PAGE ; "a_partial_last_page")]
    #[test_case(2 * PAGE + 3, None => PAGE ; "no_prompt")]
    #[test_case(6 * PAGE, Some(3 * PAGE + 7) => 3 * PAGE + 7 ; "a_long_running_turn")]
    #[test_case(10 * PAGE, Some(PAGE) => 10 * PAGE - TAIL_MAX_UNITS ; "a_turn_past_four_pages")]
    fn a_tail_starts_a_page_before_the_last_or_at_its_turn(
        total: usize,
        turn: Option<usize>,
    ) -> usize {
        tail_from(total, turn)
    }

    /// A message of tool results is read with the calls it answers, so a page
    /// never parts a call from its result.
    #[test]
    fn units_are_messages_with_the_results_they_answer_joined() {
        let call = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: CALL.into(),
                name: CALL.into(),
                input: serde_json::json!({}),
                thought_signature: None,
            }],
            ..Default::default()
        };
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: CALL.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        let items = items(&[Message::user(TEXT.into()), call, result, assistant()]);

        let units = TranscriptUnits::new(&items);

        assert_eq!(units.total(), 3);
        assert_eq!(units.unit_item(2), items.len() - 1);
        assert_eq!(units.item_unit(items.len() - 2), 1);
        assert_eq!(units.unit_item(units.total()), items.len());
    }

    #[test]
    fn the_tail_reaches_back_to_the_prompt_of_the_last_turn() {
        let mut messages: Vec<_> = (0..2 * PAGE).map(|_| assistant()).collect();
        messages.push(Message::user(TEXT.into()));
        messages.extend((0..2 * PAGE).map(|_| assistant()));

        let units = TranscriptUnits::new(&items(&messages));

        assert_eq!(units.tail_start(), 2 * PAGE);
    }
}
