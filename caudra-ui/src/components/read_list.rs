//! A list whose rows are read off the UI loop.

use smol::Task;

use crate::components::Hint;
use crate::components::document_view::WIDTH_PERCENT;
use crate::components::list_picker::{ListPicker, NO_MATCHES, PickerAction, PickerItem};
use crate::repaint::{Cadence, Dirty};

const MAX_VISIBLE: u16 = 15;
pub(super) const READING: &str = "Reading…";
pub(super) const TRY_AGAIN: &str = "Press Ctrl+R to try again.";

pub(super) type Read<T> = Task<Result<T, String>>;

/// A list and the read that fills it. The rows stay while they are read again.
pub(super) struct ReadList<T> {
    pub(super) picker: ListPicker<T>,
    title: String,
    rows: Vec<T>,
    empty: &'static str,
    same: fn(&T, &T) -> bool,
    reading: Option<Read<Vec<T>>>,
}

impl<T: PickerItem + Clone> ReadList<T> {
    pub(super) fn new(
        title: String,
        empty: &'static str,
        footer: fn() -> Vec<Hint>,
        same: fn(&T, &T) -> bool,
        reading: Read<Vec<T>>,
    ) -> Self {
        let mut picker = ListPicker::new()
            .with_width_percent(WIDTH_PERCENT)
            .with_max_visible(MAX_VISIBLE)
            .with_footer_builder(footer);
        picker.open(Vec::new(), title.as_str());
        let mut list = Self {
            picker,
            title,
            rows: Vec::new(),
            empty,
            same,
            reading: None,
        };
        list.read(reading);
        list
    }

    pub(super) fn read(&mut self, reading: Read<Vec<T>>) {
        self.picker.set_error_text(None);
        if self.rows.is_empty() {
            self.picker.set_empty_text(READING);
        }
        self.reading = Some(reading);
    }

    pub(super) fn poll(&mut self) -> Dirty {
        let Some(read) = finished(&mut self.reading) else {
            return Dirty::NO;
        };
        match read {
            Ok(rows) => {
                let selected = self.picker.selected_item().cloned();
                self.picker.set_empty_text(if rows.is_empty() {
                    self.empty
                } else {
                    NO_MATCHES
                });
                self.picker.replace_items(rows.clone());
                self.rows = rows;
                if let Some(selected) = selected {
                    self.select(&selected);
                }
            }
            Err(error) => {
                self.picker.set_error_text(Some(error));
                if self.rows.is_empty() {
                    self.picker.set_empty_text(TRY_AGAIN);
                }
            }
        }
        Dirty::YES
    }

    pub(super) fn rows(&self) -> &[T] {
        &self.rows
    }

    pub(super) fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    pub(super) fn select(&mut self, row: &T) {
        let same = self.same;
        self.picker.select_item_by(|item| same(item, row));
    }

    /// Hands `answer` to the picker. A row that is chosen closes the picker,
    /// and this one stays behind what the row opens.
    pub(super) fn answer(
        &mut self,
        answer: impl FnOnce(&mut ListPicker<T>) -> PickerAction<T>,
    ) -> PickerAction<T> {
        let search = self.picker.search_text();
        let action = answer(&mut self.picker);
        if let PickerAction::Select(row) = &action {
            self.picker.open(self.rows.clone(), self.title.as_str());
            self.picker.set_search_text(&search);
            self.select(row);
        }
        action
    }

    pub(super) fn cadence(&self) -> Cadence {
        Cadence::when(self.is_reading(), Cadence::PENDING)
    }
}

/// Takes what `task` answered, once it ended.
pub(super) fn finished<T>(task: &mut Option<Task<T>>) -> Option<T> {
    task.take_if(|task| task.is_finished()).map(smol::block_on)
}
