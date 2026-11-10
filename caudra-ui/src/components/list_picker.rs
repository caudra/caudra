use std::cmp::Reverse;
use std::collections::HashMap;
use std::iter;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::animation::{animation_elapsed_ms, spinner_str};
use crate::components::keybindings::key;
use crate::components::modal::{CHROME_LINES, Modal};
use crate::components::scrollbar::{Scrollbar, ScrollbarMouse};
use crate::components::tooltip::{Anchor, Tip, TipKey};
use crate::components::{Hint, HintBar, Overlay, chevron_span, field_styles, input_text_style};
use crate::pointer;
use crate::repaint::Cadence;
use crate::theme;

use caudra_grab::grab_scope;
use caudra_workbench::PointerShape;
use caudra_workbench::keys::{ListEnd, list_end};
use caudra_workbench::text_field::{FieldKind, TextField, TextKey};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(crate) const NO_MATCHES: &str = "No matches";
const LABEL_INDENT: &str = "  ";
const MIN_WIDTH_PERCENT: u16 = 65;
const MAX_HEIGHT_PERCENT: u16 = 80;
const DOCKED_HEIGHT_PERCENT: u16 = 100;
const SEARCH_ROW: u16 = 1;
const DETAIL_RIGHT_PAD: u16 = 1;
/// The blank a row keeps between its label and its detail.
const LABEL_DETAIL_GAP: usize = 1;
const BADGE_DETAIL_GAP: &str = "  ";
/// What a row keeps for its label whatever its detail costs. A row that spends
/// every column on the detail names nothing the reader can pick, and picking is
/// what the row is for.
const LABEL_MIN_COLS: usize = 20;
const DETAIL_DIM: f32 = 0.4;
pub(crate) const DISABLED_DIM: f32 = 0.45;
/// The columns a marked picker keeps at each row's right edge for its mark.
const MARK_COLS: usize = 1;

pub trait PickerItem {
    fn label(&self) -> &str;
    fn search_text(&self) -> &str {
        self.label()
    }
    fn suffix(&self) -> Option<&str> {
        None
    }
    fn detail(&self) -> Option<&str> {
        None
    }
    fn badge(&self) -> Option<&str> {
        None
    }
    /// Drawn before the badge and the detail, and measured each time the row
    /// is drawn, so a clock in it keeps time.
    fn timing(&self) -> Option<String> {
        None
    }
    /// A one-column sigil drawn at the row's right edge, in a column every row
    /// of a [`ListPicker::with_marks`] picker keeps whether it has one or not.
    fn mark(&self) -> Option<&str> {
        None
    }
    /// How many leading characters of the label draw in their own style, as a
    /// coloured status word does. Selected and disabled rows ignore it.
    fn lead(&self) -> Option<(usize, Style)> {
        None
    }
    /// The label's own colours, as spans over its text the way highlighted code
    /// has them. They may stop short of the label, and the rest keeps the row's
    /// style. Selected and disabled rows ignore them, as they ignore a lead.
    fn label_colours(&self) -> Option<Vec<Span<'static>>> {
        None
    }
    fn section(&self) -> Option<&str> {
        None
    }
    fn is_spinning(&self) -> bool {
        false
    }
    fn is_highlighted(&self) -> bool {
        false
    }
    /// Rendered dimmed to say "listed here, but inert in this context". The
    /// row stays selectable so whoever owns the action can explain the refusal.
    fn is_disabled(&self) -> bool {
        false
    }
    /// What the owner shows above the list while this item is selected. The
    /// picker keeps that area as tall as the tallest item's, so moving the
    /// selection never resizes the popup or shifts the rows under the pointer.
    fn info(&self) -> Option<&str> {
        None
    }
}

impl PickerItem for String {
    fn label(&self) -> &str {
        self
    }
}

pub enum PickerAction<T> {
    Consumed,
    Select(T),
    Toggle(usize, bool),
    Close,
    /// A footer hint was clicked. The picker does not know what its owner's
    /// keys mean, so the owner feeds this back into its own `handle_key`.
    Key(KeyEvent),
    /// Text copied or cut from the search line, for the clipboard.
    Copy(String),
}

/// The footer a picker draws under its search row. Built on every frame
/// because its owner's binds are consts and its hits are placed at draw time.
pub type FooterBuilder = fn() -> Vec<Hint>;

pub struct ListPicker<T> {
    state: Option<State<T>>,
    title: String,
    max_visible: Option<u16>,
    footer: Option<FooterBuilder>,
    error_text: Option<String>,
    info_text: Option<Text<'static>>,
    empty_text: &'static str,
    width_percent: u16,
    docked: bool,
    relevance_order: bool,
    marks: bool,
}

struct State<T> {
    items: Vec<T>,
    filtered: Vec<usize>,
    selected: usize,
    search: TextField,
    scroll_offset: usize,
    viewport_height: usize,
    popup_area: Rect,
    row_hits: Vec<PickerRowHit>,
    mouse_down: Option<usize>,
    /// Where the pointer last moved to, for the tooltip. `None` after a key, a
    /// press or a scroll, which leave the reader looking elsewhere.
    pointer: Option<Position>,
    scrollbar: Scrollbar,
    footer: HintBar,
    enabled: Option<Vec<bool>>,
    toggleable: Option<Vec<bool>>,
    matcher: Matcher,
    relevance_order: bool,
}

#[derive(Clone, Copy)]
struct PickerRowHit {
    area: Rect,
    filtered_index: usize,
    item_index: usize,
    /// Whether the row was drawn short of its label or its detail.
    clipped: bool,
}

#[derive(Clone, Copy)]
struct RenderOptions<'a> {
    max_visible: Option<u16>,
    width_percent: u16,
    docked: bool,
    marks: bool,
    empty_text: &'a str,
}

#[derive(Clone, Copy)]
struct RenderContent<'a> {
    footer: Option<FooterBuilder>,
    error_text: Option<&'a str>,
    info_text: Option<&'a Text<'static>>,
}

impl<T: PickerItem> State<T> {
    fn new(items: Vec<T>, relevance_order: bool) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            items,
            filtered,
            selected: 0,
            search: TextField::new(FieldKind::Line),
            scroll_offset: 0,
            viewport_height: 20,
            popup_area: Rect::default(),
            row_hits: Vec::new(),
            mouse_down: None,
            pointer: None,
            scrollbar: Scrollbar::default(),
            footer: HintBar::default(),
            enabled: None,
            toggleable: None,
            matcher: Matcher::new(Config::DEFAULT),
            relevance_order,
        }
    }

    fn replace_items(&mut self, items: Vec<T>) {
        self.items = items;
        self.invalidate_mouse_geometry();
        self.rebuild_filter();
        self.clamp_selection();
    }

    fn invalidate_mouse_geometry(&mut self) {
        self.row_hits.clear();
        self.mouse_down = None;
    }

    fn rebuild_filter(&mut self) {
        let query = self.search.text();
        if query.is_empty() {
            self.filtered = (0..self.items.len()).collect();
            return;
        }
        let pattern = Pattern::new(
            &query,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        // Ranking needs every score attached to its own index. `match_list`
        // returns matched labels, and `ModelEntry` and `PermissionEntry` both
        // repeat labels, so a label cannot be mapped back to one index.
        let mut buf = Vec::new();
        let items = &self.items;
        let matcher = &mut self.matcher;
        let mut scored: Vec<(usize, u32)> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                pattern
                    .score(Utf32Str::new(item.search_text(), &mut buf), matcher)
                    .map(|score| (idx, score))
            })
            .collect();
        if self.relevance_order {
            rank_by_relevance(&mut scored, &self.items);
        }
        self.filtered = scored.into_iter().map(|(idx, _)| idx).collect();
    }

    fn clamp_selection(&mut self) {
        if self.filtered.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
        } else {
            self.selected = self.selected.min(self.filtered.len() - 1);
            self.ensure_visible();
        }
    }

    fn update_search_and_clamp(&mut self) {
        self.invalidate_mouse_geometry();
        self.rebuild_filter();
        self.clamp_selection();
    }

    fn move_up(&mut self) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected == 0 {
            len - 1
        } else {
            self.selected - 1
        };
        self.ensure_visible();
    }

    fn page_up(&mut self) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        let step = self.viewport_height.max(1);
        self.selected = self.selected.saturating_sub(step);
        self.ensure_visible();
    }

    fn page_down(&mut self) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        let step = self.viewport_height.max(1);
        self.selected = (self.selected + step).min(len - 1);
        self.ensure_visible();
    }

    fn select_first(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        self.selected = 0;
        self.ensure_visible();
    }

    fn select_last(&mut self) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        self.selected = len - 1;
        self.ensure_visible();
    }

    fn move_down(&mut self) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected == len - 1 {
            0
        } else {
            self.selected + 1
        };
        self.ensure_visible();
    }

    fn ensure_visible(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        }
        let visual = visual_rows_in_range(
            &self.filtered,
            &self.items,
            self.scroll_offset,
            self.selected + 1,
        );
        if visual > self.viewport_height {
            self.scroll_offset = find_scroll_offset_for(
                &self.filtered,
                &self.items,
                self.selected,
                self.viewport_height,
            );
        }
        let max_offset =
            find_scroll_offset_for_bottom(&self.filtered, &self.items, self.viewport_height);
        self.scroll_offset = self.scroll_offset.min(max_offset);
    }

    /// The bar counts visual rows, which section headers stretch past the item
    /// count, so a dragged row is walked back to the item that owns it.
    fn scroll_to_visual(&mut self, visual_offset: usize) {
        let max_offset =
            find_scroll_offset_for_bottom(&self.filtered, &self.items, self.viewport_height);
        let mut rows = 0;
        self.scroll_offset = max_offset;
        for offset in 0..self.filtered.len() {
            rows += 1 + section_gap(&self.filtered, &self.items, offset, 0);
            if rows > visual_offset {
                self.scroll_offset = offset.min(max_offset);
                break;
            }
        }
        self.invalidate_mouse_geometry();
    }

    fn selected_item_index(&self) -> Option<usize> {
        self.filtered.get(self.selected).copied()
    }
}

impl<T: PickerItem> ListPicker<T> {
    pub fn new() -> Self {
        Self {
            state: None,
            title: String::new(),
            max_visible: None,
            footer: None,
            error_text: None,
            info_text: None,
            empty_text: NO_MATCHES,
            width_percent: MIN_WIDTH_PERCENT,
            docked: false,
            relevance_order: false,
            marks: false,
        }
    }

    /// Keeps a column at every row's right edge for [`PickerItem::mark`], so
    /// the marks line up and a row without one keeps its detail in place.
    pub fn with_marks(mut self) -> Self {
        self.marks = true;
        self
    }

    pub fn with_max_visible(mut self, max: u16) -> Self {
        self.max_visible = Some(max);
        self
    }

    /// Ranks matches by fuzzy score instead of leaving them in the order the
    /// items were supplied. Off by default: most pickers carry meaning in that
    /// order, such as recency, chronology, or a fixed menu.
    pub fn with_relevance_order(mut self) -> Self {
        self.relevance_order = true;
        self
    }

    pub fn with_width_percent(mut self, width_percent: u16) -> Self {
        self.width_percent = width_percent.clamp(1, 100);
        self
    }

    /// Fills the area it is drawn in, rows from the top and the search line
    /// at the bottom, for a list that is a column of a larger view rather
    /// than a popup sized to its rows.
    pub fn docked(mut self) -> Self {
        self.docked = true;
        self
    }

    pub fn with_footer_builder(mut self, builder: FooterBuilder) -> Self {
        self.footer = Some(builder);
        self
    }

    pub fn set_footer_builder(&mut self, builder: FooterBuilder) {
        self.footer = Some(builder);
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    pub fn open_selectively_toggleable(
        &mut self,
        items: Vec<T>,
        enabled: Vec<bool>,
        toggleable: Vec<bool>,
        title: impl Into<String>,
    ) {
        assert_eq!(
            items.len(),
            enabled.len(),
            "items and enabled must have same length"
        );
        assert_eq!(
            items.len(),
            toggleable.len(),
            "items and toggleable must have same length"
        );
        self.title = title.into();
        let mut state = State::new(items, self.relevance_order);
        state.enabled = Some(enabled);
        state.toggleable = Some(toggleable);
        self.state = Some(state);
    }

    pub fn open(&mut self, items: Vec<T>, title: impl Into<String>) {
        self.title = title.into();
        self.state = Some(State::new(items, self.relevance_order));
    }

    pub fn select(&mut self, index: usize) {
        if let Some(s) = self.state.as_mut() {
            s.invalidate_mouse_geometry();
            s.selected = index.min(s.filtered.len().saturating_sub(1));
            s.ensure_visible();
        }
    }

    pub fn select_item_by(&mut self, predicate: impl Fn(&T) -> bool) -> bool {
        let Some(s) = self.state.as_mut() else {
            return false;
        };
        s.invalidate_mouse_geometry();
        let Some(selected) = s
            .filtered
            .iter()
            .position(|&item_idx| predicate(&s.items[item_idx]))
        else {
            return false;
        };
        s.selected = selected;
        s.ensure_visible();
        true
    }

    pub fn set_error_text(&mut self, text: Option<String>) {
        self.error_text = text;
    }

    #[cfg(test)]
    pub fn error_text(&self) -> Option<&str> {
        self.error_text.as_deref()
    }

    pub fn set_info_text(&mut self, text: Option<String>) {
        self.info_text = text.map(Text::from);
    }

    #[cfg(test)]
    pub(crate) fn info_text(&self) -> Option<String> {
        self.info_text.as_ref().map(ToString::to_string)
    }

    pub(crate) fn set_info_lines(&mut self, lines: Option<Vec<Line<'static>>>) {
        self.info_text = lines.map(Text::from);
    }

    pub fn set_empty_text(&mut self, text: &'static str) {
        self.empty_text = text;
    }

    pub fn clear_search(&mut self) {
        self.set_search_text("");
    }

    pub fn filter_is_empty(&self) -> bool {
        self.state
            .as_ref()
            .is_none_or(|state| state.search.is_empty())
    }

    pub fn search_text(&self) -> String {
        self.state
            .as_ref()
            .map(|state| state.search.text())
            .unwrap_or_default()
    }

    pub fn set_search_text(&mut self, text: &str) {
        if let Some(state) = self.state.as_mut() {
            state.search.set_text(text);
            state.update_search_and_clamp();
        }
    }

    /// Shows a field its owner edits in the search line, caret and selection
    /// included, and filters by its text.
    pub fn mirror_search(&mut self, field: &TextField) {
        if let Some(state) = self.state.as_mut() {
            state.search = field.clone();
            state.update_search_and_clamp();
        }
    }

    pub fn replace_items(&mut self, items: Vec<T>) {
        if let Some(s) = self.state.as_mut() {
            s.replace_items(items);
        }
    }

    pub fn replace_selectively_toggleable(
        &mut self,
        items: Vec<T>,
        enabled: Vec<bool>,
        toggleable: Vec<bool>,
    ) {
        assert_eq!(items.len(), enabled.len());
        assert_eq!(items.len(), toggleable.len());
        if let Some(s) = self.state.as_mut() {
            s.enabled = Some(enabled);
            s.toggleable = Some(toggleable);
            s.replace_items(items);
        }
    }

    pub fn is_open(&self) -> bool {
        self.state.is_some()
    }

    pub fn cadence(&self) -> Cadence {
        Cadence::when(
            self.state
                .as_ref()
                .is_some_and(|s| s.items.iter().any(PickerItem::is_spinning)),
            Cadence::SPINNER,
        )
    }

    pub fn close(&mut self) {
        self.state = None;
    }

    /// The whole popup, border included: the frame is part of the picker, so a
    /// press on it is a near miss rather than a press outside.
    pub fn contains(&self, pos: Position) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.popup_area.contains(pos))
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction<T> {
        if self.state.is_none() {
            return PickerAction::Close;
        }
        self.handle_ready_key(key)
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> PickerAction<T> {
        let Some(state) = self.state.as_mut() else {
            return PickerAction::Close;
        };
        state.pointer =
            (event.kind == MouseEventKind::Moved).then_some(Position::new(event.column, event.row));
        match state.scrollbar.handle(&event) {
            ScrollbarMouse::Ignored => {}
            ScrollbarMouse::Consumed => return PickerAction::Consumed,
            ScrollbarMouse::ScrollTo(top) => {
                state.scroll_to_visual(top as usize);
                return PickerAction::Consumed;
            }
        }
        if let Some(key) = state.footer.handle_mouse(event) {
            return PickerAction::Key(key);
        }
        self.handle_list_mouse(event)
    }

    /// The footer alone. For an owner whose list is deaf for the moment, such
    /// as a rename in progress, but whose footer still names the keys that
    /// end it.
    pub fn handle_footer_mouse(&mut self, event: MouseEvent) -> Option<KeyEvent> {
        self.state.as_mut()?.footer.handle_mouse(event)
    }

    fn handle_list_mouse(&mut self, event: MouseEvent) -> PickerAction<T> {
        let Some(state) = self.state.as_mut() else {
            return PickerAction::Close;
        };
        let position = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                state.mouse_down = None;
                if let Some(hit) = state
                    .row_hits
                    .iter()
                    .find(|hit| hit.area.contains(position))
                    .copied()
                {
                    state.selected = hit.filtered_index;
                    state.mouse_down = Some(hit.item_index);
                }
                PickerAction::Consumed
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                state.mouse_down = None;
                PickerAction::Consumed
            }
            MouseEventKind::Moved => {
                if let Some(hit) = state
                    .row_hits
                    .iter()
                    .find(|hit| hit.area.contains(position))
                {
                    state.selected = hit.filtered_index;
                }
                PickerAction::Consumed
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(pressed) = state.mouse_down.take() else {
                    return PickerAction::Consumed;
                };
                let released = state
                    .row_hits
                    .iter()
                    .find(|hit| hit.area.contains(position))
                    .map(|hit| hit.item_index);
                if released != Some(pressed) {
                    return PickerAction::Consumed;
                }
                if let Some(enabled) = &mut state.enabled {
                    if state
                        .toggleable
                        .as_ref()
                        .is_some_and(|toggleable| !toggleable[pressed])
                    {
                        return PickerAction::Consumed;
                    }
                    enabled[pressed] = !enabled[pressed];
                    return PickerAction::Toggle(pressed, enabled[pressed]);
                }
                let mut state = self.state.take().expect("picker state disappeared");
                PickerAction::Select(state.items.swap_remove(pressed))
            }
            _ => PickerAction::Consumed,
        }
    }

    fn handle_ready_key(&mut self, key: KeyEvent) -> PickerAction<T> {
        let s = self
            .state
            .as_mut()
            .expect("handle_ready_key called without state");
        s.invalidate_mouse_geometry();
        s.pointer = None;

        if key::SCROLL_HALF_UP.matches(key) {
            s.page_up();
            return PickerAction::Consumed;
        }
        if let Some(end) = list_end(key, s.search.is_empty()) {
            match end {
                ListEnd::First => s.select_first(),
                ListEnd::Last => s.select_last(),
            }
            return PickerAction::Consumed;
        }
        match key.code {
            KeyCode::Up => {
                s.move_up();
                PickerAction::Consumed
            }
            KeyCode::Down => {
                s.move_down();
                PickerAction::Consumed
            }
            KeyCode::PageUp => {
                s.page_up();
                PickerAction::Consumed
            }
            KeyCode::PageDown => {
                s.page_down();
                PickerAction::Consumed
            }
            KeyCode::Enter => {
                let idx = s.selected_item_index();
                if let (Some(enabled), Some(idx)) = (&mut s.enabled, idx) {
                    if s.toggleable
                        .as_ref()
                        .is_some_and(|toggleable| !toggleable[idx])
                    {
                        return PickerAction::Consumed;
                    }
                    enabled[idx] = !enabled[idx];
                    return PickerAction::Toggle(idx, enabled[idx]);
                }
                if s.enabled.is_some() {
                    return PickerAction::Consumed;
                }
                match idx {
                    Some(idx) => {
                        let mut state = self.state.take().unwrap();
                        PickerAction::Select(state.items.swap_remove(idx))
                    }
                    None => PickerAction::Consumed,
                }
            }
            KeyCode::Esc => {
                self.state = None;
                PickerAction::Close
            }
            // Everything the list itself does not claim edits the search
            // line, which owns the whole editing keymap. `Ctrl+C` copies what
            // it has selected, and closes the picker when nothing is.
            _ => {
                let edit = s.search.handle_key(key);
                if edit.changed() {
                    s.update_search_and_clamp();
                }
                match edit {
                    TextKey::Copy(text) | TextKey::Cut(text) => PickerAction::Copy(text),
                    TextKey::Ignored if key::QUIT.matches(key) => {
                        self.state = None;
                        PickerAction::Close
                    }
                    _ => PickerAction::Consumed,
                }
            }
        }
    }

    pub fn selected_item(&self) -> Option<&T> {
        let s = self.state.as_ref()?;
        s.selected_item_index().map(|i| &s.items[i])
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.state.as_ref().and_then(|s| s.selected_item_index())
    }

    #[cfg(test)]
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    pub fn item(&self, idx: usize) -> Option<&T> {
        self.state.as_ref().and_then(|s| s.items.get(idx))
    }

    /// The whole label and detail of the row under the pointer, when the row
    /// was drawn short of either, or what the footer hint under it does. A row
    /// that fits says nothing a box could add.
    pub(crate) fn tooltip(&self) -> Option<Tip> {
        let state = self.state.as_ref()?;
        state.footer.tooltip().or_else(|| {
            let pointer = state.pointer?;
            let hit = state
                .row_hits
                .iter()
                .find(|hit| hit.area.contains(pointer))
                .filter(|hit| hit.clipped)?;
            Some(Tip {
                key: TipKey::Row(hit.area),
                anchor: Anchor::Area(hit.area),
                text: uncut_text(state.items.get(hit.item_index)?),
            })
        })
    }

    #[cfg(test)]
    pub fn handle_paste(&mut self, text: &str) -> bool {
        self.handle_text(text, true)
    }

    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        let Some(s) = self.state.as_mut() else {
            return false;
        };
        if s.search.handle_text(text, paste).changed() {
            s.update_search_and_clamp();
        }
        true
    }

    pub fn scroll(&mut self, delta: i32) {
        let Some(s) = self.state.as_mut() else {
            return;
        };
        s.invalidate_mouse_geometry();
        s.pointer = None;
        if delta > 0 {
            s.scroll_offset = s.scroll_offset.saturating_sub(delta as usize);
        } else {
            let total_visual = visual_rows_in_range(&s.filtered, &s.items, 0, s.filtered.len());
            let max_offset = if total_visual <= s.viewport_height {
                0
            } else {
                find_scroll_offset_for_bottom(&s.filtered, &s.items, s.viewport_height)
            };
            s.scroll_offset = (s.scroll_offset + delta.unsigned_abs() as usize).min(max_offset);
        }
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("list_picker", area);
        let footer = self.footer;
        match self.state.as_mut() {
            None => Rect::default(),
            Some(s) => render_ready(
                frame,
                area,
                s,
                &self.title,
                RenderOptions {
                    max_visible: self.max_visible,
                    width_percent: self.width_percent,
                    docked: self.docked,
                    marks: self.marks,
                    empty_text: self.empty_text,
                },
                RenderContent {
                    footer,
                    error_text: self.error_text.as_deref(),
                    info_text: self.info_text.as_ref(),
                },
            ),
        }
    }
}

impl<T: PickerItem> Overlay for ListPicker<T> {
    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close()
    }

    fn cadence(&self) -> Cadence {
        self.cadence()
    }

    fn tooltip(&self) -> Option<Tip> {
        self.tooltip()
    }
}

fn render_ready<T: PickerItem>(
    frame: &mut Frame,
    area: Rect,
    s: &mut State<T>,
    title: &str,
    options: RenderOptions<'_>,
    content: RenderContent<'_>,
) -> Rect {
    let RenderContent {
        footer,
        error_text,
        info_text,
    } = content;
    let footer_rows = if footer.is_some() { 1u16 } else { 0 };
    let error_rows = error_text.is_some() as u16;
    let modal_inner_width = Modal::inner_width(area.width, options.width_percent);
    let info_width = modal_inner_width.max(1);
    let requested_info_rows = s
        .items
        .iter()
        .filter_map(PickerItem::info)
        .map(|info| wrapped_rows(Text::from(info), info_width))
        .chain(info_text.map(|text| wrapped_rows(text.clone(), info_width)))
        .max()
        .unwrap_or(0);
    let (max_height_percent, requested_rows) = if options.docked {
        (
            DOCKED_HEIGHT_PERCENT,
            area.height.saturating_sub(CHROME_LINES),
        )
    } else {
        let content_rows = if s.filtered.is_empty() {
            1
        } else {
            let rows = visual_rows_in_range(&s.filtered, &s.items, 0, s.filtered.len()) as u16;
            match options.max_visible {
                Some(max) => rows.min(max),
                None => rows,
            }
        };
        (
            MAX_HEIGHT_PERCENT,
            content_rows + SEARCH_ROW + footer_rows + error_rows + requested_info_rows,
        )
    };
    let modal = Modal {
        title,
        width_percent: options.width_percent,
        max_height_percent,
    };
    let (popup, inner) = modal.render(frame, area, requested_rows);
    if s.popup_area != popup {
        s.invalidate_mouse_geometry();
    }
    let info_rows = requested_info_rows.min(
        inner
            .height
            .saturating_sub(error_rows + SEARCH_ROW + footer_rows + 1),
    );
    let viewport_h = inner
        .height
        .saturating_sub(error_rows + info_rows + SEARCH_ROW + footer_rows);
    let viewport_height = viewport_h as usize;
    if s.viewport_height != viewport_height {
        s.viewport_height = viewport_height;
        s.ensure_visible();
    }

    let mut constraints: Vec<Constraint> = Vec::with_capacity(
        3 + footer.is_some() as usize + error_text.is_some() as usize + (info_rows > 0) as usize,
    );
    if error_text.is_some() {
        constraints.push(Constraint::Length(1)); // error line
    }
    if info_rows > 0 {
        constraints.push(Constraint::Length(info_rows));
    }
    constraints.push(Constraint::Min(1)); // list
    constraints.push(Constraint::Length(1)); // search
    if footer.is_some() {
        constraints.push(Constraint::Length(1));
    }

    let areas = Layout::vertical(constraints).split(inner);
    let mut area_idx = 0;

    if let Some(err) = error_text {
        let line = Line::from(Span::styled(
            format!("  Error: {err}"),
            theme::current().error,
        ));
        frame.render_widget(Paragraph::new(vec![line]), areas[area_idx]);
        area_idx += 1;
    }

    if info_rows > 0 {
        if let Some(info) = info_text {
            frame.render_widget(
                Paragraph::new(info.clone())
                    .style(theme::current().item_desc)
                    .wrap(Wrap { trim: false }),
                areas[area_idx],
            );
        }
        area_idx += 1;
    }

    let list_area = areas[area_idx];
    area_idx += 1;

    let search_area = areas[area_idx];
    area_idx += 1;

    s.row_hits.clear();
    render_list(
        frame,
        list_area,
        &s.filtered,
        &s.items,
        s.selected,
        s.scroll_offset,
        s.viewport_height,
        s.enabled.as_deref(),
        &mut s.row_hits,
        options.empty_text,
        options.marks,
    );
    render_search(frame, search_area, &s.search);

    if let Some(build) = footer {
        s.footer.draw(frame, areas[area_idx], build());
    }

    let total_visual = visual_rows_in_range(&s.filtered, &s.items, 0, s.filtered.len());
    let visual_offset = visual_rows_in_range(&s.filtered, &s.items, 0, s.scroll_offset);
    s.scrollbar
        .draw(frame, list_area, total_visual as u32, visual_offset as u32);

    s.popup_area = popup;
    popup
}

fn wrapped_rows(text: Text<'_>, width: u16) -> u16 {
    Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .line_count(width) as u16
}

/// Orders matches by relevance while keeping each section contiguous, which
/// is what makes the section headers legible: a section is placed by its best
/// match, then its members by their own score. Equal scores fall back to the
/// original index, so duplicate labels keep their authored order.
fn rank_by_relevance<T: PickerItem>(scored: &mut [(usize, u32)], items: &[T]) {
    let mut best: HashMap<Option<&str>, (u32, usize)> = HashMap::new();
    for &(idx, score) in scored.iter() {
        let entry = best
            .entry(items[idx].section())
            .or_insert((score, usize::MAX));
        entry.0 = entry.0.max(score);
        entry.1 = entry.1.min(idx);
    }
    scored.sort_by_key(|&(idx, score)| {
        let (section_best, section_rank) = best[&items[idx].section()];
        (Reverse(section_best), section_rank, Reverse(score), idx)
    });
}

fn section_gap<T: PickerItem>(filtered: &[usize], items: &[T], idx: usize, start: usize) -> usize {
    let Some(sec) = items[filtered[idx]].section() else {
        return 0;
    };
    if idx == start {
        return 1;
    }
    let is_break = items[filtered[idx - 1]]
        .section()
        .is_none_or(|prev| prev != sec);
    if is_break { 2 } else { 0 }
}

fn visual_rows_in_range<T: PickerItem>(
    filtered: &[usize],
    items: &[T],
    start: usize,
    end: usize,
) -> usize {
    let item_count = end.saturating_sub(start);
    let section_rows: usize = (start..end)
        .map(|i| section_gap(filtered, items, i, start))
        .sum();
    item_count + section_rows
}

fn find_scroll_offset_for<T: PickerItem>(
    filtered: &[usize],
    items: &[T],
    target: usize,
    viewport_height: usize,
) -> usize {
    for start in (0..=target).rev() {
        let rows = visual_rows_in_range(filtered, items, start, target + 1);
        if rows > viewport_height {
            return (start + 1).min(target);
        }
    }
    0
}

fn find_scroll_offset_for_bottom<T: PickerItem>(
    filtered: &[usize],
    items: &[T],
    viewport_height: usize,
) -> usize {
    let len = filtered.len();
    if len == 0 {
        return 0;
    }
    find_scroll_offset_for(filtered, items, len - 1, viewport_height)
}

/// How one row splits its columns between the label and the detail: the label
/// keeps [`LABEL_MIN_COLS`] whatever the detail costs, the detail gives up its
/// tail to pay for it, and `pad` is the blank between them that puts every
/// row's detail against the same right edge.
struct DetailRow {
    label: String,
    detail: String,
    pad: usize,
}

fn detail_row(label: &str, detail: &str, trailing_gap: usize, width: u16) -> DetailRow {
    let room = usize::from(width)
        .saturating_sub(trailing_gap + usize::from(DETAIL_RIGHT_PAD) + LABEL_DETAIL_GAP);
    let floor = LABEL_MIN_COLS.min(room);
    let label = truncate_label(
        label,
        room.saturating_sub(detail.width() + LABEL_DETAIL_GAP)
            .max(floor),
    );
    let detail = truncate_label(
        detail,
        room.saturating_sub(label.width() + LABEL_DETAIL_GAP),
    );
    let pad = room.saturating_sub(label.width() + detail.width());
    DetailRow { label, detail, pad }
}

fn badge_row(label: &str, detail: &str, trailing_gap: usize, width: u16) -> DetailRow {
    let room = usize::from(width).saturating_sub(trailing_gap + usize::from(DETAIL_RIGHT_PAD));
    let detail = truncate_label(detail, room);
    let label = truncate_label(
        label,
        room.saturating_sub(detail.width() + LABEL_DETAIL_GAP),
    );
    let pad = room.saturating_sub(label.width() + detail.width());
    DetailRow { label, detail, pad }
}

/// An indented, possibly truncated label as spans, its lead in the lead's
/// style over the row's.
fn label_spans(label: String, lead: Option<(usize, Style)>, style: Style) -> Vec<Span<'static>> {
    let Some((chars, lead_style)) = lead else {
        return vec![Span::styled(label, style)];
    };
    let boundary = |chars: usize| {
        label
            .char_indices()
            .nth(chars)
            .map_or(label.len(), |(index, _)| index)
    };
    let (start, end) = (
        boundary(LABEL_INDENT.len()),
        boundary(LABEL_INDENT.len() + chars),
    );
    vec![
        Span::styled(label[..start].to_owned(), style),
        Span::styled(label[start..end].to_owned(), style.patch(lead_style)),
        Span::styled(label[end..].to_owned(), style),
    ]
}

/// An indented, possibly truncated label as spans, each colour drawn over the
/// row's style across the characters that match its text. The rest of the
/// label, from the first character no colour matches, such as a truncation's
/// ellipsis, keeps the row's style, so the text drawn is the label as it was
/// cut.
fn painted_label(label: String, colours: &[Span<'static>], style: Style) -> Vec<Span<'static>> {
    let indent = Span::raw(LABEL_INDENT);
    let mut spans = Vec::with_capacity(colours.len() + 2);
    let mut at = 0;
    for colour in iter::once(&indent).chain(colours) {
        let matched = shared_prefix(&label[at..], &colour.content);
        if matched > 0 {
            spans.push(Span::styled(
                label[at..at + matched].to_owned(),
                style.patch(colour.style),
            ));
            at += matched;
        }
        if matched < colour.content.len() {
            break;
        }
    }
    if at < label.len() {
        spans.push(Span::styled(label[at..].to_owned(), style));
    }
    spans
}

/// The bytes `text` and `other` open with in common, in whole characters.
fn shared_prefix(text: &str, other: &str) -> usize {
    text.chars()
        .zip(other.chars())
        .take_while(|(mine, theirs)| mine == theirs)
        .map(|(mine, _)| mine.len_utf8())
        .sum()
}

pub(crate) fn truncate_label(label: &str, max_width: usize) -> String {
    if label.width() <= max_width {
        return label.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let target = max_width.saturating_sub(1);
    let mut width = 0;
    let mut result = String::with_capacity(label.len());
    for ch in label.chars() {
        let cw = ch.width().unwrap_or(0);
        if width + cw > target {
            break;
        }
        width += cw;
        result.push(ch);
    }
    result.push('\u{2026}');
    result
}

/// A row as it would read with room for all of it: the label, and under it
/// whatever stands to its right.
fn uncut_text<T: PickerItem>(item: &T) -> String {
    let label = item.label();
    match trailing_text(item.timing(), item.badge(), item.detail()) {
        Some(trailing) => format!("{label}\n{trailing}"),
        None => label.to_owned(),
    }
}

/// What stands to a row's right: its timing, its badge, then its detail.
fn trailing_text(
    timing: Option<String>,
    badge: Option<&str>,
    detail: Option<&str>,
) -> Option<String> {
    let parts: Vec<&str> = [timing.as_deref(), badge, detail]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join(BADGE_DETAIL_GAP))
}

#[allow(clippy::too_many_arguments)]
fn render_list<T: PickerItem>(
    frame: &mut Frame,
    area: Rect,
    filtered: &[usize],
    items: &[T],
    selected: usize,
    scroll_offset: usize,
    viewport_height: usize,
    enabled: Option<&[bool]>,
    row_hits: &mut Vec<PickerRowHit>,
    empty_text: &str,
    marks: bool,
) {
    grab_scope!("list_picker_list", area);
    let mark_cols = if marks {
        MARK_COLS + usize::from(DETAIL_RIGHT_PAD)
    } else {
        0
    };
    let content_width = usize::from(area.width).saturating_sub(mark_cols);
    if filtered.is_empty() {
        let line = Line::from(Span::styled(
            format!("  {empty_text}"),
            theme::current().item_desc,
        ));
        frame.render_widget(Paragraph::new(vec![line]), area);
        return;
    }

    let mut lines: Vec<Line> = Vec::new();
    let mut i = scroll_offset;
    let mut last_section: Option<&str> = None;

    while lines.len() < viewport_height && i < filtered.len() {
        let item_idx = filtered[i];
        let item = &items[item_idx];

        match item.section() {
            // A section-less row ends the run, so the next sectioned row
            // re-emits its header. `section_gap` already counts it that way.
            None => last_section = None,
            Some(sec) if last_section.is_none_or(|prev| prev != sec) => {
                if !lines.is_empty() && lines.len() < viewport_height {
                    lines.push(Line::raw(""));
                }
                if lines.len() < viewport_height {
                    lines.push(Line::from(Span::styled(
                        format!("  {sec}"),
                        theme::current().keybind_section,
                    )));
                }
                last_section = Some(sec);
            }
            Some(_) => {}
        }

        if lines.len() >= viewport_height {
            break;
        }

        let row_area = Rect::new(area.x, area.y + lines.len() as u16, area.width, 1);
        let highlighted = item.is_highlighted();
        let t = theme::current();
        let (mut style, mut detail_style) = match (i == selected, highlighted) {
            (true, true) => {
                let s = t.item_match_selected;
                (s, theme::dim_style(s, DETAIL_DIM))
            }
            (true, false) => (t.item_selected, t.item_selected),
            (false, true) => (t.accent, theme::dim_style(t.accent, DETAIL_DIM)),
            (false, false) => (t.item, t.item_desc),
        };
        if item.is_disabled() {
            style = theme::dim_style(style, DISABLED_DIM);
            detail_style = theme::dim_style(detail_style, DISABLED_DIM);
        }
        let checkbox = enabled.map(|en| {
            let sym = if en[item_idx] { "✓ " } else { "✗ " };
            let sty = if i == selected {
                style
            } else if en[item_idx] {
                theme::current().item
            } else {
                theme::current().item_desc
            };
            Span::styled(sym, sty)
        });
        let tinted = i != selected && !item.is_disabled();
        let lead = item.lead().filter(|_| tinted);
        let colours = tinted.then(|| item.label_colours()).flatten();
        let paint_label = |label: String| match &colours {
            Some(colours) => painted_label(label, colours, style),
            None => label_spans(label, lead, style),
        };
        let label = format!("{LABEL_INDENT}{}", item.label());
        let suffix = item.suffix();
        let detail: Option<&str> = if item.is_spinning() {
            Some(spinner_str(animation_elapsed_ms()))
        } else {
            item.detail()
        };
        let timing = item.timing();
        let leads = timing.is_some() || item.badge().is_some();
        let trailing = leads
            .then(|| trailing_text(timing, item.badge(), detail))
            .flatten();
        let detail = trailing.as_deref().or(detail);
        let suffix_gap = 2usize;
        let suffix_w = suffix.map(|s| s.width()).unwrap_or(0);
        let trailing_gap = suffix_w + if suffix_w > 0 { suffix_gap } else { 0 };
        let checkbox_cols = u16::try_from(checkbox.as_ref().map_or(0, Span::width)).unwrap_or(0);
        let row_width = u16::try_from(content_width)
            .unwrap_or(u16::MAX)
            .saturating_sub(checkbox_cols);
        let (mut line, clipped) = match detail {
            Some(detail) => {
                let row = if leads {
                    badge_row(&label, detail, trailing_gap, row_width)
                } else {
                    detail_row(&label, detail, trailing_gap, row_width)
                };
                let clipped =
                    row.label.width() < label.width() || row.detail.width() < detail.width();
                let mut spans = Vec::with_capacity(7);
                if let Some(cb) = checkbox {
                    spans.push(cb);
                }
                spans.extend(paint_label(row.label));
                if let Some(s) = suffix {
                    spans.push(Span::styled(" ".repeat(suffix_gap), style));
                    spans.push(Span::styled(s.to_string(), theme::dim_style(style, 0.4)));
                }
                spans.push(Span::styled(" ".repeat(row.pad), style));
                spans.push(Span::styled(row.detail, detail_style));
                spans.push(Span::styled(" ".repeat(DETAIL_RIGHT_PAD as usize), style));
                (Line::from(spans), clipped)
            }
            // Nothing cuts a label without a detail, so the row's own edge does.
            None => {
                let checkbox_width = checkbox.as_ref().map_or(0, Span::width);
                let clipped = checkbox_width + label.width() > content_width;
                let mut spans: Vec<Span> = Vec::with_capacity(4);
                if let Some(cb) = checkbox {
                    spans.push(cb);
                }
                spans.extend(paint_label(label));
                if let Some(s) = suffix {
                    spans.push(Span::styled(" ".repeat(suffix_gap), style));
                    spans.push(Span::styled(s.to_string(), theme::dim_style(style, 0.4)));
                }
                (Line::from(spans), clipped)
            }
        };
        if marks {
            let mark = truncate_label(item.mark().unwrap_or_default(), MARK_COLS);
            let fill = content_width.saturating_sub(line.width());
            let mark_fill = MARK_COLS.saturating_sub(mark.width());
            line.spans.extend([
                Span::styled(" ".repeat(fill), style),
                Span::styled(mark, detail_style),
                Span::styled(" ".repeat(mark_fill + usize::from(DETAIL_RIGHT_PAD)), style),
            ]);
        }
        pointer::mark(row_area, PointerShape::Pointer);
        row_hits.push(PickerRowHit {
            area: row_area,
            filtered_index: i,
            item_index: item_idx,
            clipped,
        });
        lines.push(line);
        i += 1;
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_search(frame: &mut Frame, area: Rect, search: &TextField) {
    grab_scope!("list_picker_search", area);
    let chevron = chevron_span();
    let width = usize::from(area.width).saturating_sub(chevron.width());
    let mut line = search.paint(width, &field_styles(input_text_style()), true, "");
    line.spans.insert(0, chevron);
    frame.render_widget(Paragraph::new(line), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::key;
    use crate::components::keybindings::key as kb;
    use caudra_workbench::keys::{Bind, LIST_FIRST, LIST_LAST};
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;
    use test_case::test_case;

    const SECTION_A: &str = "A";
    const SECTION_B: &str = "B";
    const BAR_LOST_THE_PRESS: &str = "the row under the scrollbar took the press";
    const QUERY_UNTOUCHED: &str = "the navigation key edited the filter line";
    const SELECTION_UNTOUCHED: &str = "a caret key moved the list selection";
    const COPY_KEEPS_PICKER: &str = "copying from the search line closed the picker";
    const WORDS: &str = "alpha beta";
    const FIRST_WORD: &str = "alpha ";
    /// More items than the 80x24 test terminal can show, so the bar has a
    /// track to press on.
    const OVERFLOWING_ITEMS: usize = 50;
    /// The columns a modal row gets in a terminal of the usual width.
    const ROW_WIDTH: u16 = 70;
    const SHORT_LABEL: &str = "  hi";
    const SHORT_DETAIL: &str = "2h ago";
    /// A builtin workflow's description, which is longer than the row is wide.
    const LONG_DETAIL: &str =
        "Survey a change, then refute the findings and keep the ones that survive a quorum";
    const SUFFIX: &str = "Anthropic";
    const SUFFIX_GAP: usize = 2;
    const ELLIPSIS: char = '\u{2026}';
    const ONE_RIGHT_EDGE: &str = "every row ends its detail in the same column";
    const ROW_FITS: &str = "a row draws inside the width it was given";
    const LABEL_SURVIVES: &str = "a label short enough to fit is never cut for a detail";
    const DETAIL_GIVES_UP_ITS_TAIL: &str = "a detail too long for the row is cut";
    const LABEL_KEEPS_ITS_BLANK: &str = "a label and a detail never run together";
    const LABEL_KEEPS_ITS_FLOOR: &str = "a label keeps its floor whatever the detail costs";
    const DETAIL_SURVIVES: &str = "a label cut above its floor leaves a fitting detail whole";
    const LABEL_GIVES_UP_ITS_TAIL: &str = "a label too long for the row is cut";
    const ROW_COLOUR: Color = Color::White;
    const FIRST_COLOUR: Color = Color::Red;
    const SECOND_COLOUR: Color = Color::Blue;
    const COLOURED_LABEL: &str = "git status";
    /// Cuts [`COLOURED_LABEL`] inside its second colour.
    const CUT_LABEL_COLS: usize = 8;
    const LABEL_COLOURED: &str = "a label's colours paint exactly the characters they match";
    const OWN_COLOURS_PAINTED: &str = "a row drawn in its own colours paints its label's colours";
    const MARKED_ROW_PLAIN: &str = "a selected or disabled row draws its label in the row's style";
    const TIP_ONLY_WHEN_CUT: &str = "a hovered row offers its whole text exactly when it was cut";
    const TIP_OFF_THE_ROWS: &str = "a pointer that left the rows still offered a tip";
    const BADGE: &str = "bg";
    const TIMING: &str = "ETA ~40s · 1.2s";
    const TIMING_FIRST: &str = "a row's timing comes before its badge and its detail";
    const TIMING_IN_TIP: &str = "a cut row's tip names its timing";

    fn ready_state<T>(p: &ListPicker<T>) -> &State<T> {
        p.state.as_ref().expect("expected open state")
    }

    fn ready_state_mut<T>(p: &mut ListPicker<T>) -> &mut State<T> {
        p.state.as_mut().expect("expected open state")
    }

    fn mouse(kind: MouseEventKind, area: Rect) -> MouseEvent {
        MouseEvent {
            kind,
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn render<T: PickerItem>(picker: &mut ListPicker<T>) -> Buffer {
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                picker.view(frame, frame.area());
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    struct Entry {
        label: String,
        detail: Option<String>,
        spinning: bool,
        mark: Option<&'static str>,
        badge: Option<&'static str>,
        timing: Option<&'static str>,
    }

    impl Entry {
        fn new(label: &str) -> Self {
            Self {
                label: label.into(),
                detail: None,
                spinning: false,
                mark: None,
                badge: None,
                timing: None,
            }
        }
    }

    impl PickerItem for Entry {
        fn label(&self) -> &str {
            &self.label
        }
        fn detail(&self) -> Option<&str> {
            self.detail.as_deref()
        }
        fn badge(&self) -> Option<&str> {
            self.badge
        }
        fn timing(&self) -> Option<String> {
            self.timing.map(str::to_owned)
        }
        fn mark(&self) -> Option<&str> {
            self.mark
        }
        fn is_spinning(&self) -> bool {
            self.spinning
        }
    }

    struct SearchEntry {
        label: &'static str,
        search_text: &'static str,
    }

    impl PickerItem for SearchEntry {
        fn label(&self) -> &str {
            self.label
        }

        fn search_text(&self) -> &str {
            self.search_text
        }
    }

    /// The running-task spinner is drawn here and nowhere else, so this is the
    /// only place that can tell the loop to keep painting it.
    #[test]
    fn a_spinning_item_animates_the_picker() {
        let mut p = ListPicker::new();
        p.open(entries(&["idle task"]), " Test ");
        assert_eq!(p.cadence(), Cadence::IDLE);

        let mut running = Entry::new("running task");
        running.spinning = true;
        p.replace_items(vec![running]);
        assert_eq!(p.cadence(), Cadence::SPINNER);

        p.close();
        assert_eq!(p.cadence(), Cadence::IDLE, "a closed picker draws nothing");
    }

    fn entries(names: &[&str]) -> Vec<Entry> {
        names.iter().map(|n| Entry::new(n)).collect()
    }

    #[test]
    fn select_item_by_uses_visible_row_and_preserves_filter() {
        let mut p = ListPicker::new();
        p.open(entries(&["Alpha", "Beta", "Alpine"]), " Test ");
        p.handle_key(key(KeyCode::Char('a')));
        p.handle_key(key(KeyCode::Char('l')));

        assert!(p.select_item_by(|entry| entry.label == "Alpine"));
        assert_eq!(p.selected_item().unwrap().label, "Alpine");
        assert_eq!(ready_state(&p).search.text(), "al");
        assert!(!p.select_item_by(|entry| entry.label == "Beta"));
        assert_eq!(p.selected_item().unwrap().label, "Alpine");
    }

    #[test]
    fn navigation_wraps_around() {
        let mut p = ListPicker::new();
        p.open(entries(&["A", "B", "C"]), " Test ");

        p.handle_key(key(KeyCode::Up));
        assert_eq!(ready_state(&p).selected, 2);

        p.handle_key(key(KeyCode::Down));
        assert_eq!(ready_state(&p).selected, 0);
    }

    #[test]
    fn page_down_advances_and_clamps() {
        let items: Vec<Entry> = (0..50).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut p = ListPicker::new();
        p.open(items, " Test ");
        ready_state_mut(&mut p).viewport_height = 10;

        p.handle_key(key(KeyCode::PageDown));
        assert_eq!(ready_state(&p).selected, 10);

        for _ in 0..10 {
            p.handle_key(key(KeyCode::PageDown));
        }
        assert_eq!(ready_state(&p).selected, 49);
    }

    #[test]
    fn page_up_retreats_and_clamps() {
        let items: Vec<Entry> = (0..50).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut p = ListPicker::new();
        p.open(items, " Test ");
        let s = ready_state_mut(&mut p);
        s.viewport_height = 10;
        s.selected = 25;

        p.handle_key(key(KeyCode::PageUp));
        assert_eq!(ready_state(&p).selected, 15);

        for _ in 0..5 {
            p.handle_key(key(KeyCode::PageUp));
        }
        assert_eq!(ready_state(&p).selected, 0);
    }

    /// The list takes the text-start chords for its ends, so the query they
    /// would move through has to come back untouched.
    #[test_case(LIST_FIRST, 0  ; "ctrl_home_selects_first")]
    #[test_case(LIST_LAST,  49 ; "ctrl_end_selects_last")]
    fn ctrl_home_and_ctrl_end_reach_the_ends_of_the_list(bind: Bind, expected: usize) {
        let items: Vec<Entry> = (0..50).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut p = ListPicker::new();
        p.open(items, " Test ");
        let s = ready_state_mut(&mut p);
        s.viewport_height = 10;
        s.selected = 25;
        p.handle_key(key(KeyCode::Char('I')));
        ready_state_mut(&mut p).search.set_cursor_offset(0);

        p.handle_key(bind.to_key_event());

        let s = ready_state(&p);
        assert_eq!(s.selected, expected);
        assert_eq!(s.search.text(), "I", "{QUERY_UNTOUCHED}");
        assert_eq!(s.search.cursor_offset(), 0, "{QUERY_UNTOUCHED}");
    }

    #[test]
    fn list_ends_on_an_empty_list_do_nothing() {
        let mut p = ListPicker::new();
        p.open(entries(&["A"]), " Test ");
        p.handle_key(key(KeyCode::Char('z')));
        assert!(ready_state(&p).filtered.is_empty());

        p.handle_key(LIST_FIRST.to_key_event());
        p.handle_key(LIST_LAST.to_key_event());
        assert_eq!(ready_state(&p).selected, 0);
    }

    /// With nothing typed there is no caret to move, so bare `Home` and `End`
    /// take the list to its ends.
    #[test_case(KeyCode::Home, 0  ; "home_selects_first")]
    #[test_case(KeyCode::End,  49 ; "end_selects_last")]
    fn home_and_end_reach_the_list_ends_while_the_search_is_empty(code: KeyCode, expected: usize) {
        let items: Vec<Entry> = (0..50).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut p = ListPicker::new();
        p.open(items, " Test ");
        ready_state_mut(&mut p).selected = 25;

        p.handle_key(key(code));

        assert_eq!(ready_state(&p).selected, expected);
    }

    /// Once something is typed, bare `Home` and `End` belong to the search
    /// line's caret.
    #[test_case(KeyCode::Home, 0                 ; "home_reaches_the_query_start")]
    #[test_case(KeyCode::End,  FIRST_WORD.len()  ; "end_reaches_the_query_end")]
    fn home_and_end_move_the_search_caret(code: KeyCode, expected: usize) {
        let mut p = ListPicker::new();
        p.open(entries(&["alpha 1", "alpha 2"]), " Test ");
        p.handle_paste(FIRST_WORD);
        ready_state_mut(&mut p).search.set_cursor_offset(1);
        p.handle_key(key(KeyCode::Down));

        p.handle_key(key(code));

        let s = ready_state(&p);
        assert_eq!(s.search.cursor_offset(), expected);
        assert_eq!(s.selected, 1, "{SELECTION_UNTOUCHED}");
    }

    #[test]
    fn ctrl_u_pages_like_the_page_keys() {
        let items: Vec<Entry> = (0..50).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut p = ListPicker::new();
        p.open(items, " Test ");
        ready_state_mut(&mut p).viewport_height = 10;

        p.handle_key(key::PAGE_DOWN.to_key_event());
        assert_eq!(ready_state(&p).selected, 10);

        p.handle_key(key::SCROLL_HALF_UP.to_key_event());
        assert_eq!(ready_state(&p).selected, 0);
    }

    #[test]
    fn search_filters_progressively() {
        let mut p = ListPicker::new();
        p.open(entries(&["Alpha", "Beta"]), " Test ");
        assert_eq!(ready_state(&p).filtered, vec![0, 1]);

        p.handle_key(key(KeyCode::Char('a')));
        assert_eq!(ready_state(&p).filtered, vec![0, 1]);

        p.handle_key(key(KeyCode::Char('l')));
        assert_eq!(ready_state(&p).filtered, vec![0]);
    }

    #[test]
    fn search_uses_item_haystack_without_changing_its_label() {
        let mut p = ListPicker::new();
        p.open(
            vec![
                SearchEntry {
                    label: "shared-id",
                    search_text: "shared-id anthropic/shared-id Anthropic Best",
                },
                SearchEntry {
                    label: "shared-id",
                    search_text: "shared-id zai/shared-id Z.AI Fast",
                },
            ],
            " Test ",
        );

        p.handle_paste("zai/shared-id");

        assert_eq!(ready_state(&p).filtered, vec![1]);
        assert_eq!(p.selected_item().unwrap().label(), "shared-id");
    }

    /// Search lines used to hand-roll a keymap that dropped every control
    /// chord, so the editing keys advertised elsewhere did nothing here.
    #[test]
    fn ctrl_w_deletes_the_search_word_and_refilters() {
        let mut p = ListPicker::new();
        p.open(entries(&["Alpha", "Beta"]), " Test ");
        for c in "alx".chars() {
            p.handle_key(key(KeyCode::Char(c)));
        }
        assert!(ready_state(&p).filtered.is_empty());

        p.handle_key(kb::DELETE_WORD.to_key_event());
        assert_eq!(ready_state(&p).search.text(), "");
        assert_eq!(ready_state(&p).filtered, vec![0, 1]);
    }

    /// Word stops are the editor's: a word and the blank that follows it.
    #[test_case(KeyCode::Left,  WORDS.len() ; "ctrl_left")]
    #[test_case(KeyCode::Right, 0           ; "ctrl_right")]
    fn ctrl_arrows_move_the_search_caret_by_word(code: KeyCode, from: usize) {
        let mut p = ListPicker::new();
        p.open(entries(&["Alpha"]), " Test ");
        p.handle_paste(WORDS);
        ready_state_mut(&mut p).search.set_cursor_offset(from);
        p.handle_key(KeyEvent::new(code, KeyModifiers::CONTROL));
        assert_eq!(ready_state(&p).search.cursor_offset(), FIRST_WORD.len());
    }

    #[test]
    fn fuzzy_search_with_nucleo_matcher() {
        let mut p = ListPicker::new();
        p.open(
            entries(&["claude-sonnet", "claude-opus", "gemini-pro", "gpt-4"]),
            " Test ",
        );

        // Test fuzzy matching - should find "claude-sonnet" with "clu"
        p.handle_key(key(KeyCode::Char('c')));
        p.handle_key(key(KeyCode::Char('l')));
        p.handle_key(key(KeyCode::Char('u')));
        let filtered = ready_state(&p).filtered.clone();
        assert!(filtered.contains(&0)); // claude-sonnet should match
        assert!(filtered.contains(&1)); // claude-opus should match

        // Test that non-matching items are filtered out
        p.close();
        p.open(entries(&["claude-sonnet", "gemini-pro", "gpt-4"]), " Test ");
        p.handle_key(key(KeyCode::Char('c')));
        p.handle_key(key(KeyCode::Char('l')));
        p.handle_key(key(KeyCode::Char('u')));
        let filtered = ready_state(&p).filtered.clone();
        assert_eq!(filtered, vec![0]); // only claude-sonnet should match
    }

    #[test]
    fn enter_returns_selected_item() {
        let mut p = ListPicker::new();
        p.open(entries(&["A", "B", "C"]), " Test ");
        p.handle_key(key(KeyCode::Down));

        let action = p.handle_key(key(KeyCode::Enter));
        assert!(matches!(action, PickerAction::Select(ref e) if e.label == "B"));
        assert!(!p.is_open());
    }

    #[test]
    fn clicking_item_returns_it() {
        let mut picker = ListPicker::new();
        picker.open(entries(&["A", "B", "C"]), " Test ");
        render(&mut picker);
        let hit = ready_state(&picker).row_hits[1];

        assert!(matches!(
            picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), hit.area)),
            PickerAction::Consumed
        ));
        let action = picker.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), hit.area));

        assert!(matches!(action, PickerAction::Select(ref entry) if entry.label == "B"));
        assert!(!picker.is_open());
    }

    #[test]
    fn hovering_item_moves_visible_selection() {
        let mut picker = ListPicker::new();
        picker.open(entries(&["A", "B", "C"]), " Test ");
        render(&mut picker);
        let hit = ready_state(&picker).row_hits[2];

        picker.handle_mouse(mouse(MouseEventKind::Moved, hit.area));

        assert_eq!(ready_state(&picker).selected, 2);
    }

    /// The tip a single-row picker offers with the pointer moved to `at` its
    /// row, and the row.
    fn hovered_tip(entry: Entry, at: fn(Rect) -> Rect) -> (Option<Tip>, Rect) {
        let mut picker = ListPicker::new();
        picker.open(vec![entry], " Test ");
        render(&mut picker);
        let row = ready_state(&picker).row_hits[0].area;
        picker.handle_mouse(mouse(MouseEventKind::Moved, at(row)));
        (picker.tooltip(), row)
    }

    #[test_case(LONG_DETAIL, None, Some(LONG_DETAIL.to_owned()); "label_past_the_edge")]
    #[test_case(SUFFIX, Some(LONG_DETAIL), Some(format!("{SUFFIX}\n{LONG_DETAIL}")); "detail_cut")]
    #[test_case(SUFFIX, Some(SHORT_DETAIL), None; "row_that_fits")]
    fn a_hovered_row_offers_its_whole_text_only_when_cut(
        label: &str,
        detail: Option<&str>,
        expected: Option<String>,
    ) {
        let entry = Entry {
            detail: detail.map(str::to_owned),
            ..Entry::new(label)
        };
        let (tip, _) = hovered_tip(entry, |row| row);
        assert_eq!(tip.map(|tip| tip.text), expected, "{TIP_ONLY_WHEN_CUT}");
    }

    #[test_case(Some(BADGE), &[TIMING, BADGE, SHORT_DETAIL]; "badged")]
    #[test_case(None, &[TIMING, SHORT_DETAIL]; "unbadged")]
    fn a_row_draws_its_timing_before_its_badge_and_detail(
        badge: Option<&'static str>,
        order: &[&str],
    ) {
        let entry = Entry {
            detail: Some(SHORT_DETAIL.to_owned()),
            badge,
            timing: Some(TIMING),
            ..Entry::new(LONG_DETAIL)
        };
        let mut picker = ListPicker::new();
        picker.open(vec![entry], " Test ");
        let buffer = render(&mut picker);
        let hit = &ready_state(&picker).row_hits[0];
        let row: String = (hit.area.left()..hit.area.right())
            .map(|x| buffer[(x, hit.area.y)].symbol())
            .collect();
        let at: Vec<usize> = order
            .iter()
            .map(|part| row.find(part).unwrap_or_else(|| panic!("{part}: {row}")))
            .collect();
        assert!(at.is_sorted(), "{TIMING_FIRST}: {row}");
        let (tip, _) = hovered_tip(
            Entry {
                badge,
                timing: Some(TIMING),
                ..Entry::new(LONG_DETAIL)
            },
            |row| row,
        );
        assert!(
            tip.is_some_and(|tip| tip.text.contains(TIMING)),
            "{TIMING_IN_TIP}"
        );
    }

    /// Marks line up whether a row has a detail or not, and a row without a
    /// mark keeps its detail where a marked row puts it.
    #[test]
    fn marks_share_one_column_and_leave_details_aligned() {
        const MARK: &str = "*";
        let detailed = |label: &str, mark| Entry {
            detail: Some(SHORT_DETAIL.to_owned()),
            mark,
            ..Entry::new(label)
        };
        let mut picker = ListPicker::new().with_marks();
        picker.open(
            vec![
                detailed("marked", Some(MARK)),
                detailed("plain", None),
                Entry {
                    mark: Some(MARK),
                    ..Entry::new("bare")
                },
            ],
            " Test ",
        );
        let buffer = render(&mut picker);
        let rows: Vec<String> = ready_state(&picker)
            .row_hits
            .iter()
            .map(|hit| {
                (hit.area.left()..hit.area.right())
                    .map(|x| buffer[(x, hit.area.y)].symbol())
                    .collect()
            })
            .collect();
        let mark_at = |row: &str| row.chars().rev().nth(usize::from(DETAIL_RIGHT_PAD));
        let detail_end = |row: &str| row.rfind(SHORT_DETAIL).map(|at| at + SHORT_DETAIL.len());

        assert_eq!(mark_at(&rows[0]), MARK.chars().next());
        assert_eq!(mark_at(&rows[1]), Some(' '));
        assert_eq!(mark_at(&rows[2]), MARK.chars().next());
        assert_eq!(detail_end(&rows[0]), detail_end(&rows[1]));
    }

    #[test]
    fn a_hovered_cut_row_hangs_its_tip_from_the_row() {
        let (tip, row) = hovered_tip(Entry::new(LONG_DETAIL), |row| row);
        let tip = tip.expect(TIP_ONLY_WHEN_CUT);
        assert_eq!(tip.key, TipKey::Row(row));
        assert_eq!(tip.anchor, Anchor::Area(row));
    }

    #[test_case(|row| Rect { y: row.y - 1, ..row }; "above_the_rows")]
    #[test_case(|_| Rect::default(); "outside_the_popup")]
    fn moving_off_the_rows_offers_no_tip(at: fn(Rect) -> Rect) {
        let (tip, _) = hovered_tip(Entry::new(LONG_DETAIL), at);
        assert_eq!(tip, None, "{TIP_OFF_THE_ROWS}");
    }

    #[test]
    fn a_key_takes_the_tip_away() {
        let mut picker = ListPicker::new();
        picker.open(vec![Entry::new(LONG_DETAIL)], " Test ");
        render(&mut picker);
        let row = ready_state(&picker).row_hits[0].area;
        picker.handle_mouse(mouse(MouseEventKind::Moved, row));
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(picker.tooltip(), None, "{TIP_OFF_THE_ROWS}");
    }

    #[test]
    fn mouse_release_on_another_item_does_not_select() {
        let mut picker = ListPicker::new();
        picker.open(entries(&["A", "B"]), " Test ");
        render(&mut picker);
        let first = ready_state(&picker).row_hits[0];
        let second = ready_state(&picker).row_hits[1];

        picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), first.area));
        let action = picker.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), second.area));

        assert!(matches!(action, PickerAction::Consumed));
        assert!(picker.is_open());
    }

    #[test_case(false; "centred_popup")]
    #[test_case(true; "docked_column")]
    fn docked_lists_fill_their_column_from_the_top(docked: bool) {
        let mut picker = ListPicker::new();
        if docked {
            picker = picker.docked();
        }
        picker.open(entries(&["A", "B"]), " Test ");
        let buffer = render(&mut picker);
        let state = ready_state(&picker);
        let first_row = state.row_hits[0].area.y;
        if docked {
            assert_eq!(state.popup_area.height, buffer.area.height);
            assert_eq!(first_row, buffer.area.y + 1);
        } else {
            assert!(state.popup_area.height < buffer.area.height);
            assert!(first_row > buffer.area.y + 1);
        }
    }

    /// A highlighted row is painted over the bar's column, so the bar has to
    /// be offered the press before the row beneath it takes it.
    #[test]
    fn pressing_the_scrollbar_scrolls_instead_of_selecting() {
        let labels: Vec<String> = (0..OVERFLOWING_ITEMS)
            .map(|i| format!("item {i}"))
            .collect();
        let mut picker = ListPicker::new();
        picker.open(labels, " Test ");
        render(&mut picker);
        let last = *ready_state(&picker).row_hits.last().unwrap();
        let bar = Rect::new(last.area.right() - 1, last.area.y, 1, 1);

        picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar));

        let state = ready_state(&picker);
        assert_eq!(
            state.scroll_offset,
            OVERFLOWING_ITEMS - state.viewport_height,
            "{BAR_LOST_THE_PRESS}"
        );
        assert!(state.mouse_down.is_none(), "{BAR_LOST_THE_PRESS}");
    }

    #[test]
    fn filtering_invalidates_rendered_mouse_rows() {
        let mut picker = ListPicker::new();
        picker.open(entries(&["Alpha", "Beta"]), " Test ");
        render(&mut picker);
        let stale = ready_state(&picker).row_hits[0];

        picker.handle_key(key(KeyCode::Char('z')));
        picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), stale.area));
        let action = picker.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), stale.area));

        assert!(matches!(action, PickerAction::Consumed));
        assert!(picker.is_open());
    }

    #[test]
    fn scrolling_invalidates_rendered_mouse_rows() {
        let items: Vec<Entry> = (0..30).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut picker = ListPicker::new();
        picker.open(items, " Test ");
        render(&mut picker);
        let stale = ready_state(&picker).row_hits[0];

        picker.scroll(-3);
        picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), stale.area));
        let action = picker.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), stale.area));

        assert!(matches!(action, PickerAction::Consumed));
        assert!(picker.is_open());
    }

    #[test]
    fn wheel_scroll_survives_repaint_after_hovering_item() {
        let items: Vec<Entry> = (0..30).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut picker = ListPicker::new();
        picker.open(items, " Test ");
        render(&mut picker);

        let hovered = ready_state(&picker).row_hits[5];
        picker.handle_mouse(mouse(MouseEventKind::Moved, hovered.area));
        picker.scroll(-100);
        let bottom_offset = ready_state(&picker).scroll_offset;
        render(&mut picker);

        let state = ready_state(&picker);
        assert_eq!(state.scroll_offset, bottom_offset);
        assert_eq!(state.selected, hovered.filtered_index);
        assert_eq!(state.row_hits.last().map(|hit| hit.item_index), Some(29));

        let hovered = state.row_hits[state.row_hits.len() / 2];
        picker.handle_mouse(mouse(MouseEventKind::Moved, hovered.area));
        picker.scroll(100);
        render(&mut picker);

        let state = ready_state(&picker);
        assert_eq!(state.scroll_offset, 0);
        assert_eq!(state.selected, hovered.filtered_index);
        assert_eq!(state.row_hits.first().map(|hit| hit.item_index), Some(0));
    }

    #[test_case(key(KeyCode::Esc) ; "esc_returns_close")]
    #[test_case(kb::QUIT.to_key_event() ; "ctrl_c_returns_close")]
    fn cancel_returns_close(cancel_key: KeyEvent) {
        let mut p = ListPicker::new();
        p.open(entries(&["A", "B"]), " Test ");

        let action = p.handle_key(cancel_key);
        assert!(matches!(action, PickerAction::Close));
        assert!(!p.is_open());
    }

    /// With a selection in the search line, `Ctrl+C` copies it and the picker
    /// stays; `Shift+Delete` cuts it and refilters.
    #[test_case(kb::QUIT.to_key_event(), WORDS, &[] ; "ctrl_c_copies")]
    #[test_case(kb::CUT.to_key_event(), "", &[0, 1] ; "shift_delete_cuts")]
    fn clipboard_chords_hand_the_selection_back(chord: KeyEvent, left: &str, filtered: &[usize]) {
        let mut p = ListPicker::new();
        p.open(entries(&["Alpha", "Beta"]), " Test ");
        p.handle_paste(WORDS);
        p.handle_key(kb::SELECT_ALL.to_key_event());

        let action = p.handle_key(chord);

        assert!(matches!(action, PickerAction::Copy(ref text) if text == WORDS));
        assert!(p.is_open(), "{COPY_KEEPS_PICKER}");
        assert_eq!(p.search_text(), left);
        assert_eq!(ready_state(&p).filtered, filtered);
    }

    #[test]
    fn enter_on_empty_results_consumed() {
        let mut p = ListPicker::new();
        p.open(entries(&["Alpha"]), " Test ");
        p.handle_key(key(KeyCode::Char('z')));

        let action = p.handle_key(key(KeyCode::Enter));
        assert!(matches!(action, PickerAction::Consumed));
    }

    #[test_case(0, -3, 3  ; "scroll_down")]
    #[test_case(0, 100, 0  ; "clamp_at_top")]
    #[test_case(5, 3, 2    ; "scroll_up")]
    #[test_case(0, -100, 20 ; "clamp_at_bottom")]
    fn scroll_bounds(initial: usize, delta: i32, expected: usize) {
        let items: Vec<Entry> = (0..30).map(|i| Entry::new(&format!("Item {i}"))).collect();
        let mut p = ListPicker::new();
        p.open(items, " Test ");
        let s = ready_state_mut(&mut p);
        s.viewport_height = 10;
        s.scroll_offset = initial;

        p.scroll(delta);
        assert_eq!(ready_state(&p).scroll_offset, expected);
    }

    #[test]
    fn ctrl_w_deletes_word() {
        let mut p = ListPicker::new();
        p.open(entries(&["A", "B"]), " Test ");
        p.handle_key(key(KeyCode::Char('h')));
        p.handle_key(key(KeyCode::Char('i')));
        assert_eq!(ready_state(&p).search.text(), "hi");

        p.handle_key(kb::DELETE_WORD.to_key_event());
        assert_eq!(ready_state(&p).search.text(), "");
    }

    struct SectionEntry {
        label: String,
        section: Option<&'static str>,
    }

    impl PickerItem for SectionEntry {
        fn label(&self) -> &str {
            &self.label
        }
        fn section(&self) -> Option<&str> {
            self.section
        }
    }

    fn sectioned(label: &str, section: Option<&'static str>) -> SectionEntry {
        SectionEntry {
            label: label.into(),
            section,
        }
    }

    fn labels(p: &ListPicker<SectionEntry>) -> Vec<&str> {
        let s = ready_state(p);
        s.filtered.iter().map(|&i| s.items[i].label()).collect()
    }

    fn search(p: &mut ListPicker<SectionEntry>, query: &str) {
        for c in query.chars() {
            p.handle_key(key(KeyCode::Char(c)));
        }
    }

    /// The other pickers carry meaning in their item order, so ranking has to
    /// stay opt-in. `zview` scores worse than `view` yet is supplied first.
    #[test]
    fn source_order_is_kept_without_relevance_order() {
        let mut p = ListPicker::new();
        p.open(
            vec![
                sectioned("zview", Some(SECTION_A)),
                sectioned("view", Some(SECTION_A)),
            ],
            " Test ",
        );
        search(&mut p, "view");
        assert_eq!(labels(&p), vec!["zview", "view"]);
    }

    #[test]
    fn relevance_order_puts_the_better_match_first() {
        let mut p = ListPicker::new().with_relevance_order();
        p.open(
            vec![
                sectioned("zview", Some(SECTION_A)),
                sectioned("view", Some(SECTION_A)),
            ],
            " Test ",
        );
        search(&mut p, "view");
        assert_eq!(labels(&p), vec!["view", "zview"]);
    }

    /// Headers are only legible while every member of a section is adjacent,
    /// so ranking may reorder sections but never interleave them.
    #[test]
    fn relevance_order_keeps_sections_contiguous() {
        let mut p = ListPicker::new().with_relevance_order();
        p.open(
            vec![
                sectioned("zzview", Some(SECTION_A)),
                sectioned("view", Some(SECTION_B)),
                sectioned("vieww", Some(SECTION_A)),
                sectioned("zview", Some(SECTION_B)),
            ],
            " Test ",
        );
        search(&mut p, "view");

        let s = ready_state(&p);
        let sections: Vec<Option<&str>> =
            s.filtered.iter().map(|&i| s.items[i].section()).collect();
        let mut seen: Vec<Option<&str>> = Vec::new();
        for section in &sections {
            if seen.last() != Some(section) {
                assert!(
                    !seen.contains(section),
                    "section {section:?} was split: {sections:?}"
                );
                seen.push(*section);
            }
        }
    }

    /// Only B holds a match on the first character, so B is promoted even
    /// though A supplied the earlier items. Within each section the members
    /// sort by their own score, and A's equal scores keep the supplied order.
    #[test]
    fn relevance_order_ranks_sections_by_their_best_member() {
        let mut p = ListPicker::new().with_relevance_order();
        p.open(
            vec![
                sectioned("zview", Some(SECTION_A)),
                sectioned("xxxxview", Some(SECTION_A)),
                sectioned("preview", Some(SECTION_B)),
                sectioned("view", Some(SECTION_B)),
            ],
            " Test ",
        );
        search(&mut p, "view");
        assert_eq!(labels(&p), vec!["view", "preview", "zview", "xxxxview"]);
    }

    /// The model picker lists a model twice, once under `Recent`. Identical
    /// labels score identically, so only the supplied order can separate them.
    #[test]
    fn relevance_order_breaks_score_ties_by_original_index() {
        let mut p = ListPicker::new().with_relevance_order();
        p.open(
            vec![
                sectioned("view", Some(SECTION_A)),
                sectioned("view", Some(SECTION_A)),
                sectioned("view", Some(SECTION_A)),
            ],
            " Test ",
        );
        search(&mut p, "view");
        assert_eq!(ready_state(&p).filtered, vec![0, 1, 2]);
    }

    /// `section_gap` treats a section-less row as ending the run, so the next
    /// sectioned row re-emits its header. `render_list` has to agree or every
    /// consumer of `visual_rows_in_range` scrolls against the wrong height.
    #[test]
    fn a_section_repeats_its_header_after_a_sectionless_row() {
        let items = vec![
            sectioned("a1", Some(SECTION_A)),
            sectioned("loose", None),
            sectioned("a2", Some(SECTION_A)),
        ];
        let filtered: Vec<usize> = (0..items.len()).collect();
        assert_eq!(
            visual_rows_in_range(&filtered, &items, 0, items.len()),
            6,
            "3 items + first header + blank + repeated header"
        );

        let mut p = ListPicker::new();
        p.open(items, " Test ");
        let backend = ratatui::backend::TestBackend::new(60, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                p.view(f, f.area());
            })
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_eq!(
            text.matches(SECTION_A).count(),
            2,
            "header should be redrawn after the section-less row"
        );
    }

    fn section_entries() -> Vec<SectionEntry> {
        vec![
            sectioned("a1", Some(SECTION_A)),
            sectioned("a2", Some(SECTION_A)),
            sectioned("b1", Some(SECTION_B)),
        ]
    }

    #[test]
    fn section_headers_counted_in_visual_rows() {
        let items = section_entries();
        let filtered: Vec<usize> = (0..items.len()).collect();
        let rows = visual_rows_in_range(&filtered, &items, 0, items.len());
        assert_eq!(rows, 6);
    }

    #[test]
    fn section_navigation_accounts_for_headers() {
        let mut p = ListPicker::new();
        p.open(section_entries(), " Test ");
        let s = ready_state_mut(&mut p);
        s.viewport_height = 3;

        s.selected = 2;
        s.ensure_visible();
        assert_eq!(s.scroll_offset, 2);
    }

    #[test]
    fn section_headers_are_not_clickable() {
        let mut picker = ListPicker::new();
        picker.open(section_entries(), " Test ");
        render(&mut picker);
        let first_item = ready_state(&picker).row_hits[0].area;
        let header = Rect::new(first_item.x, first_item.y - 1, first_item.width, 1);

        picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), header));
        let action = picker.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), header));

        assert!(matches!(action, PickerAction::Consumed));
        assert!(picker.is_open());
    }

    #[test]
    fn filtering_clamps_scroll_offset_to_the_selection() {
        let mut p = ListPicker::new();
        let items: Vec<Entry> = (0..20).map(|i| Entry::new(&format!("Item {i}"))).collect();
        p.open(items, " Test ");
        let s = ready_state_mut(&mut p);
        s.viewport_height = 10;
        s.scroll_offset = 10;
        s.selected = 15;

        s.search.insert_text("0");
        s.update_search_and_clamp();
        assert_eq!(s.scroll_offset, 0);
    }

    #[test]
    fn toggle_mode_enter_flips_enabled() {
        let mut p = ListPicker::new();
        p.open_selectively_toggleable(
            entries(&["A", "B"]),
            vec![true, true],
            vec![true, true],
            " Test ",
        );
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(matches!(action, PickerAction::Toggle(0, false)));
        assert!(p.is_open());
    }

    #[test]
    fn toggle_mode_search_targets_correct_item() {
        let mut p = ListPicker::new();
        p.open_selectively_toggleable(
            entries(&["Alpha", "Beta"]),
            vec![true, true],
            vec![true, true],
            " Test ",
        );
        p.handle_key(key(KeyCode::Char('b')));
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(matches!(action, PickerAction::Toggle(1, false)));
    }

    #[test_case("short", 10 => "short" ; "no_truncation_needed")]
    #[test_case("abcdefghijklmno", 10 => "abcdefghi\u{2026}" ; "long_ascii_truncated")]
    #[test_case("ab\u{4e16}\u{754c}cde", 6 => "ab\u{4e16}\u{2026}" ; "wide_chars_truncated")]
    #[test_case("long", 0 => "" ; "zero_width_is_empty")]
    fn truncate_label_cases(label: &str, max_width: usize) -> String {
        truncate_label(label, max_width)
    }

    /// Where a row's detail ends, in the columns the row draws it in.
    fn end_column(row: &DetailRow, trailing_gap: usize) -> usize {
        row.label.width() + trailing_gap + row.pad + row.detail.width() + DETAIL_RIGHT_PAD as usize
    }

    #[test]
    fn a_detail_ends_in_the_same_column_whatever_the_label_costs() {
        let long = "  ".to_string() + "x".repeat(60).as_str();

        for trailing in [0, SUFFIX_GAP + SUFFIX.width()] {
            let wide = detail_row(&long, SHORT_DETAIL, trailing, ROW_WIDTH);
            let narrow = detail_row(SHORT_LABEL, SHORT_DETAIL, trailing, ROW_WIDTH);

            assert_eq!(
                end_column(&wide, trailing),
                end_column(&narrow, trailing),
                "{ONE_RIGHT_EDGE}"
            );
            assert!(
                end_column(&wide, trailing) <= usize::from(ROW_WIDTH),
                "{ROW_FITS}"
            );
        }
    }

    /// A workflow description is longer than the modal is wide, and a row that
    /// spent every column on it showed no name at all: the run the reader came
    /// to pick was invisible.
    #[test]
    fn a_detail_longer_than_the_row_gives_up_its_tail_not_the_label() {
        let row = detail_row(SHORT_LABEL, LONG_DETAIL, 0, ROW_WIDTH);

        assert_eq!(row.label, SHORT_LABEL, "{LABEL_SURVIVES}");
        assert!(row.detail.ends_with(ELLIPSIS), "{DETAIL_GIVES_UP_ITS_TAIL}");
        assert!(row.pad >= LABEL_DETAIL_GAP, "{LABEL_KEEPS_ITS_BLANK}");
        assert!(end_column(&row, 0) <= usize::from(ROW_WIDTH), "{ROW_FITS}");
    }

    /// A long label pays for the blank before the detail too: a rule's
    /// `this conversation  you` once lost its last letter beside a long
    /// command.
    #[test]
    fn a_cut_label_pays_for_the_blank_before_its_detail() {
        let long = "  ".to_string() + "x".repeat(60).as_str();

        let row = detail_row(&long, SHORT_DETAIL, 0, ROW_WIDTH);

        assert_eq!(row.detail, SHORT_DETAIL, "{DETAIL_SURVIVES}");
        assert!(row.label.ends_with(ELLIPSIS), "{LABEL_GIVES_UP_ITS_TAIL}");
        assert!(row.pad >= LABEL_DETAIL_GAP, "{LABEL_KEEPS_ITS_BLANK}");
    }

    /// A label past the floor is cut, because the detail cannot pay for more
    /// than the row has.
    #[test]
    fn a_long_label_and_a_long_detail_both_give_up_their_tails() {
        let long_label = "  ".to_string() + "x".repeat(60).as_str();

        let row = detail_row(&long_label, LONG_DETAIL, 0, ROW_WIDTH);

        assert_eq!(row.label.width(), LABEL_MIN_COLS, "{LABEL_KEEPS_ITS_FLOOR}");
        assert!(row.detail.ends_with(ELLIPSIS), "{DETAIL_GIVES_UP_ITS_TAIL}");
        assert!(end_column(&row, 0) <= usize::from(ROW_WIDTH), "{ROW_FITS}");
    }

    fn label_colours() -> Vec<Span<'static>> {
        vec![
            Span::styled("git", Style::new().fg(FIRST_COLOUR)),
            Span::styled(" status", Style::new().fg(SECOND_COLOUR)),
        ]
    }

    #[test_case(usize::MAX, 2, &[("  ", ROW_COLOUR), ("git", FIRST_COLOUR), (" status", SECOND_COLOUR)]; "whole_label")]
    #[test_case(CUT_LABEL_COLS, 2, &[("  ", ROW_COLOUR), ("git", FIRST_COLOUR), (" s", SECOND_COLOUR), ("\u{2026}", ROW_COLOUR)]; "truncated_label")]
    #[test_case(usize::MAX, 1, &[("  ", ROW_COLOUR), ("git", FIRST_COLOUR), (" status", ROW_COLOUR)]; "colours_stop_short")]
    fn a_painted_label_colours_only_what_its_colours_match(
        width: usize,
        colours: usize,
        expected: &[(&str, Color)],
    ) {
        let label = truncate_label(&format!("{LABEL_INDENT}{COLOURED_LABEL}"), width);
        let painted = painted_label(
            label,
            &label_colours()[..colours],
            Style::new().fg(ROW_COLOUR),
        );
        let drawn: Vec<_> = painted
            .iter()
            .map(|span| (span.content.as_ref(), span.style.fg))
            .collect();
        let expected: Vec<_> = expected
            .iter()
            .map(|&(text, colour)| (text, Some(colour)))
            .collect();
        assert_eq!(drawn, expected, "{LABEL_COLOURED}");
    }

    struct ColouredEntry {
        disabled: bool,
    }

    impl PickerItem for ColouredEntry {
        fn label(&self) -> &str {
            COLOURED_LABEL
        }
        fn label_colours(&self) -> Option<Vec<Span<'static>>> {
            Some(label_colours())
        }
        fn is_disabled(&self) -> bool {
            self.disabled
        }
    }

    /// The first row is selected and the last disabled, so only the middle one
    /// is drawn in its own colours.
    #[test]
    fn only_a_row_drawn_in_its_own_colours_paints_its_label() {
        let mut picker = ListPicker::new();
        picker.open(
            [false, false, true]
                .map(|disabled| ColouredEntry { disabled })
                .into(),
            " Test ",
        );
        let buffer = render(&mut picker);
        let rows = &ready_state(&picker).row_hits;
        let colour = |row: usize, column: usize| {
            let area = rows[row].area;
            buffer[(area.x + column as u16, area.y)].fg
        };
        let label_start = LABEL_INDENT.len();

        assert_eq!(
            colour(1, label_start),
            FIRST_COLOUR,
            "{OWN_COLOURS_PAINTED}"
        );
        for row in [0, 2] {
            assert_eq!(
                colour(row, label_start),
                colour(row, 0),
                "{MARKED_ROW_PLAIN}"
            );
        }
    }
}
