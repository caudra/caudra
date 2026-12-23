//! The `/computers` modal: this machine's computers and the ones it only has
//! sessions of, then the sessions it keeps of one, then a transcript. It only
//! reads, and every read and every long paint runs off the UI loop.

mod read;
#[cfg(test)]
pub(crate) mod tests;
mod transcript;

use std::sync::Arc;

use caudra_grab::grab_scope;
use caudra_storage::StateDir;
use crossterm::event::{KeyEvent, MouseEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use smol::Task;

use self::read::{ComputerRow, Reader, SessionRow, Transcript};
pub use self::read::{KnownMachines, MachinesReader};
use crate::components::docs_link::DocsTopic;
use crate::components::document_view::{
    COPIED_SELECTION, COPY_LABEL, DocumentMouse, DocumentView, Jump, MAX_HEIGHT_PERCENT, Painted,
    WIDTH_PERCENT,
};
use crate::components::keybindings::key;
use crate::components::list_picker::{ListPicker, NO_MATCHES, PickerAction, PickerItem};
use crate::components::modal::Modal;
use crate::components::tooltip::Tip;
use crate::components::{Hint, HintBar, Overlay, ascii_key, plain_char};
use crate::repaint::{Cadence, Dirty};
use crate::theme;

const TITLE: &str = " Computers ";
const MAX_VISIBLE: u16 = 15;
const H_PAD: u16 = 2;
const FOOTER_ROWS: u16 = 1;
/// The blank row between the header and the transcript.
const HEADER_GAP: u16 = 1;
const READING: &str = "Reading…";
const NO_COMPUTERS: &str = "This machine has no computers.";
const NO_SESSIONS: &str = "This machine keeps no session of the computer.";
const TRY_AGAIN: &str = "Press Ctrl+R to try again.";
const WEB_UI: &str = "To turn Caudra on in a computer or start a session there, open the computer's Sessions tab in the web UI.";
const COPIED_TRANSCRIPT: &str = "Copied the transcript";
pub(crate) const NEXT_LABEL: &str = "n";
pub(crate) const PREVIOUS_LABEL: &str = "p";
pub(crate) const COPY_TRANSCRIPT_LABEL: &str = COPY_LABEL;
pub(crate) const CLOSE_LABEL: &str = "q";
const NEXT_KEY: char = ascii_key(NEXT_LABEL);
const PREVIOUS_KEY: char = ascii_key(PREVIOUS_LABEL);
const COPY_KEY: char = ascii_key(COPY_TRANSCRIPT_LABEL);
const CLOSE_KEY: char = ascii_key(CLOSE_LABEL);
const OPEN: &str = "open";
const BACK: &str = "back";
const CLOSE: &str = "close";
const REFRESH: &str = "refresh";
const NEXT: &str = "next";
const PREVIOUS: &str = "previous";
const COPY: &str = "copy";
const SCROLL_HINT: Hint = Hint::inert("↑↓", "scroll");

type Read<T> = Task<Result<T, String>>;
/// What a paint depends on: the width, the theme and the read it shows.
type PaintKey = (u16, u64, u64);

#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub enum ComputersAction {
    Consumed,
    Copy { text: String, label: &'static str },
}

#[derive(Default)]
pub struct ComputersModal {
    reader: Option<Reader>,
    computers: Option<Level<ComputerRow>>,
    sessions: Option<(ComputerRow, Level<SessionRow>)>,
    page: Option<Page>,
}

impl ComputersAction {
    fn copy_selection(text: String) -> Self {
        Self::Copy {
            text,
            label: COPIED_SELECTION,
        }
    }
}

/// A list and the read that fills it. The rows stay while they are read again.
struct Level<T> {
    picker: ListPicker<T>,
    title: String,
    rows: Vec<T>,
    empty: &'static str,
    same: fn(&T, &T) -> bool,
    reading: Option<Read<Vec<T>>>,
}

/// One transcript, in place of the lists until it closes.
struct Page {
    session: SessionRow,
    reading: Option<Read<Transcript>>,
    transcript: Option<Arc<Transcript>>,
    error: Option<String>,
    /// Counts the reads that ended, so a new one is painted anew.
    revision: u64,
    painting: Option<(PaintKey, Task<Painted>)>,
    painted: Option<PaintKey>,
    document: DocumentView<PaintKey>,
    hints: HintBar,
    popup: Rect,
}

impl<T: PickerItem + Clone> Level<T> {
    fn new(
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
        let mut level = Self {
            picker,
            title,
            rows: Vec::new(),
            empty,
            same,
            reading: None,
        };
        level.read(reading);
        level
    }

    fn read(&mut self, reading: Read<Vec<T>>) {
        self.picker.set_error_text(None);
        if self.rows.is_empty() {
            self.picker.set_empty_text(READING);
        }
        self.reading = Some(reading);
    }

    fn poll(&mut self) -> Dirty {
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

    fn select(&mut self, row: &T) {
        let same = self.same;
        self.picker.select_item_by(|item| same(item, row));
    }

    /// Hands `answer` to the picker. A row that is chosen closes the picker,
    /// and this one stays behind the level the row opens.
    fn answer(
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

    fn cadence(&self) -> Cadence {
        Cadence::when(self.reading.is_some(), Cadence::PENDING)
    }
}

impl Page {
    fn new(session: SessionRow, reading: Read<Transcript>) -> Self {
        Self {
            session,
            reading: Some(reading),
            transcript: None,
            error: None,
            revision: 0,
            painting: None,
            painted: None,
            document: DocumentView::default(),
            hints: HintBar::default(),
            popup: Rect::default(),
        }
    }

    fn poll(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        if let Some(read) = finished(&mut self.reading) {
            match read {
                Ok(transcript) => {
                    self.transcript = Some(Arc::new(transcript));
                    self.revision += 1;
                }
                Err(error) => self.error = Some(error),
            }
            dirty = Dirty::YES;
        }
        if self
            .painting
            .as_ref()
            .is_some_and(|(_, task)| task.is_finished())
            && let Some((key, task)) = self.painting.take()
        {
            self.document.ensure(key, 0, || smol::block_on(task));
            self.painted = Some(key);
            dirty = Dirty::YES;
        }
        dirty
    }

    /// Starts the paint for `key`, unless it is done or under way.
    fn ensure(&mut self, key: PaintKey) {
        let under_way = self.painting.as_ref().map(|(key, _)| *key);
        if under_way.or(self.painted) == Some(key) {
            return;
        }
        if let Some(transcript) = self.transcript.clone() {
            let (width, ..) = key;
            let painting = smol::unblock(move || transcript::paint(&transcript, width));
            self.painting = Some((key, painting));
        }
    }

    fn cadence(&self) -> Cadence {
        Cadence::when(
            self.reading.is_some() || self.painting.is_some(),
            Cadence::PENDING,
        )
    }

    fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        let width = Modal::inner_width(area.width, WIDTH_PERCENT).saturating_sub(H_PAD * 2);
        let theme = theme::current();
        let mut header = Vec::new();
        if let Some(error) = &self.error {
            header.push(Line::from(Span::styled(error.clone(), theme.error)));
            header.push(Line::from(Span::styled(TRY_AGAIN, theme.status_dim)));
        }
        if let Some(transcript) = self.transcript.clone() {
            header.extend(transcript::header(&transcript, width));
            self.ensure((width, theme::generation(), self.revision));
        }
        if self.error.is_none() && self.painted.is_none() {
            header.push(Line::from(Span::styled(READING, theme.status_dim)));
        }
        let header_rows = u16::try_from(header.len())
            .unwrap_or(u16::MAX)
            .saturating_add(HEADER_GAP);
        let modal = Modal {
            title: TITLE,
            width_percent: WIDTH_PERCENT,
            max_height_percent: MAX_HEIGHT_PERCENT,
        };
        let rows = header_rows
            .saturating_add(self.document.rows())
            .saturating_add(FOOTER_ROWS);
        let (popup, inner) = modal.render(frame, area, rows);
        let padded = Rect {
            x: inner.x.saturating_add(H_PAD),
            width: inner.width.saturating_sub(H_PAD * 2),
            ..inner
        };
        let [header_area, body, footer] = Layout::vertical([
            Constraint::Length(header_rows.min(padded.height / 2)),
            Constraint::Min(0),
            Constraint::Length(FOOTER_ROWS),
        ])
        .areas(padded);
        frame.render_widget(Paragraph::new(header), header_area);
        self.hints.draw(frame, footer, page_hints());
        let bars = Rect {
            y: body.y,
            height: inner.bottom().saturating_sub(body.y),
            ..inner
        };
        self.document.draw(frame, bars, body);
        self.popup = popup;
        popup
    }
}

impl ComputersModal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens on the computers in `state`. `machines` reads which machines this
    /// one knows, again on each refresh.
    pub fn open(&mut self, state: &StateDir, machines: MachinesReader) {
        self.close();
        let reader = Reader::new(state, machines);
        let mut computers = Level::new(
            TITLE.to_owned(),
            NO_COMPUTERS,
            computers_footer,
            ComputerRow::same,
            read_computers(&reader),
        );
        computers.picker.set_info_text(Some(WEB_UI.to_owned()));
        self.computers = Some(computers);
        self.reader = Some(reader);
    }

    pub fn is_open(&self) -> bool {
        self.computers.is_some()
    }

    /// A read that is still under way goes with the level that asked for it.
    pub fn close(&mut self) {
        *self = Self::default();
    }

    pub fn contains(&self, position: Position) -> bool {
        match (&self.page, &self.sessions, &self.computers) {
            (Some(page), ..) => page.popup.contains(position),
            (None, Some((_, sessions)), _) => sessions.picker.contains(position),
            (None, None, Some(computers)) => computers.picker.contains(position),
            (None, None, None) => false,
        }
    }

    pub(crate) fn text_input_active(&self) -> bool {
        self.page.is_none()
    }

    /// The transcript has nothing to type into, but it still owns the screen,
    /// so a paste never reaches the composer behind it.
    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        match (&self.page, &mut self.sessions, &mut self.computers) {
            (Some(_), ..) => true,
            (None, Some((_, sessions)), _) => sessions.picker.handle_text(text, paste),
            (None, None, Some(computers)) => computers.picker.handle_text(text, paste),
            (None, None, None) => false,
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        match (&mut self.page, &mut self.sessions, &mut self.computers) {
            (Some(page), ..) => page.document.scroll(delta),
            (None, Some((_, sessions)), _) => sessions.picker.scroll(delta),
            (None, None, Some(computers)) => computers.picker.scroll(delta),
            (None, None, None) => {}
        }
    }

    /// Picks up finished reads and paints. Nothing wakes the loop when one
    /// ends, so an unpolled modal sits on reading.
    pub fn poll(&mut self) -> Dirty {
        Dirty::any([
            self.computers.as_mut().map_or(Dirty::NO, Level::poll),
            self.sessions
                .as_mut()
                .map_or(Dirty::NO, |(_, sessions)| sessions.poll()),
            self.page.as_mut().map_or(Dirty::NO, Page::poll),
        ])
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ComputersAction {
        if key::REFRESH.matches(key) {
            self.refresh();
            return ComputersAction::Consumed;
        }
        if key::ESC.matches(key) {
            self.back();
            return ComputersAction::Consumed;
        }
        if self.page.is_some() {
            return self.handle_page_key(key);
        }
        if let Some((_, sessions)) = &mut self.sessions {
            let action = sessions.answer(|picker| picker.handle_key(key));
            return self.open_session(action);
        }
        if let Some(computers) = &mut self.computers {
            let action = computers.answer(|picker| picker.handle_key(key));
            return self.open_computer(action);
        }
        ComputersAction::Consumed
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> ComputersAction {
        if let Some(page) = &mut self.page {
            return match page.document.handle_mouse(event) {
                DocumentMouse::Consumed => ComputersAction::Consumed,
                DocumentMouse::Copy(text) => ComputersAction::copy_selection(text),
                DocumentMouse::Passthrough => match page.hints.handle_mouse(event) {
                    Some(key) => self.handle_key(key),
                    None => ComputersAction::Consumed,
                },
            };
        }
        if let Some((_, sessions)) = &mut self.sessions {
            let action = sessions.answer(|picker| picker.handle_mouse(event));
            return self.open_session(action);
        }
        if let Some(computers) = &mut self.computers {
            let action = computers.answer(|picker| picker.handle_mouse(event));
            return self.open_computer(action);
        }
        ComputersAction::Consumed
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("computers_modal", area);
        match (&mut self.page, &mut self.sessions, &mut self.computers) {
            (Some(page), ..) => page.view(frame, area),
            (None, Some((_, sessions)), _) => sessions.picker.view(frame, area),
            (None, None, Some(computers)) => computers.picker.view(frame, area),
            (None, None, None) => Rect::default(),
        }
    }

    fn handle_page_key(&mut self, key: KeyEvent) -> ComputersAction {
        let Some(page) = &mut self.page else {
            return ComputersAction::Consumed;
        };
        if key::QUIT.matches(key) {
            return match page.document.selected_text() {
                Some(text) => ComputersAction::copy_selection(text),
                None => {
                    self.close();
                    ComputersAction::Consumed
                }
            };
        }
        match plain_char(&key) {
            Some(CLOSE_KEY) => self.close(),
            Some(NEXT_KEY) => page.document.jump(Jump::Next),
            Some(PREVIOUS_KEY) => page.document.jump(Jump::Previous),
            Some(COPY_KEY) => {
                if let Some(transcript) = &page.transcript {
                    return ComputersAction::Copy {
                        text: transcript::plain(transcript),
                        label: COPIED_TRANSCRIPT,
                    };
                }
            }
            _ => {
                page.document.handle_scroll_key(key);
            }
        }
        ComputersAction::Consumed
    }

    fn open_computer(&mut self, action: PickerAction<ComputerRow>) -> ComputersAction {
        match action {
            PickerAction::Select(computer) => {
                if let Some(reader) = &self.reader {
                    let sessions = Level::new(
                        format!(" Sessions in {} ", computer.name),
                        NO_SESSIONS,
                        sessions_footer,
                        SessionRow::same,
                        read_sessions(reader, &computer),
                    );
                    self.sessions = Some((computer, sessions));
                }
                ComputersAction::Consumed
            }
            other => self.answer(other),
        }
    }

    fn open_session(&mut self, action: PickerAction<SessionRow>) -> ComputersAction {
        match action {
            PickerAction::Select(session) => {
                if let (Some(reader), Some((computer, _))) = (&self.reader, &self.sessions) {
                    let reading = read_transcript(reader, computer, &session);
                    self.page = Some(Page::new(session, reading));
                }
                ComputersAction::Consumed
            }
            other => self.answer(other),
        }
    }

    /// What a list answered other than a chosen row. Escape never reaches a
    /// list, so one that closes was told to close the modal.
    fn answer<T>(&mut self, action: PickerAction<T>) -> ComputersAction {
        match action {
            PickerAction::Close => {
                self.close();
                ComputersAction::Consumed
            }
            PickerAction::Key(key) => self.handle_key(key),
            PickerAction::Copy(text) => ComputersAction::copy_selection(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Select(_) => {
                ComputersAction::Consumed
            }
        }
    }

    fn back(&mut self) {
        if self.page.take().is_none() && self.sessions.take().is_none() {
            self.close();
        }
    }

    /// Reads the level on screen again. What it shows stays until then.
    fn refresh(&mut self) {
        let Some(reader) = &self.reader else {
            return;
        };
        match (&mut self.page, &mut self.sessions, &mut self.computers) {
            (Some(page), Some((computer, _)), _) => {
                page.reading = Some(read_transcript(reader, computer, &page.session));
                page.error = None;
            }
            (_, Some((computer, sessions)), _) => sessions.read(read_sessions(reader, computer)),
            (_, None, Some(computers)) => computers.read(read_computers(reader)),
            (_, None, None) => {}
        }
    }
}

impl Overlay for ComputersModal {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Computers)
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close();
    }

    fn cadence(&self) -> Cadence {
        Cadence::any([
            self.computers
                .as_ref()
                .map_or(Cadence::IDLE, Level::cadence),
            self.sessions
                .as_ref()
                .map_or(Cadence::IDLE, |(_, sessions)| sessions.cadence()),
            self.page.as_ref().map_or(Cadence::IDLE, Page::cadence),
        ])
    }

    fn tooltip(&self) -> Option<Tip> {
        match (&self.page, &self.sessions, &self.computers) {
            (Some(page), ..) => page.hints.tooltip(),
            (None, Some((_, sessions)), _) => sessions.picker.tooltip(),
            (None, None, Some(computers)) => computers.picker.tooltip(),
            (None, None, None) => None,
        }
    }
}

/// Takes what `reading` found, once it ended.
fn finished<T>(reading: &mut Option<Read<T>>) -> Option<Result<T, String>> {
    reading
        .take_if(|task| task.is_finished())
        .map(smol::block_on)
}

fn read_computers(reader: &Reader) -> Read<Vec<ComputerRow>> {
    let reader = reader.clone();
    smol::unblock(move || reader.computers())
}

fn read_sessions(reader: &Reader, computer: &ComputerRow) -> Read<Vec<SessionRow>> {
    let (reader, computer) = (reader.clone(), computer.clone());
    smol::unblock(move || reader.sessions(&computer))
}

fn read_transcript(
    reader: &Reader,
    computer: &ComputerRow,
    session: &SessionRow,
) -> Read<Transcript> {
    let (reader, computer, session) = (reader.clone(), computer.clone(), session.clone());
    smol::unblock(move || reader.transcript(&computer, &session))
}

fn computers_footer() -> Vec<Hint> {
    list_hints(CLOSE)
}

fn sessions_footer() -> Vec<Hint> {
    list_hints(BACK)
}

fn list_hints(escape: &'static str) -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, OPEN),
        Hint::bind(key::ESC, escape),
        Hint::bind(key::REFRESH, REFRESH),
    ]
}

fn page_hints() -> Vec<Hint> {
    vec![
        Hint::bind(key::ESC, BACK),
        SCROLL_HINT,
        Hint::char(NEXT_LABEL, NEXT),
        Hint::char(PREVIOUS_LABEL, PREVIOUS),
        Hint::char(COPY_TRANSCRIPT_LABEL, COPY),
        Hint::bind(key::REFRESH, REFRESH),
        Hint::char(CLOSE_LABEL, CLOSE),
    ]
}
