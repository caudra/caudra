//! A terminal's screen as a server-side emulator draws it, for sockets in
//! sync mode. Each such socket keeps a mirror of what its page shows and
//! gets frames that turn it into the current screen: the pass-through the
//! emulator does not draw, the rows that scrolled off, the rows that
//! differ, then the prompt marks on the rows they mark and the images
//! where they were drawn. Output only marks a socket's screen stale, so a
//! slow page gets the latest screen rather than every byte in between.

mod pass;
mod picture;
mod render;

use std::collections::VecDeque;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Line;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::Parser;
use alacritty_terminal::vte::ansi::{Handler, Processor, Timeout};

use pass::{Item, Kind, Pending, Place, Scan};
pub(super) use picture::Pixels;
use render::{PEN_RESET, move_to, same_row};

/// The tag of a frame to a sync socket's page, or of its last part.
pub(super) const SYNC_TAG: u8 = 0x02;
/// The tag of a part of a frame whose rest follows.
pub(super) const FRAME_PART_TAG: u8 = 0x03;
/// The most output the emulator draws before the rows it scrolled are
/// counted. A byte scrolls at most one row, but for the sequences the side
/// parser stops after ([`Scan::recount`]), each of which scrolls at most a
/// screen, so between two counts at most this many rows and a screen
/// scroll.
const FEED_SLICE: usize = 512;
/// Frames a socket sends before its page acknowledges the first of them.
pub(super) const FRAMES_IN_FLIGHT: usize = 2;
const PACE_MIN: Duration = Duration::from_millis(20);
const PACE_MAX: Duration = Duration::from_millis(250);
/// How long a frame waits for a synchronized update to close, as alacritty
/// waits.
const UPDATE_LIMIT: Duration = Duration::from_millis(150);
/// RFC 6298: the smoothed round trip keeps 7/8 of itself per sample.
const SRTT_KEPT: u32 = 7;
const SRTT_PARTS: u32 = 8;
/// Screens of rows that scrolled off unseen a frame carries into the
/// page's scrollback, at most [`CARRY_BYTES`].
const CARRY_SCREENS: usize = 2;
const CARRY_BYTES: usize = 32 * 1024;
/// Starts a full screen on the primary screen. `\e[2J` would move the
/// screen into the emulator's history.
const FULL_START: &[u8] = b"\x1b[m\x1b[?1049l\x1b[H\x1b[J";
const ALTERNATE_ON: &[u8] = b"\x1b[?1049h";
const ALTERNATE_OFF: &[u8] = b"\x1b[?1049l";
const CLEAR: &[u8] = b"\x1b[H\x1b[J";
const SKIPPED_START: &[u8] = b"\x1b[2m[";
const SKIPPED_END: &[u8] = b" lines skipped]\x1b[m";
const LINE_FEED: u8 = b'\n';
const CARRIAGE_RETURN: u8 = b'\r';
const FRAME_HEADER_BYTES: usize = size_of::<u8>() + size_of::<u32>() + size_of::<u64>();

/// The rows of history a frame carries from: those that scrolled off the
/// screen the page shows, and [`CARRY_SCREENS`] screens more.
fn kept_history(rows: usize) -> usize {
    (CARRY_SCREENS + 1) * rows
}

/// The most rows that scroll between two counts.
fn scrolled_between_counts(rows: usize) -> usize {
    FEED_SLICE + rows
}

/// The history the emulator keeps: [`kept_history`], the rows that may
/// scroll before it is trimmed back, and those that may scroll then before
/// the next count, so none goes uncounted.
fn history_limit(rows: usize) -> usize {
    kept_history(rows) + 2 * scrolled_between_counts(rows)
}

/// Synchronized updates draw at once, so the emulator never holds output
/// back; frames wait for an update to close instead.
#[derive(Default)]
struct Unbuffered;

impl Timeout for Unbuffered {
    fn set_timeout(&mut self, _: Duration) {}

    fn clear_timeout(&mut self) {}

    fn pending_timeout(&self) -> bool {
        false
    }
}

struct Size {
    rows: usize,
    columns: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

fn config(history: usize) -> Config {
    Config {
        scrolling_history: history,
        kitty_keyboard: false,
        ..Config::default()
    }
}

/// An emulator whose answers to queries go nowhere: xterm in the page
/// answers them.
struct Emulator {
    term: Term<VoidListener>,
    processor: Processor<Unbuffered>,
}

impl Emulator {
    fn new(rows: usize, columns: usize, history: usize) -> Self {
        Self {
            term: Term::new(config(history), &Size { rows, columns }, VoidListener),
            processor: Processor::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
    }

    fn alternate(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    fn columns(&self) -> usize {
        self.term.columns()
    }

    #[cfg(any(test, target_os = "linux"))]
    fn text(&self, line: i32) -> String {
        let row = &self.term.grid()[Line(line)];
        let text: String = row.into_iter().map(|cell| cell.c).collect();
        text.trim_end().to_owned()
    }
}

/// A terminal's screen, fed all its output beside the ring.
pub(super) struct Screen {
    emulator: Emulator,
    parser: Parser,
    scan: Scan,
    pending: Pending,
    /// Rows that left the primary screen for its history, ever.
    scrolled: u64,
    /// The primary screen's history when its rows were last counted, or
    /// `None` after a resize, which reflows it without scrolling, until it
    /// is next seen.
    history: Option<usize>,
    /// Restarts of the emulator, resizes among them, after each of which
    /// every page gets a full screen.
    restarts: u64,
    /// What sizes the pictures, as the page that last resized measured it.
    pixels: Pixels,
}

impl Screen {
    pub(super) fn new(rows: u16, columns: u16, pixels: Pixels) -> Self {
        let rows = rows.into();
        Self {
            emulator: Emulator::new(rows, columns.into(), history_limit(rows)),
            parser: Parser::new(),
            scan: Scan::default(),
            pending: Pending::default(),
            scrolled: 0,
            history: Some(0),
            restarts: 0,
            pixels,
        }
    }

    pub(super) fn feed(&mut self, output: &[u8]) {
        let fed = panic::catch_unwind(AssertUnwindSafe(|| self.scan_and_draw(output)));
        if fed.is_err() {
            tracing::warn!(
                bytes = output.len(),
                "the terminal emulator failed on output, so sync pages get its screen afresh"
            );
            let (rows, columns) = (self.emulator.rows(), self.emulator.columns());
            self.emulator = Emulator::new(rows, columns, history_limit(rows));
            self.parser = Parser::new();
            self.scan = self.scan.recovered();
            self.history = Some(0);
            self.restarts += 1;
        }
    }

    /// What the screen shows, one line per row, without trailing blanks on a row or blank rows
    /// at the end.
    #[cfg(target_os = "linux")]
    pub(super) fn text(&self) -> String {
        let rows: Vec<String> = (0..self.emulator.rows())
            .map(|row| self.emulator.text(i32::try_from(row).unwrap_or(i32::MAX)))
            .collect();
        rows.join("\n").trim_end().to_owned()
    }

    /// The number the next pass-through item gets.
    pub(super) fn pending_end(&self) -> u64 {
        self.pending.end()
    }

    /// Resizes the emulator, which reflows the primary screen's history
    /// even while the alternate screen shows, so its rows count afresh.
    pub(super) fn resize(&mut self, rows: u16, columns: u16, pixels: Pixels) {
        self.pixels = pixels;
        let rows = rows.into();
        self.emulator.term.resize(Size {
            rows,
            columns: columns.into(),
        });
        self.emulator.term.set_options(config(history_limit(rows)));
        self.history = None;
        self.count_scrolled();
        self.restarts += 1;
    }

    /// Draws `output` up to each pass-through sequence before it takes the
    /// sequence, so each lands between what was drawn before and after it,
    /// and counts the rows scrolled after each sequence that may scroll
    /// many.
    fn scan_and_draw(&mut self, output: &[u8]) {
        let mut rest = output;
        while !rest.is_empty() {
            let (piece, after) = rest.split_at(pass::piece(rest));
            let mut unread = piece;
            while !unread.is_empty() {
                let read = self.parser.advance_until_terminated(&mut self.scan, unread);
                self.draw(&unread[..read]);
                self.scan.recount = false;
                if let Some(item) = self.scan.found.take() {
                    self.pass(item);
                }
                unread = &unread[read..];
            }
            rest = after;
        }
    }

    fn draw(&mut self, output: &[u8]) {
        for slice in output.chunks(FEED_SLICE) {
            self.emulator.feed(slice);
            self.count_scrolled();
        }
    }

    /// Counts the rows that went into the primary screen's history, and
    /// trims it back to [`kept_history`] once past it by what may scroll
    /// between two counts, so the next rows show as growth.
    fn count_scrolled(&mut self) {
        if self.emulator.alternate() {
            return;
        }
        let rows = self.emulator.rows();
        let grid = self.emulator.term.grid_mut();
        let history = grid.history_size();
        if let Some(counted) = self.history {
            self.scrolled += history.checked_sub(counted).unwrap_or(history) as u64;
        }
        let kept = kept_history(rows);
        self.history = Some(if history > kept + scrolled_between_counts(rows) {
            grid.update_history(kept);
            grid.update_history(history_limit(rows));
            kept
        } else {
            history
        });
    }

    fn pass(&mut self, mut item: Item) {
        let point = self.emulator.term.grid().cursor.point;
        item.place = match item.kind {
            Kind::PromptStart => Some(self.place(point.line.0 as usize, 0)),
            Kind::Image => match self.draw_picture(&item.bytes) {
                Some(place) => Some(place),
                None => return,
            },
            _ => None,
        };
        if mem::take(&mut self.scan.at_cursor) {
            let mut bytes = Vec::with_capacity(item.bytes.len());
            move_to(point.line.0 as usize, point.column.0, &mut bytes);
            bytes.append(&mut item.bytes);
            item.bytes = bytes;
        }
        self.pending.push(item);
    }

    fn place(&self, row: usize, column: usize) -> Place {
        Place {
            row,
            column,
            scrolled: self.scrolled,
            alternate: self.emulator.alternate(),
        }
    }

    /// Moves the cursor past the picture in `bytes` as the page does: down a
    /// line for each of its rows but the first, scrolling at the bottom, and
    /// back to the column it started in. Answers where the picture goes, so
    /// the page draws it with no scrolling of its own, or `None` when the
    /// page would not draw it, or it is taller than the screen. The moves go
    /// to the emulator's handler rather than its parser, which may be in
    /// the middle of the string terminator that ended the picture.
    fn draw_picture(&mut self, bytes: &[u8]) -> Option<Place> {
        let rows = picture::rows(
            bytes,
            &self.pixels,
            self.emulator.columns(),
            self.emulator.rows(),
        )?;
        let column = self.emulator.term.grid().cursor.point.column;
        let mut feeds = rows - 1;
        while feeds > 0 {
            let slice = feeds.min(FEED_SLICE);
            for _ in 0..slice {
                self.emulator.term.linefeed();
            }
            self.count_scrolled();
            feeds -= slice;
        }
        self.emulator.term.goto_col(column.0);
        let line = self.emulator.term.grid().cursor.point.line.0 as usize;
        Some(self.place(line.checked_sub(rows - 1)?, column.0))
    }
}

/// What a page shows, as far as its socket knows.
struct Mirror {
    emulator: Emulator,
    /// The pass-through item numbered past the last one sent.
    taken: u64,
    /// [`Screen::scrolled`] when the page's scrollback last caught up.
    scrolled: u64,
    restarts: u64,
}

impl Mirror {
    fn of(screen: &Screen) -> Self {
        Self {
            emulator: Emulator::new(screen.emulator.rows(), screen.emulator.columns(), 0),
            taken: screen.pending.end(),
            scrolled: screen.scrolled,
            restarts: screen.restarts,
        }
    }

    fn send(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        self.emulator.feed(bytes);
        out.extend_from_slice(bytes);
    }
}

/// A frame for the page: the bytes that turn what it shows into the screen
/// up to output offset `at`.
#[derive(Debug)]
pub(super) struct Frame {
    pub number: u32,
    pub at: u64,
    pub body: Vec<u8>,
}

impl Frame {
    /// The frame as messages of at most `max_bytes`, each the tag, the
    /// frame's number and its offset, then a part of its body: every part
    /// but the last tagged [`FRAME_PART_TAG`], the last [`SYNC_TAG`].
    pub(super) fn messages(&self, max_bytes: usize) -> impl Iterator<Item = Vec<u8>> {
        let part_bytes = max_bytes - FRAME_HEADER_BYTES;
        let parts = self.body.len().div_ceil(part_bytes).max(1);
        (0..parts).map(move |part| {
            let start = part * part_bytes;
            let body = &self.body[start..self.body.len().min(start + part_bytes)];
            let tag = if part + 1 == parts {
                SYNC_TAG
            } else {
                FRAME_PART_TAG
            };
            let mut message = Vec::with_capacity(FRAME_HEADER_BYTES + body.len());
            message.push(tag);
            message.extend_from_slice(&self.number.to_be_bytes());
            message.extend_from_slice(&self.at.to_be_bytes());
            message.extend_from_slice(body);
            message
        })
    }
}

#[derive(Debug)]
pub(super) enum Poll {
    Frame(Frame),
    /// Nothing to send until the screen changes, an ack comes, or the
    /// deadline passes.
    Wait(Option<Instant>),
    /// Nothing to send, whatever the screen shows, until an ack comes or
    /// the deadline passes.
    Hold(Option<Instant>),
}

/// One sync socket's frames: what its page shows, the frames it has not
/// acknowledged, and how long acks take.
#[derive(Default)]
pub(super) struct Syncing {
    mirror: Option<Mirror>,
    frame: u32,
    /// The output the last frame showed up to.
    at: u64,
    in_flight: VecDeque<(u32, Instant)>,
    srtt: Option<Duration>,
    /// When the last frame went.
    sent: Option<Instant>,
    /// The number of the first pass-through item of output no page
    /// received, whose queries the first frame carries for the page to
    /// answer.
    unseen_queries: Option<u64>,
}

impl Syncing {
    pub(super) fn answering(unseen_queries: Option<u64>) -> Self {
        Self {
            unseen_queries,
            ..Self::default()
        }
    }

    /// The output offset the last frame showed up to.
    pub(super) fn at(&self) -> u64 {
        self.at
    }

    /// The page drew frame `number`, and every one before it. A frame no
    /// longer in flight changes nothing.
    pub(super) fn acked(&mut self, number: u32, now: Instant) {
        let Some(index) = self.in_flight.iter().position(|&(sent, _)| sent == number) else {
            return;
        };
        let (_, sent) = self.in_flight[index];
        self.in_flight.drain(..=index);
        let sample = now.saturating_duration_since(sent);
        self.srtt = Some(
            self.srtt
                .map_or(sample, |srtt| (srtt * SRTT_KEPT + sample) / SRTT_PARTS),
        );
    }

    fn pace(&self) -> Duration {
        self.srtt
            .map_or(PACE_MIN, |srtt| (srtt / 2).clamp(PACE_MIN, PACE_MAX))
    }

    /// The frame to send at `now` of `screen`, which shows the output up to
    /// `at`. Frames go at least a pace apart, so output after a quiet spell,
    /// such as an echo, goes at once. The `last` frame, of a terminal that
    /// exited, goes at once.
    pub(super) fn poll(&mut self, screen: &Screen, at: u64, now: Instant, last: bool) -> Poll {
        let stale = self.mirror.as_ref().is_none_or(|mirror| {
            mirror.restarts != screen.restarts
                || at != self.at
                || screen.pending.end() > mirror.taken
        });
        if !stale {
            return Poll::Wait(None);
        }
        let full = self
            .mirror
            .as_ref()
            .is_none_or(|mirror| mirror.restarts != screen.restarts);
        if !last && !full {
            if self.in_flight.len() >= FRAMES_IN_FLIGHT {
                return Poll::Hold(None);
            }
            let paced = self.sent.map_or(now, |sent| sent + self.pace());
            match screen.scan.updating {
                Some(opened) if opened + UPDATE_LIMIT > now.max(paced) => {
                    return Poll::Wait(Some(opened + UPDATE_LIMIT));
                }
                _ if paced > now => return Poll::Hold(Some(paced)),
                _ => {}
            }
        }
        self.sent = Some(now);
        self.frame = self.frame.wrapping_add(1);
        self.at = at;
        self.in_flight.push_back((self.frame, now));
        Poll::Frame(Frame {
            number: self.frame,
            at,
            body: self.render(screen),
        })
    }

    fn render(&mut self, screen: &Screen) -> Vec<u8> {
        let current = &screen.emulator;
        let mut out = Vec::new();
        let (mut mirror, known, placed_from) = match self.mirror.take() {
            Some(mut mirror) if mirror.restarts == screen.restarts => {
                let from = mirror.taken;
                mirror.send(&passed(&screen.pending, from), &mut out);
                mirror.taken = screen.pending.end();
                let alternate = current.alternate();
                if alternate != mirror.emulator.alternate() {
                    let switch = if alternate {
                        ALTERNATE_ON
                    } else {
                        ALTERNATE_OFF
                    };
                    mirror.send(switch, &mut out);
                }
                if !alternate && screen.scrolled > mirror.scrolled {
                    let scrolled = screen.scrolled - mirror.scrolled;
                    let push = push(current, &mirror.emulator, scrolled);
                    mirror.send(&push, &mut out);
                    mirror.scrolled = screen.scrolled;
                }
                (mirror, true, Some(from))
            }
            previous => {
                let from = previous.map(|previous| previous.taken);
                if let Some(from) = from {
                    out.extend(passed(&screen.pending, from));
                }
                let mut mirror = Mirror::of(screen);
                let mut start = FULL_START.to_vec();
                start.extend_from_slice(screen.scan.scheme_mode());
                if current.alternate() {
                    start.extend_from_slice(ALTERNATE_ON);
                    start.extend_from_slice(CLEAR);
                }
                for state in screen.pending.states() {
                    start.extend_from_slice(state);
                }
                mirror.send(&start, &mut out);
                (mirror, false, from)
            }
        };
        let shown = &mirror.emulator.term;
        let mut diff = Vec::new();
        render::rows(current.term.grid(), shown.grid(), &mut diff);
        if let Some(from) = placed_from {
            placed(screen, from, &mut diff);
        }
        if let Some(from) = self.unseen_queries.take() {
            diff.extend(
                screen
                    .pending
                    .since(from)
                    .filter(|item| item.kind == Kind::Query)
                    .flat_map(|item| item.bytes.iter().copied()),
            );
        }
        render::cursor(current.term.grid(), &mut diff);
        render::modes(
            *current.term.mode(),
            known.then(|| *shown.mode()),
            &mut diff,
        );
        render::cursor_style(
            current.term.cursor_style(),
            known.then(|| shown.cursor_style()),
            &mut diff,
        );
        mirror.send(&diff, &mut out);
        self.mirror = Some(mirror);
        out
    }
}

/// Prompt marks, which mark the rows the frame draws, and images, which
/// rows drawn over them would erase.
fn after_rows(item: &Item) -> bool {
    matches!(item.kind, Kind::Prompt | Kind::PromptStart | Kind::Image)
}

/// The pass-through items numbered `from` on, in order, but for those that
/// go [`after_rows`].
fn passed(pending: &Pending, from: u64) -> Vec<u8> {
    pending
        .since(from)
        .filter(|item| !after_rows(item))
        .flat_map(|item| item.bytes.iter().copied())
        .collect()
}

/// The items numbered `from` on that go [`after_rows`], in order, each with
/// a place with the cursor there: a prompt start on the row it marks, as
/// the page marks the cursor's line, an image where it was drawn. One whose
/// row left the screen since, or that was on the other screen, goes unsent
/// rather than land on another line. [`render::cursor`] then puts the
/// cursor back wherever an image left it.
fn placed(screen: &Screen, from: u64, out: &mut Vec<u8>) {
    let emulator = &screen.emulator;
    for item in screen.pending.since(from).filter(|item| after_rows(item)) {
        if let Some(place) = item.place {
            let scrolled_since = screen.scrolled.saturating_sub(place.scrolled);
            let row = usize::try_from(scrolled_since)
                .ok()
                .and_then(|scrolled| place.row.checked_sub(scrolled))
                .filter(|&row| {
                    row < emulator.rows()
                        && place.column < emulator.columns()
                        && place.alternate == emulator.alternate()
                });
            let Some(row) = row else {
                continue;
            };
            move_to(row, place.column, out);
        }
        out.extend_from_slice(&item.bytes);
    }
}

/// Moves the `scrolled` rows that left `current`'s screen since the page's
/// last frame into the page's scrollback: line feeds at the bottom push the
/// rows the page shows, each rewritten first where it changed before it
/// left, then the newest rows it never showed follow line by line, up to
/// [`CARRY_SCREENS`] screens and [`CARRY_BYTES`], after a marker that
/// counts the rest.
fn push(current: &Emulator, shown: &Emulator, scrolled: u64) -> Vec<u8> {
    let grid = current.term.grid();
    let rows = grid.screen_lines();
    let history = grid.history_size();
    let scrolled = usize::try_from(scrolled).unwrap_or(usize::MAX);
    let row_back = |back: usize| (back <= history).then(|| &grid[Line(-(back as i32))]);
    let showing = scrolled.min(rows);
    let mut out = PEN_RESET.to_vec();
    for line in 0..showing {
        if let Some(row) = row_back(scrolled - line)
            && !same_row(row, &shown.term.grid()[Line(line as i32)])
        {
            move_to(line, 0, &mut out);
            render::row(row, &mut out);
        }
    }
    let unseen = scrolled - showing;
    let mut carried = Vec::new();
    let mut carried_bytes = 0;
    for back in 1..=unseen.min(CARRY_SCREENS * rows) {
        let Some(row) = row_back(back) else {
            break;
        };
        let mut line = Vec::new();
        render::row(row, &mut line);
        if carried_bytes + line.len() > CARRY_BYTES {
            break;
        }
        carried_bytes += line.len();
        carried.push(line);
    }
    carried.reverse();
    let skipped = unseen - carried.len();
    if skipped > 0 {
        let mut marker = SKIPPED_START.to_vec();
        marker.extend_from_slice(skipped.to_string().as_bytes());
        marker.extend_from_slice(SKIPPED_END);
        carried.insert(0, marker);
    }
    move_to(rows - 1, 0, &mut out);
    for feed in 0..showing + carried.len() {
        out.push(LINE_FEED);
        if let Some(line) = carried.get(feed) {
            out.push(CARRIAGE_RETURN);
            out.extend_from_slice(line);
        }
    }
    out
}

#[cfg(test)]
impl Emulator {
    /// Whether `other` shows what this does: every cell, the cursor, and
    /// the modes a page keeps in step.
    fn same_screen(&self, other: &Self) -> bool {
        let (grid, other_grid) = (self.term.grid(), other.term.grid());
        let modes = render::SYNCED_MODES.iter().fold(
            TermMode::ALT_SCREEN | TermMode::APP_KEYPAD,
            |modes, (mode, _)| modes | *mode,
        );
        grid.screen_lines() == other_grid.screen_lines()
            && (0..grid.screen_lines())
                .all(|line| same_row(&grid[Line(line as i32)], &other_grid[Line(line as i32)]))
            && grid.cursor.point == other_grid.cursor.point
            && grid.cursor.input_needs_wrap == other_grid.cursor.input_needs_wrap
            && self.term.mode().intersection(modes) == other.term.mode().intersection(modes)
            && self.term.cursor_style() == other.term.cursor_style()
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::pass::{SCHEME_REPORTS_OFF, SCHEME_REPORTS_ON};
    use super::*;

    const ROWS: u16 = 4;
    const COLUMNS: u16 = 20;
    const PAGE_HISTORY: usize = 100;
    const TITLE: &[u8] = b"\x1b]0;title\x1b\\";
    const CURSOR_QUERY: &[u8] = b"\x1b[6n";
    /// Where [`CURSOR_QUERY`] in [`ORDERED`] finds the cursor.
    const CURSOR_AT_QUERY: &[u8] = b"\x1b[1;3H\x1b[6n";
    const ORDERED: &[u8] = b"a\x1b]0;title\x1b\\b\x1b[6nc\x07\x07";
    const DRAWN: &[u8] = b"abc";
    const DEVICE_ATTRIBUTES: &[u8] = b"\x1b[c";
    const SCHEME_QUERY: &[u8] = b"\x1b[?996n";
    const SKIPPED_MARKER: &str = "[5 lines skipped]";
    const NEW_ROWS: u16 = 6;
    const NEW_COLUMNS: u16 = 30;
    const RTT: Duration = Duration::from_millis(100);
    const PAGE_LOST_TRACK: &str = "the page's screen differs from the emulator's";
    const PROMPT_START: &[u8] = b"\x1b]133;A\x07";
    const COMMAND_START: &[u8] = b"\x1b]133;C\x07";
    const COMMAND_END: &[u8] = b"\x1b]133;D;0\x07";
    const INLINE_IMAGE: &[u8] =
        b"\x1b]1337;File=inline=1;size=24;width=2;height=1;preserveAspectRatio=0:iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB\x07";
    const PICTURE_OF_THREE_ROWS: &[u8] =
        b"\x1b]1337;File=inline=1;size=24;height=3:iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB\x07";
    const PICTURE_OF_FIVE_ROWS: &[u8] = b"\x1bPq\"1;1;2;70#0~~\x1b\\";
    const NOT_A_PICTURE: &[u8] = b"\x1b]1337;File=inline=1;size=2;height=1:aGk=\x07";
    const SIXEL: &[u8] = b"\x1bPq#0;2;0;0;0#0~~@@vv\x1b\\";
    /// The cell the images in these tests go.
    const IMAGE_PLACE: &[u8] = b"\x1b[2;5H";

    /// What a page made of the frames it got: an emulator fed them, with
    /// scrollback.
    struct Page {
        syncing: Syncing,
        shown: Emulator,
        frames: Vec<Frame>,
    }

    impl Page {
        fn new() -> Self {
            Self {
                syncing: Syncing::default(),
                shown: Emulator::new(ROWS.into(), COLUMNS.into(), PAGE_HISTORY),
                frames: Vec::new(),
            }
        }

        /// Takes the frame due at `now`, or at the deadline it names.
        fn poll(&mut self, screen: &Screen, at: u64, now: Instant) -> Option<&Frame> {
            let mut poll = self.syncing.poll(screen, at, now, false);
            if let Poll::Wait(Some(due)) | Poll::Hold(Some(due)) = poll {
                poll = self.syncing.poll(screen, at, due, false);
            }
            match poll {
                Poll::Frame(frame) => {
                    self.shown.feed(&frame.body);
                    self.frames.push(frame);
                    let mirror = &self.syncing.mirror.as_ref().unwrap().emulator;
                    assert!(screen.emulator.same_screen(mirror), "{PAGE_LOST_TRACK}");
                    assert!(
                        screen.emulator.same_screen(&self.shown),
                        "{PAGE_LOST_TRACK}"
                    );
                    self.frames.last()
                }
                Poll::Wait(_) | Poll::Hold(_) => None,
            }
        }

        /// Takes frames, acknowledging each, until the page shows `screen`.
        fn catch_up(&mut self, screen: &Screen, at: u64, now: &mut Instant) {
            loop {
                *now += PACE_MAX;
                let Some(frame) = self.poll(screen, at, *now) else {
                    return;
                };
                let number = frame.number;
                *now += RTT;
                self.syncing.acked(number, *now);
            }
        }

        fn history(&self) -> Vec<String> {
            let history = self.shown.term.grid().history_size() as i32;
            (1..=history)
                .rev()
                .map(|back| self.shown.text(-back))
                .collect()
        }
    }

    fn screen_of(output: &[u8]) -> Screen {
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        screen.feed(output);
        screen
    }

    fn position(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap_or_else(|| {
                panic!(
                    "no {:?} in {:?}",
                    String::from_utf8_lossy(needle),
                    String::from_utf8_lossy(haystack)
                )
            })
    }

    fn count(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .filter(|window| *window == needle)
            .count()
    }

    #[test]
    fn output_after_a_quiet_spell_goes_at_once_and_the_next_waits_a_pace() {
        let start = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.poll(&screen, 0, start);
        page.syncing.acked(1, start);
        let quiet = start + PACE_MAX;

        screen.feed(b"a");
        let echo = page.poll(&screen, 1, quiet).map(|frame| frame.number);
        screen.feed(b"b");
        let next = page.syncing.poll(&screen, 2, quiet, false);

        assert_eq!(echo, Some(2));
        assert!(matches!(next, Poll::Hold(Some(due)) if due == quiet + PACE_MIN));
    }

    #[test]
    fn withheld_acks_hold_two_frames_and_output_meanwhile_goes_as_one() {
        let start = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        let mut at = 0;
        let mut feed = |screen: &mut Screen, output: &[u8]| {
            screen.feed(output);
            at += output.len() as u64;
            at
        };

        let first = page.poll(&screen, 0, start).map(|frame| frame.number);
        let at_one = feed(&mut screen, b"one ");
        let early = page.syncing.poll(&screen, at_one, start, false);
        let second = page
            .poll(&screen, at_one, start + PACE_MIN)
            .map(|frame| frame.number);
        let mut now = start + PACE_MIN;
        for word in [b"two ".as_slice(), b"three ", b"four"] {
            let at = feed(&mut screen, word);
            now += PACE_MAX;
            assert!(page.poll(&screen, at, now).is_none());
        }
        page.syncing.acked(1, now);
        let third = page
            .poll(&screen, at, now)
            .map(|frame| (frame.number, frame.at));

        assert!(matches!(early, Poll::Hold(Some(due)) if due == start + PACE_MIN));
        assert_eq!((first, second), (Some(1), Some(2)));
        assert_eq!(third, Some((3, at)));
        assert_eq!(page.syncing.in_flight.len(), FRAMES_IN_FLIGHT);
        assert_eq!(page.shown.text(0), "one two three four");
    }

    #[test]
    fn pace_follows_half_the_round_trip_within_bounds() {
        let start = Instant::now();
        let mut syncing = Syncing::default();
        syncing.in_flight.push_back((1, start));
        syncing.acked(1, start + RTT);
        let measured = syncing.pace();
        syncing.in_flight.push_back((2, start));
        syncing.acked(2, start + PACE_MAX * 100);
        let slow = syncing.pace();

        assert_eq!(Syncing::default().pace(), PACE_MIN);
        assert_eq!(measured, RTT / 2);
        assert_eq!(slow, PACE_MAX);
    }

    #[test_case(b"ls\r\n\x1b[1;34mdir\x1b[m  \x1b[32mexec\x1b[m\r\n$ " ; "coloured_listing")]
    #[test_case(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[1;1H~\r\n~\x1b[4;1H\"f\" 1L\x1b[1;1H\x1b[?1049l" ; "alternate_screen_in_and_out")]
    #[test_case(b"\x1b[2;3r\x1b[2;1Hone\r\ntwo\r\nthree\r\nfour\x1b[r" ; "scroll_region")]
    #[test_case(b"abcdef\x1b[1;2H\x1b[4hXY\x1b[4l" ; "insert_mode")]
    #[test_case("\u{4e2d}\u{6587}\u{4e2d}\u{6587}\u{4e2d}\u{6587}\u{4e2d}\u{6587}\u{4e2d}\u{6587}\u{4e2d}".as_bytes() ; "wide_characters_wrapping")]
    #[test_case(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\\r\n\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[5 q" ; "links_and_modes")]
    #[test_case(b"\x1b[?7lno wrap past the edge\x1b[?7h" ; "autowrap_off")]
    #[test_case(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\x1b[2J\x1b[Hseven" ; "clear_after_scrolling")]
    #[test_case(b"a line long enough to wrap twice on this screen\r\nnext" ; "soft_wrapped_lines")]
    #[test_case(b"wrapped once over the edge\x1b[1;1Hshort\x1b[K" ; "wrapped_line_rewritten")]
    fn page_shows_the_emulators_screen_after_every_frame(output: &[u8]) {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        let mut at = 0;

        for chunk in output.chunks(3) {
            screen.feed(chunk);
            at += chunk.len() as u64;
            page.catch_up(&screen, at, &mut now);
        }

        assert!(page.frames.len() > 1);
    }

    #[test]
    fn pass_through_comes_before_the_drawing_in_the_order_written() {
        let mut page = Page::new();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let now = Instant::now();
        page.poll(&screen, 0, now);
        screen.feed(ORDERED);

        let frame = page.poll(&screen, ORDERED.len() as u64, now).unwrap();

        let body = &frame.body;
        let title = position(body, TITLE);
        let query = position(body, CURSOR_AT_QUERY);
        let bell = position(body, &[pass::BEL]);
        let drawn = position(body, DRAWN);
        assert!(
            title < query && query < bell && bell < drawn,
            "{}",
            String::from_utf8_lossy(body)
        );
        assert_eq!(count(body, &[pass::BEL]), 1);
        assert_eq!(count(body, CURSOR_QUERY), 1);
    }

    #[test]
    fn a_new_page_gets_the_last_title_but_no_query_nor_prompt_mark_from_before_it_came() {
        let screen = screen_of(
            &[
                TITLE,
                DEVICE_ATTRIBUTES,
                PROMPT_START,
                b"\x1b[?1049hfull screen app",
            ]
            .concat(),
        );
        let mut page = Page::new();

        let frame = page.poll(&screen, 0, Instant::now()).unwrap();

        assert!(frame.body.starts_with(FULL_START));
        position(&frame.body, TITLE);
        assert_eq!(count(&frame.body, DEVICE_ATTRIBUTES), 0);
        assert_eq!(count(&frame.body, PROMPT_START), 0);
        assert!(page.shown.alternate());
    }

    #[test]
    fn a_page_that_took_unseen_output_gets_its_queries_after_the_rows_once() {
        let mut screen = screen_of(&[DEVICE_ATTRIBUTES, b"seen "].concat());
        let unseen_from = screen.pending_end();
        screen.feed(&[b"unseen".as_slice(), SCHEME_QUERY, PROMPT_START].concat());
        let mut page = Page {
            syncing: Syncing::answering(Some(unseen_from)),
            ..Page::new()
        };
        let now = Instant::now();

        let first = page.poll(&screen, 0, now).unwrap().body.clone();
        page.syncing.acked(1, now);
        screen.feed(b"!");
        let next = page.poll(&screen, 1, now + PACE_MAX).unwrap();

        assert_eq!(count(&first, DEVICE_ATTRIBUTES), 0);
        assert_eq!(count(&first, SCHEME_QUERY), 1);
        assert_eq!(count(&first, PROMPT_START), 0);
        assert!(position(&first, b"unseen") < position(&first, SCHEME_QUERY));
        assert_eq!(count(&next.body, SCHEME_QUERY), 0);
    }

    #[test_case(SCHEME_REPORTS_ON, SCHEME_REPORTS_ON ; "enabled")]
    #[test_case(SCHEME_REPORTS_OFF, SCHEME_REPORTS_OFF ; "disabled")]
    #[test_case(b"\x1bc", SCHEME_REPORTS_OFF ; "reset")]
    fn full_frames_restore_scheme_reports_without_replaying_queries(change: &[u8], mode: &[u8]) {
        let mut screen = screen_of(&[SCHEME_REPORTS_ON, SCHEME_QUERY, change].concat());
        let mut syncing = Syncing::default();
        let first = syncing.render(&screen);
        screen.resize(NEW_ROWS, NEW_COLUMNS, Pixels::default());
        let resized = syncing.render(&screen);
        for frame in [first, resized] {
            assert_eq!(count(&frame, mode), 1);
            assert_eq!(count(&frame, SCHEME_QUERY), 0);
        }
        let live = [SCHEME_REPORTS_OFF, SCHEME_QUERY, SCHEME_REPORTS_ON].concat();
        screen.feed(&live);
        assert!(syncing.render(&screen).starts_with(&live));
    }

    #[test]
    fn rows_scrolled_off_reach_the_page_scrollback_with_a_marker_for_those_skipped() {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let lines: Vec<String> = (0..20).map(|line| format!("line {line:02}")).collect();
        let output = lines
            .iter()
            .map(|line| format!("{line}\r\n"))
            .collect::<String>();

        screen.feed(output.as_bytes());
        page.catch_up(&screen, output.len() as u64, &mut now);

        let shown = usize::from(ROWS);
        let carried = 2 * shown;
        let scrolled = lines.len() - (shown - 1);
        let expected: Vec<String> = lines[..shown]
            .iter()
            .cloned()
            .chain([SKIPPED_MARKER.to_owned()])
            .chain(lines[scrolled - carried..scrolled].iter().cloned())
            .collect();
        assert_eq!(page.history(), expected);
    }

    #[test]
    fn rows_that_scrolled_while_the_page_watched_keep_their_order() {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        let mut at = 0;
        let lines: Vec<String> = (0..10).map(|line| format!("row {line}")).collect();

        for line in &lines {
            let output = format!("{line}\r\n");
            screen.feed(output.as_bytes());
            at += output.len() as u64;
            page.catch_up(&screen, at, &mut now);
        }

        let scrolled = lines.len() - (usize::from(ROWS) - 1);
        assert_eq!(page.history(), lines[..scrolled]);
    }

    /// Every mark between two frames reaches the page after the rows, in
    /// order, the start of a prompt with the cursor on its line, which a
    /// scroll since moved up a row.
    #[test]
    fn prompt_marks_follow_the_rows_on_the_lines_they_mark() {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let output = [
            b"one\r\n".as_slice(),
            COMMAND_END,
            b"\r\n",
            PROMPT_START,
            b"$ ls\r\n",
            COMMAND_START,
            b"out\r\nend",
        ]
        .concat();
        screen.feed(&output);

        let frame = page.poll(&screen, output.len() as u64, now).unwrap();

        let body = &frame.body;
        let drawn = position(body, b"end");
        let end = position(body, COMMAND_END);
        let start = position(body, &[b"\x1b[2;1H".as_slice(), PROMPT_START].concat());
        let command = position(body, COMMAND_START);
        assert!(
            drawn < end && end < start && start < command,
            "{}",
            String::from_utf8_lossy(body)
        );
        for mark in [COMMAND_END, PROMPT_START, COMMAND_START] {
            assert_eq!(count(body, mark), 1);
        }
    }

    #[test]
    fn a_prompt_start_whose_line_scrolled_off_goes_unsent_but_later_marks_go() {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let output = [
            PROMPT_START,
            b"$ seq 5\r\n1\r\n2\r\n3\r\n4\r\n5".as_slice(),
            COMMAND_END,
        ]
        .concat();
        screen.feed(&output);

        let frame = page.poll(&screen, output.len() as u64, now).unwrap();

        assert_eq!(count(&frame.body, PROMPT_START), 0);
        assert_eq!(count(&frame.body, COMMAND_END), 1);
    }

    /// An image the program drew over blank cells, as Caudra's own TUI
    /// does, reaches the page after the rows, where it was drawn, and the
    /// cursor goes back after it.
    #[test_case(INLINE_IMAGE ; "inline_image")]
    #[test_case(SIXEL ; "sixel")]
    fn an_image_follows_the_rows_where_it_was_drawn(image: &[u8]) {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let output = [
            b"one\r\ntwo".as_slice(),
            IMAGE_PLACE,
            image,
            b"\x1b[4;1Hend",
        ]
        .concat();
        screen.feed(&output);

        let frame = page.poll(&screen, output.len() as u64, now).unwrap();

        let body = &frame.body;
        let drawn = position(body, b"end");
        let placed = position(body, &[IMAGE_PLACE, image].concat());
        let cursor = position(body, b"\x1b[4;4H");
        assert!(
            drawn < placed && placed < cursor,
            "{}",
            String::from_utf8_lossy(body)
        );
        assert_eq!(count(body, image), 1);
    }

    #[test_case(1, Some(b"\x1b[1;5H") ; "moved_up_a_row")]
    #[test_case(2, None ; "scrolled_off")]
    fn an_image_moves_up_with_its_row_and_goes_unsent_once_it_left(
        scrolls: usize,
        place: Option<&[u8]>,
    ) {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let scrolling = "\n".repeat(scrolls);
        let output = [
            IMAGE_PLACE,
            INLINE_IMAGE,
            b"\x1b[4;1H",
            scrolling.as_bytes(),
        ]
        .concat();
        screen.feed(&output);

        let frame = page.poll(&screen, output.len() as u64, now).unwrap();

        let sent = place.map(|place| [place, INLINE_IMAGE].concat());
        assert_eq!(
            count(&frame.body, INLINE_IMAGE),
            usize::from(sent.is_some())
        );
        if let Some(sent) = sent {
            position(&frame.body, &sent);
        }
    }

    #[test]
    fn an_image_on_the_other_screen_goes_unsent() {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let output = [b"\x1b[?1049h".as_slice(), INLINE_IMAGE, ALTERNATE_OFF].concat();
        screen.feed(&output);

        let frame = page.poll(&screen, output.len() as u64, now).unwrap();

        assert_eq!(count(&frame.body, INLINE_IMAGE), 0);
    }

    /// As xterm's image support does, a picture leaves the cursor on its
    /// last row, in the column it started in, scrolling the screen when it
    /// reaches past the bottom, and the page gets it where it then fits.
    #[test_case(b"\x1b[1;3H", 0, &[] ; "on_the_screen")]
    #[test_case(b"\x1b[4;3H", 1, &["one", "two"] ; "past_the_bottom_row")]
    fn a_picture_leaves_the_cursor_on_its_last_row(
        start: &[u8],
        top: usize,
        scrolled_off: &[&str],
    ) {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let output = [
            b"one\x1b[2;1Htwo".as_slice(),
            start,
            PICTURE_OF_THREE_ROWS,
            b"after",
        ]
        .concat();
        screen.feed(&output);

        page.catch_up(&screen, output.len() as u64, &mut now);

        let mut placed = Vec::new();
        move_to(top, 2, &mut placed);
        placed.extend_from_slice(PICTURE_OF_THREE_ROWS);
        let sent: Vec<u8> = page
            .frames
            .iter()
            .flat_map(|frame| frame.body.clone())
            .collect();
        position(&sent, &placed);
        assert_eq!(page.shown.text(top as i32 + 2), "  after");
        assert_eq!(page.history(), scrolled_off);
    }

    #[test]
    fn a_picture_taller_than_the_screen_moves_the_cursor_but_goes_unsent() {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);
        let output = [PICTURE_OF_FIVE_ROWS, b"after"].concat();
        screen.feed(&output);

        page.catch_up(&screen, output.len() as u64, &mut now);

        let body = &page.frames.last().unwrap().body;
        assert_eq!(count(body, PICTURE_OF_FIVE_ROWS), 0);
        assert_eq!(page.shown.text(i32::from(ROWS) - 1), "after");
    }

    #[test]
    fn data_that_is_no_picture_goes_unsent_and_leaves_the_cursor() {
        let screen = screen_of(&[NOT_A_PICTURE, b"after"].concat());

        assert_eq!(screen.pending.end(), 0);
        assert_eq!(screen.emulator.text(0), "after");
    }

    /// A resize on the alternate screen reflows the primary screen's
    /// history, which is no scrolling to push once the app leaves.
    #[test_case(COLUMNS / 2 ; "narrower")]
    #[test_case(COLUMNS * 2 ; "wider")]
    fn leaving_the_alternate_screen_after_a_resize_pushes_no_rows(columns: u16) {
        let mut now = Instant::now();
        let mut screen = Screen::new(ROWS, COLUMNS, Pixels::default());
        let mut page = Page::new();
        let mut output = (0..10)
            .map(|line| format!("line {line} wraps past the edge\r\n"))
            .collect::<String>()
            .into_bytes();
        output.extend_from_slice(b"\x1b[?1049happ");
        screen.feed(&output);
        page.catch_up(&screen, output.len() as u64, &mut now);

        screen.resize(ROWS, columns, Pixels::default());
        page.shown.term.resize(Size {
            rows: ROWS.into(),
            columns: columns.into(),
        });
        page.catch_up(&screen, output.len() as u64, &mut now);
        let (scrolled, history) = (screen.scrolled, page.history());
        screen.feed(ALTERNATE_OFF);
        page.catch_up(
            &screen,
            (output.len() + ALTERNATE_OFF.len()) as u64,
            &mut now,
        );

        assert_eq!(screen.scrolled, scrolled);
        assert_eq!(page.history(), history);
    }

    #[test]
    fn a_resize_sends_the_whole_screen_again() {
        let mut now = Instant::now();
        let mut screen = screen_of(b"before\r\n$ ");
        let mut page = Page::new();
        page.catch_up(&screen, 0, &mut now);

        screen.resize(NEW_ROWS, NEW_COLUMNS, Pixels::default());
        page.shown.term.resize(Size {
            rows: NEW_ROWS.into(),
            columns: NEW_COLUMNS.into(),
        });
        let frame = page.poll(&screen, 0, now).unwrap();

        assert!(frame.body.starts_with(FULL_START));
        assert_eq!(page.shown.rows(), usize::from(NEW_ROWS));
    }

    #[test_case(b"abc", &[b"abc"] ; "one_message")]
    #[test_case(b"", &[b""] ; "empty_body")]
    #[test_case(b"abcdefgh", &[b"abc", b"def", b"gh"] ; "parts")]
    fn frame_messages_carry_the_header_and_tag_all_but_the_last_as_parts(
        body: &[u8],
        parts: &[&[u8]],
    ) {
        const PART_BODY: usize = 3;
        let frame = Frame {
            number: 7,
            at: 300,
            body: body.to_vec(),
        };

        let messages: Vec<Vec<u8>> = frame.messages(FRAME_HEADER_BYTES + PART_BODY).collect();

        let expected: Vec<Vec<u8>> = parts
            .iter()
            .enumerate()
            .map(|(index, part)| {
                let tag = if index + 1 == parts.len() {
                    SYNC_TAG
                } else {
                    FRAME_PART_TAG
                };
                [&[tag][..], &7u32.to_be_bytes(), &300u64.to_be_bytes(), part].concat()
            })
            .collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn rows_beyond_what_history_counts_at_once_are_all_counted() {
        let lines = 10 * history_limit(ROWS.into());
        let screen = screen_of("x\r\n".repeat(lines).as_bytes());

        assert_eq!(screen.scrolled, (lines - (usize::from(ROWS) - 1)) as u64);
    }

    #[test_case(b"\x1b[999S" ; "scroll_up")]
    #[test_case(b"\x1b[H\x1b[999M" ; "delete_lines")]
    fn sequences_that_each_scroll_a_screen_are_all_counted(sequence: &[u8]) {
        const TALL: u16 = 999;
        const TIMES: u64 = 100;
        let mut screen = Screen::new(TALL, COLUMNS, Pixels::default());

        screen.feed(&sequence.repeat(TIMES as usize));

        assert_eq!(screen.scrolled, TIMES * u64::from(TALL));
    }
}
