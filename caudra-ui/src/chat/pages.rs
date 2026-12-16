//! A transcript's rows built a page at a time. A chat opens on the tail and
//! builds the page before what it holds once the reader scrolls up to it, so
//! a long session costs what its tail costs to open.

use std::collections::HashMap;
use std::mem;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use caudra_agent::notice::Conversation;
use caudra_agent::types::TodoItem;
use caudra_agent::{PeerOutput, ToolOutput};
use caudra_config::ToolOutputLines;
use caudra_providers::transcript_pages::{TranscriptUnits, page_start};
use caudra_providers::{HistoryItem, HistoryItemKind};

use super::{
    Interleaved, RestoredDecisions, attach_card_decisions, decision_row, interleave,
    place_unhosted, producer_before,
};
use crate::components::card_decisions::CardDecision;
use crate::components::{DisplayMessage, DisplayRole};

/// What a page's rows are drawn with.
pub(crate) struct Drawing<'a> {
    pub(crate) tool_outputs: &'a HashMap<String, Arc<ToolOutput>>,
    pub(crate) tool_output_lines: &'a ToolOutputLines,
    pub(crate) show_reminders: bool,
    pub(crate) root: &'a Path,
}

/// The rows of some units, and the cards among them that Lua draws.
pub(crate) struct Page {
    pub(crate) rows: Vec<DisplayMessage>,
    pub(crate) restore: Vec<caudra_lua::RestoreItem>,
}

/// The units of a transcript whose rows a chat does not hold yet.
pub(crate) struct TranscriptPages {
    items: Arc<Vec<HistoryItem>>,
    units: TranscriptUnits,
    /// The first unit the chat holds rows for, `None` until the tail is built.
    built: Option<usize>,
    conversation: Conversation,
    /// Rows kept outside the history and not built yet, each placed after the
    /// number of items it comes with, in order.
    inserts: Vec<(usize, DisplayMessage)>,
    turns: Vec<(usize, CardDecision)>,
    /// Each with the item of the call whose card carries it, in order.
    cards: Vec<(usize, CardDecision)>,
    /// Turns' decisions of the units built that no row of theirs could carry,
    /// left for the last row of the page before them.
    unhosted: Vec<CardDecision>,
    /// The commission cards of units not built yet, by item, as far as
    /// [`crate::chat::Chat::requested_commissions`] reads them.
    commissions: Vec<(usize, DisplayMessage)>,
}

impl TranscriptPages {
    /// `inserts` and `decisions` are placed among all of `items`.
    pub(crate) fn new(
        items: Arc<Vec<HistoryItem>>,
        conversation: Conversation,
        mut inserts: Vec<(usize, DisplayMessage)>,
        decisions: RestoredDecisions,
    ) -> Self {
        let RestoredDecisions {
            rows,
            mut turns,
            mut cards,
        } = decisions;
        inserts.extend(rows);
        inserts.sort_by_key(|(position, _)| *position);
        turns.sort_by_key(|(position, _)| *position);
        cards.sort_by_key(|(position, _)| *position);
        Self {
            units: TranscriptUnits::new(&items),
            items,
            built: None,
            conversation,
            inserts,
            turns,
            cards,
            unhosted: Vec::new(),
            commissions: Vec::new(),
        }
    }

    /// Keeps the commission cards of the units before the tail, which the
    /// chat's list of requested commissions reads before its rows are built.
    pub(crate) fn track_commissions(&mut self, tool_outputs: &HashMap<String, Arc<ToolOutput>>) {
        let before_tail = self.units.unit_item(self.units.tail_start());
        self.commissions = self.items[..before_tail]
            .iter()
            .enumerate()
            .filter_map(|(at, item)| {
                let HistoryItemKind::ToolCall { call_id, input, .. } = &item.kind else {
                    return None;
                };
                let output = tool_outputs.get(call_id)?;
                matches!(
                    output.as_ref(),
                    ToolOutput::Peers(PeerOutput::Commission { .. })
                )
                .then(|| {
                    let mut row = DisplayMessage::new(DisplayRole::Notice, String::new());
                    row.tool_output = Some(Arc::clone(output));
                    row.tool_raw_input = Some(Arc::new(input.clone()));
                    (at, row)
                })
            })
            .collect();
    }

    pub(crate) fn items(&self) -> &[HistoryItem] {
        &self.items
    }

    pub(crate) fn total_units(&self) -> usize {
        self.units.total()
    }

    pub(crate) fn tail_pending(&self) -> bool {
        self.built.is_none()
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.built == Some(0)
    }

    /// Whether the chat holds the rows of unit `unit`.
    pub(crate) fn holds(&self, unit: usize) -> bool {
        self.built.is_some_and(|built| built <= unit)
    }

    /// The items of the units not built yet.
    pub(crate) fn unbuilt_items(&self) -> &[HistoryItem] {
        let end = self
            .units
            .unit_item(self.built.unwrap_or(self.units.total()));
        &self.items[..end]
    }

    /// The unit of the last item not built yet that `matches`.
    pub(crate) fn unbuilt_unit(&self, matches: impl Fn(&HistoryItem) -> bool) -> Option<usize> {
        self.unbuilt_items()
            .iter()
            .rposition(matches)
            .map(|item| self.units.item_unit(item))
    }

    pub(crate) fn unbuilt_commissions(&self) -> impl Iterator<Item = &DisplayMessage> {
        self.commissions.iter().map(|(_, row)| row)
    }

    /// The rows of the units before the ones built: the tail first, then a
    /// page at a time, and as many pages more as it takes to draw a row.
    /// `None` once every unit is built.
    pub(crate) fn next(&mut self, drawing: &Drawing<'_>) -> Option<Page> {
        let mut page = self.next_page(drawing)?;
        while page.rows.is_empty()
            && let Some(mut earlier) = self.next_page(drawing)
        {
            earlier.restore.append(&mut page.restore);
            page = earlier;
        }
        Some(page)
    }

    fn next_page(&mut self, drawing: &Drawing<'_>) -> Option<Page> {
        let end = self.built.unwrap_or(self.units.total());
        let start = match self.built {
            None => self.units.tail_start(),
            Some(0) => return None,
            Some(built) => page_start(built - 1),
        };
        self.built = Some(start);
        Some(self.draw(start..end, drawing))
    }

    /// Draws `units`. A turn's decision none of their rows before it can carry
    /// waits for the page before them, as one of a later page does for these.
    fn draw(&mut self, units: Range<usize>, drawing: &Drawing<'_>) -> Page {
        let first = self.units.unit_item(units.start);
        let items = &self.items[first..self.units.unit_item(units.end)];
        let inserts = placed_from(&mut self.inserts, first);
        let turns = placed_from(&mut self.turns, first);
        let cards = placed_from(&mut self.cards, first);
        let kept = self.commissions.partition_point(|(at, _)| *at < first);
        self.commissions.truncate(kept);
        let last_producer = producer_before(
            &self.items,
            first,
            self.inserts.last().map(|(position, _)| *position),
        );
        let Interleaved {
            mut rows,
            restore,
            unhosted,
        } = interleave(
            items,
            drawing,
            self.conversation,
            inserts,
            turns,
            last_producer,
        );
        let later = mem::take(&mut self.unhosted);
        if units.start == 0 {
            place_unhosted(&mut rows, unhosted);
        } else {
            self.unhosted = unhosted.into_iter().map(|(_, decision)| decision).collect();
        }
        match rows.iter().rposition(|row| row.role.hosts_decisions()) {
            Some(host) => rows[host].decisions.extend(later),
            None if units.start == 0 => rows.extend(later.into_iter().filter_map(decision_row)),
            None => self.unhosted.extend(later),
        }
        attach_card_decisions(&mut rows, cards.into_iter().map(|(_, decision)| decision));
        Page { rows, restore }
    }
}

/// Takes the entries of `placed`, in order, placed at or after item `first`,
/// placed from it.
fn placed_from<T>(placed: &mut Vec<(usize, T)>, first: usize) -> Vec<(usize, T)> {
    let at = placed.partition_point(|(position, _)| *position < first);
    placed
        .split_off(at)
        .into_iter()
        .map(|(position, entry)| (position - first, entry))
        .collect()
}

/// The list the last call in `items` that wrote one left.
pub(crate) fn latest_todos(
    items: &[HistoryItem],
    tool_outputs: &HashMap<String, Arc<ToolOutput>>,
) -> Vec<TodoItem> {
    items
        .iter()
        .rev()
        .find_map(|item| {
            let HistoryItemKind::ToolCall { call_id, .. } = &item.kind else {
                return None;
            };
            tool_outputs.get(call_id)?.todo_update(false)
        })
        .map(<[TodoItem]>::to_vec)
        .unwrap_or_default()
}
