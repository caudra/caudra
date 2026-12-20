//! Alacritty's terminal emulator for the Caudra Android app, exposed to Kotlin with UniFFI.
//!
//! The app feeds it a remote shell's output and sends the replies it returns back to that shell. It never
//! opens a local PTY.

mod events;
mod render;
#[cfg(test)]
mod tests;
mod theme;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{Config, Osc52, Term, TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::Processor;
use thiserror::Error;

use crate::events::{ClipboardReply, EventQueue};
use crate::theme::Palette;

pub use crate::events::{ClipboardTarget, TerminalEvent};
pub use crate::render::{Cursor, CursorShape, Frame, FrameLine, TextRun, Underline};
pub use crate::theme::{Theme, default_theme};

uniffi::setup_scaffolding!();

const MAX_COLUMNS: u16 = 1000;
const MAX_ROWS: u16 = 500;
const MAX_SCROLLBACK_LINES: u32 = 100_000;
const BRACKETED_PASTE_START: &str = "\x1b[200~";
const BRACKETED_PASTE_END: &str = "\x1b[201~";
const BRACKETED_PASTE_STRIPPED: [char; 2] = ['\x1b', '\x03'];
const FOCUS_IN: &[u8] = b"\x1b[I";
const FOCUS_OUT: &[u8] = b"\x1b[O";
const KITTY_FLAGS: [(TermMode, u8); 5] = [
    (TermMode::DISAMBIGUATE_ESC_CODES, 1),
    (TermMode::REPORT_EVENT_TYPES, 2),
    (TermMode::REPORT_ALTERNATE_KEYS, 4),
    (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
    (TermMode::REPORT_ASSOCIATED_TEXT, 16),
];

#[derive(Debug, Clone, PartialEq, Eq, Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum TerminalError {
    #[error("{0}")]
    InvalidSize(String),
    #[error("{0}")]
    InvalidTheme(String),
    #[error("{0}")]
    InvalidScrollback(String),
}

/// The grid in cells, and one cell's size in pixels, which answers a program's pixel-size query (CSI 14 t).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
    pub cell_width_px: u16,
    pub cell_height_px: u16,
}

impl TerminalSize {
    fn validated(self) -> Result<Self, TerminalError> {
        if (1..=MAX_COLUMNS).contains(&self.columns) && (1..=MAX_ROWS).contains(&self.rows) {
            Ok(self)
        } else {
            Err(TerminalError::InvalidSize(format!(
                "a terminal of {}x{} cells is outside 1..={MAX_COLUMNS} columns and 1..={MAX_ROWS} rows",
                self.columns, self.rows
            )))
        }
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }

    fn columns(&self) -> usize {
        usize::from(self.columns)
    }
}

/// Which OSC 52 clipboard requests a remote program may make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ClipboardPolicy {
    Disabled,
    CopyOnly,
    PasteOnly,
    CopyPaste,
}

impl From<ClipboardPolicy> for Osc52 {
    fn from(policy: ClipboardPolicy) -> Self {
        match policy {
            ClipboardPolicy::Disabled => Osc52::Disabled,
            ClipboardPolicy::CopyOnly => Osc52::OnlyCopy,
            ClipboardPolicy::PasteOnly => Osc52::OnlyPaste,
            ClipboardPolicy::CopyPaste => Osc52::CopyPaste,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TerminalConfig {
    pub size: TerminalSize,
    pub scrollback_lines: u32,
    pub theme: Theme,
    pub clipboard: ClipboardPolicy,
    /// Let programs turn on the kitty keyboard protocol.
    pub kitty_keyboard: bool,
}

/// Lines move the view by `delta` lines, positive into the scrollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ScrollAction {
    Lines { delta: i32 },
    PageUp,
    PageDown,
    Top,
    Bottom,
}

impl From<ScrollAction> for Scroll {
    fn from(action: ScrollAction) -> Self {
        match action {
            ScrollAction::Lines { delta } => Scroll::Delta(delta),
            ScrollAction::PageUp => Scroll::PageUp,
            ScrollAction::PageDown => Scroll::PageDown,
            ScrollAction::Top => Scroll::Top,
            ScrollAction::Bottom => Scroll::Bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MouseMode {
    None,
    Click,
    Drag,
    Motion,
}

/// The modes remote programs set, which decide how the app encodes keys, mouse, and paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TerminalModes {
    pub show_cursor: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub mouse: MouseMode,
    pub sgr_mouse: bool,
    pub utf8_mouse: bool,
    pub focus_in_out: bool,
    pub alt_screen: bool,
    pub alternate_scroll: bool,
    pub line_wrap: bool,
    pub line_feed_new_line: bool,
    pub insert: bool,
    pub origin: bool,
    pub urgency_hints: bool,
    /// The kitty keyboard protocol flags in force, as the protocol numbers them (1, 2, 4, 8, 16).
    pub kitty_keyboard: u8,
}

impl From<TermMode> for TerminalModes {
    fn from(mode: TermMode) -> Self {
        let mouse = if mode.contains(TermMode::MOUSE_MOTION) {
            MouseMode::Motion
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            MouseMode::Drag
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            MouseMode::Click
        } else {
            MouseMode::None
        };
        Self {
            show_cursor: mode.contains(TermMode::SHOW_CURSOR),
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse,
            sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
            utf8_mouse: mode.contains(TermMode::UTF8_MOUSE),
            focus_in_out: mode.contains(TermMode::FOCUS_IN_OUT),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
            line_wrap: mode.contains(TermMode::LINE_WRAP),
            line_feed_new_line: mode.contains(TermMode::LINE_FEED_NEW_LINE),
            insert: mode.contains(TermMode::INSERT),
            origin: mode.contains(TermMode::ORIGIN),
            urgency_hints: mode.contains(TermMode::URGENCY_HINTS),
            kitty_keyboard: KITTY_FLAGS
                .iter()
                .filter(|(flag, _)| mode.contains(*flag))
                .fold(0, |bits, (_, bit)| bits | bit),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SelectionKind {
    Simple,
    Block,
    Semantic,
    Lines,
}

impl From<SelectionKind> for SelectionType {
    fn from(kind: SelectionKind) -> Self {
        match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Block => SelectionType::Block,
            SelectionKind::Semantic => SelectionType::Semantic,
            SelectionKind::Lines => SelectionType::Lines,
        }
    }
}

/// Which half of a cell a touch landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CellSide {
    Left,
    Right,
}

impl From<CellSide> for Side {
    fn from(side: CellSide) -> Self {
        match side {
            CellSide::Left => Side::Left,
            CellSide::Right => Side::Right,
        }
    }
}

struct State {
    term: Term<EventQueue>,
    parser: Processor,
    events: EventQueue,
    size: TerminalSize,
    palette: Palette,
    pending_clipboard_load: Option<ClipboardReply>,
    title: Option<String>,
    full_redraw: bool,
}

impl State {
    fn stop_expired_sync(&mut self) {
        let expired = self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|deadline| deadline <= Instant::now());
        if expired {
            self.parser.stop_sync(&mut self.term);
        }
    }

    fn point(&self, row: u16, column: u16) -> Point {
        let row = usize::from(row).min(self.term.screen_lines() - 1);
        let column = usize::from(column).min(self.term.columns() - 1);
        viewport_to_point(
            self.term.grid().display_offset(),
            Point::new(row, Column(column)),
        )
    }
}

/// One terminal screen with its scrollback. Every method is safe to call from any thread.
#[derive(uniffi::Object)]
pub struct TerminalEmulator {
    state: Mutex<State>,
}

impl TerminalEmulator {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[uniffi::export]
impl TerminalEmulator {
    #[uniffi::constructor]
    pub fn new(config: TerminalConfig) -> Result<Arc<Self>, TerminalError> {
        let size = config.size.validated()?;
        if config.scrollback_lines > MAX_SCROLLBACK_LINES {
            return Err(TerminalError::InvalidScrollback(format!(
                "a scrollback of {} lines exceeds {MAX_SCROLLBACK_LINES}",
                config.scrollback_lines
            )));
        }
        let palette = Palette::new(&config.theme)?;
        let term_config = Config {
            scrolling_history: config.scrollback_lines as usize,
            kitty_keyboard: config.kitty_keyboard,
            osc52: config.clipboard.into(),
            ..Config::default()
        };
        let events = EventQueue::default();
        let state = State {
            term: Term::new(term_config, &size, events.clone()),
            parser: Processor::new(),
            events,
            size,
            palette,
            pending_clipboard_load: None,
            title: None,
            full_redraw: true,
        };
        Ok(Arc::new(Self {
            state: Mutex::new(state),
        }))
    }

    /// Parses the remote program's output. Send every `Reply` back to the remote program, in order.
    pub fn feed(&self, bytes: Vec<u8>) -> Vec<TerminalEvent> {
        let mut state = self.state();
        state.stop_expired_sync();
        let State { parser, term, .. } = &mut *state;
        parser.advance(term, &bytes);
        state.take_events()
    }

    /// Milliseconds until a synchronized update (mode 2026) the remote program has not ended must be shown
    /// anyway, through `flush_sync`. None when no update is pending.
    pub fn sync_pending_millis(&self) -> Option<u64> {
        let state = self.state();
        let deadline = state.parser.sync_timeout().sync_timeout()?;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        Some(u64::try_from(remaining).unwrap_or(u64::MAX))
    }

    /// Applies the output a pending synchronized update holds back.
    pub fn flush_sync(&self) -> Vec<TerminalEvent> {
        let mut state = self.state();
        let State { parser, term, .. } = &mut *state;
        if parser.sync_timeout().sync_timeout().is_some() {
            parser.stop_sync(term);
        }
        state.take_events()
    }

    /// Resizes the grid, rewrapping lines. Tell the remote program the new size separately.
    pub fn resize(&self, size: TerminalSize) -> Result<(), TerminalError> {
        let size = size.validated()?;
        let mut state = self.state();
        state.term.resize(size);
        state.size = size;
        state.full_redraw = true;
        Ok(())
    }

    /// The lines that changed since the last render, or every line when `force_full` or `Frame::full`.
    pub fn render(&self, force_full: bool) -> Frame {
        let mut state = self.state();
        state.render(force_full)
    }

    pub fn scroll(&self, action: ScrollAction) {
        self.state().term.scroll_display(action.into());
    }

    pub fn modes(&self) -> TerminalModes {
        (*self.state().term.mode()).into()
    }

    pub fn set_theme(&self, theme: Theme) -> Result<(), TerminalError> {
        let palette = Palette::new(&theme)?;
        let mut state = self.state();
        state.palette = palette;
        state.full_redraw = true;
        Ok(())
    }

    /// Starts a selection at a viewport cell, replacing any other.
    pub fn select_start(&self, row: u16, column: u16, side: CellSide, kind: SelectionKind) {
        let mut state = self.state();
        let point = state.point(row, column);
        state.term.selection = Some(Selection::new(kind.into(), point, side.into()));
        state.full_redraw = true;
    }

    pub fn select_update(&self, row: u16, column: u16, side: CellSide) {
        let mut state = self.state();
        let point = state.point(row, column);
        if let Some(selection) = state.term.selection.as_mut() {
            selection.update(point, side.into());
            state.full_redraw = true;
        }
    }

    pub fn clear_selection(&self) {
        let mut state = self.state();
        if state.term.selection.take().is_some() {
            state.full_redraw = true;
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        self.state().term.selection_to_string()
    }

    /// The reply to the remote program's pending clipboard read (`ClipboardLoad`), or None when none is pending.
    pub fn answer_clipboard_load(&self, text: String) -> Option<Vec<u8>> {
        let reply = self.state().pending_clipboard_load.take()?;
        Some(reply(&text).into_bytes())
    }

    /// The bytes to send for pasted text: bracketed, without ESC or ETX, when the program asked for bracketed
    /// paste, otherwise with each line break as Enter.
    pub fn encode_paste(&self, text: String) -> Vec<u8> {
        if self.state().term.mode().contains(TermMode::BRACKETED_PASTE) {
            let filtered = text.replace(BRACKETED_PASTE_STRIPPED, "");
            format!("{BRACKETED_PASTE_START}{filtered}{BRACKETED_PASTE_END}").into_bytes()
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        }
    }

    /// The focus report to send when the view gains or loses focus, empty unless the program asked (mode 1004).
    pub fn encode_focus(&self, focused: bool) -> Vec<u8> {
        let mut state = self.state();
        state.term.is_focused = focused;
        if !state.term.mode().contains(TermMode::FOCUS_IN_OUT) {
            return Vec::new();
        }
        if focused { FOCUS_IN } else { FOCUS_OUT }.to_vec()
    }

    pub fn title(&self) -> Option<String> {
        self.state().title.clone()
    }
}
