//! Builds a chat's rows a page at a time: the tail before the chat is first
//! drawn, the page before what it holds once the reader scrolls to its top,
//! and as far back as a search or a jump needs.

use std::path::Path;
use std::time::Instant;

use caudra_providers::HistoryItem;
use tracing::debug;

use super::App;
use crate::chat::{Chat, Drawing};
use crate::repaint::Dirty;

impl App {
    /// Builds the next rows chat `index` is owed, the tail first. False once
    /// it holds every row.
    pub(super) fn page_in(&mut self, index: usize) -> bool {
        let started = Instant::now();
        let drawing = Drawing {
            tool_outputs: self.state.session.tool_outputs(),
            tool_output_lines: &self.ui_config.tool_output_lines,
            show_reminders: self.ui_config.show_reminders,
            root: Path::new(&self.state.session.cwd),
        };
        let chat = &mut self.chats[index];
        let held = chat.message_count();
        let Some(restore) = chat.build_rows(&drawing) else {
            return false;
        };
        debug!(
            chat = index,
            rows = chat.message_count() - held,
            remaining = chat.has_unbuilt_rows(),
            build_us = started.elapsed().as_micros() as u64,
            "transcript page built"
        );
        self.fire_restore_items(restore);
        true
    }

    /// The page before the rows on screen, once the reader is at their top.
    pub(super) fn page_in_view(&mut self) -> Dirty {
        let index = self.active_chat;
        if self.selection_state.is_some() || !self.chats[index].wants_earlier_rows() {
            return Dirty::NO;
        }
        Dirty::from(self.page_in(index))
    }

    /// The tail of chat `index`, when it is about to be drawn for the first time.
    pub(super) fn page_in_tail(&mut self, index: usize) {
        if self.chats[index].tail_pending() {
            self.page_in(index);
        }
    }

    /// Every row of chat `index` back to the last item that `matches`, so a
    /// jump finds the row it lands on.
    pub(super) fn page_in_to(&mut self, index: usize, matches: impl Fn(&HistoryItem) -> bool) {
        self.page_in_tail(index);
        let Some(unit) = self.chats[index].unbuilt_unit(matches) else {
            return;
        };
        while !self.chats[index].holds_unit(unit) && self.page_in(index) {}
    }

    /// The row of chat `index` that `find` names, building pages back until
    /// it names one or none are left.
    pub(super) fn page_in_row(
        &mut self,
        index: usize,
        find: impl Fn(&Chat) -> Option<usize>,
    ) -> Option<usize> {
        self.page_in_tail(index);
        loop {
            if let Some(row) = find(&self.chats[index]) {
                return Some(row);
            }
            if !self.page_in(index) {
                return None;
            }
        }
    }

    /// Every row of chat `index`, for a search that reads them all.
    pub(super) fn page_in_all(&mut self, index: usize) {
        while self.page_in(index) {}
    }
}
