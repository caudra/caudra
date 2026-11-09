//! Escape sequences that turn the screen a page shows into the emulator's:
//! whole rows where any cell differs, the cursor, and the modes xterm
//! needs to draw and encode keys as the program expects.

use std::io::Write;

use alacritty_terminal::grid::{Dimensions, Grid, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{Color, CursorShape, CursorStyle, NamedColor};

/// Flags that say how a cell lies in its row, not how it draws.
const LAYOUT_FLAGS: Flags = Flags::WRAPLINE.union(Flags::LEADING_WIDE_CHAR_SPACER);
const WIDTH_FLAGS: Flags = Flags::WIDE_CHAR.union(Flags::WIDE_CHAR_SPACER);
const SGR_FLAGS: [(Flags, &str); 11] = [
    (Flags::BOLD, "1"),
    (Flags::DIM, "2"),
    (Flags::ITALIC, "3"),
    (Flags::UNDERLINE, "4"),
    (Flags::DOUBLE_UNDERLINE, "4:2"),
    (Flags::UNDERCURL, "4:3"),
    (Flags::DOTTED_UNDERLINE, "4:4"),
    (Flags::DASHED_UNDERLINE, "4:5"),
    (Flags::INVERSE, "7"),
    (Flags::HIDDEN, "8"),
    (Flags::STRIKEOUT, "9"),
];
/// The DEC private modes a page keeps in step, and their numbers.
pub(super) const SYNCED_MODES: [(TermMode, u16); 10] = [
    (TermMode::SHOW_CURSOR, 25),
    (TermMode::APP_CURSOR, 1),
    (TermMode::BRACKETED_PASTE, 2004),
    (TermMode::MOUSE_REPORT_CLICK, 1000),
    (TermMode::MOUSE_DRAG, 1002),
    (TermMode::MOUSE_MOTION, 1003),
    (TermMode::UTF8_MOUSE, 1005),
    (TermMode::SGR_MOUSE, 1006),
    (TermMode::FOCUS_IN_OUT, 1004),
    (TermMode::ALTERNATE_SCROLL, 1007),
];
const MOUSE_OFF: &[u8] = b"\x1b[?1000l\x1b[?1002l\x1b[?1003l";
const MODE_START: &[u8] = b"\x1b[?";
const MODE_SET: u8 = b'h';
const MODE_RESET: u8 = b'l';
const KEYPAD_ON: &[u8] = b"\x1b=";
const KEYPAD_OFF: &[u8] = b"\x1b>";
const SGR_START: &[u8] = b"\x1b[0";
const SGR_END: u8 = b'm';
pub(super) const PEN_RESET: &[u8] = b"\x1b[m";
const LINK_START: &[u8] = b"\x1b]8;id=";
const LINK_URI: u8 = b';';
const STRING_END: &[u8] = b"\x1b\\";
const LINK_END: &[u8] = b"\x1b]8;;\x1b\\";
const ERASE_RIGHT: &[u8] = b"\x1b[K";
const CSI_START: &[u8] = b"\x1b[";
const POSITION_SEPARATOR: u8 = b';';
const POSITION_END: u8 = b'H';
const CURSOR_STYLE_END: &[u8] = b" q";
const BLANK: char = ' ';
const BASIC_COLOURS: u16 = 8;
const NAMED_COLOURS: u16 = 16;
const FOREGROUND_BASE: u16 = 30;
const BACKGROUND_BASE: u16 = 40;
const BRIGHT_OFFSET: u16 = 60;
const FOREGROUND_EXTENDED: u16 = 38;
const BACKGROUND_EXTENDED: u16 = 48;
const UNDERLINE_EXTENDED: u16 = 58;
/// DECSCUSR numbers of a blinking block, underline and bar; one more is
/// the steady shape.
const BLOCK_STYLE: u8 = 1;
const UNDERLINE_STYLE: u8 = 3;
const BAR_STYLE: u8 = 5;

/// How a cell draws, and the link it opens.
#[derive(Clone, PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
    link: Option<Hyperlink>,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
            underline: None,
            link: None,
        }
    }
}

impl Pen {
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags.difference(LAYOUT_FLAGS.union(WIDTH_FLAGS)),
            underline: cell.underline_color(),
            link: cell.hyperlink(),
        }
    }

    /// Writes what turns pen `from` into this one.
    fn change(&self, from: &Self, out: &mut Vec<u8>) {
        if self.link != from.link {
            match &self.link {
                Some(link) => {
                    out.extend_from_slice(LINK_START);
                    out.extend_from_slice(link.id().as_bytes());
                    out.push(LINK_URI);
                    out.extend_from_slice(link.uri().as_bytes());
                    out.extend_from_slice(STRING_END);
                }
                None => out.extend_from_slice(LINK_END),
            }
        }
        if (self.fg, self.bg, self.flags, self.underline)
            == (from.fg, from.bg, from.flags, from.underline)
        {
            return;
        }
        out.extend_from_slice(SGR_START);
        for (flag, code) in SGR_FLAGS {
            if self.flags.contains(flag) {
                let _ = write!(out, ";{code}");
            }
        }
        colour(out, self.fg, Some(FOREGROUND_BASE), FOREGROUND_EXTENDED);
        colour(out, self.bg, Some(BACKGROUND_BASE), BACKGROUND_EXTENDED);
        if let Some(underline) = self.underline {
            colour(out, underline, None, UNDERLINE_EXTENDED);
        }
        out.push(SGR_END);
    }
}

/// An SGR colour: the short code from `base` for the sixteen named colours
/// where there is one, else the extended form.
fn colour(out: &mut Vec<u8>, colour: Color, base: Option<u16>, extended: u16) {
    match colour {
        Color::Named(name) => {
            let index = name as u16;
            match base {
                _ if index >= NAMED_COLOURS => {}
                Some(base) if index < BASIC_COLOURS => {
                    let _ = write!(out, ";{}", base + index);
                }
                Some(base) => {
                    let _ = write!(out, ";{}", base + BRIGHT_OFFSET + index - BASIC_COLOURS);
                }
                None => {
                    let _ = write!(out, ";{extended}:5:{index}");
                }
            }
        }
        Color::Indexed(index) => {
            let _ = write!(out, ";{extended};5;{index}");
        }
        Color::Spec(rgb) => {
            let _ = write!(out, ";{extended};2;{};{};{}", rgb.r, rgb.g, rgb.b);
        }
    }
}

fn blank(cell: &Cell) -> bool {
    cell.c == BLANK && cell.zerowidth().is_none() && Pen::of(cell) == Pen::default()
}

fn same_cell(a: &Cell, b: &Cell) -> bool {
    a.c == b.c
        && a.fg == b.fg
        && a.bg == b.bg
        && a.flags.difference(LAYOUT_FLAGS) == b.flags.difference(LAYOUT_FLAGS)
        && a.zerowidth() == b.zerowidth()
        && a.underline_color() == b.underline_color()
        && a.hyperlink() == b.hyperlink()
}

/// Whether the row goes on into the next, as text that wrapped.
fn wrapped(row: &Row<Cell>) -> bool {
    row.into_iter()
        .last()
        .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
}

pub(super) fn same_row(a: &Row<Cell>, b: &Row<Cell>) -> bool {
    wrapped(a) == wrapped(b) && a.into_iter().zip(b).all(|(a, b)| same_cell(a, b))
}

fn write_cell(cell: &Cell, out: &mut Vec<u8>) {
    let shown = if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
        BLANK
    } else {
        cell.c
    };
    let mut utf8 = [0; 4];
    out.extend_from_slice(shown.encode_utf8(&mut utf8).as_bytes());
    for &mark in cell.zerowidth().unwrap_or_default() {
        out.extend_from_slice(mark.encode_utf8(&mut utf8).as_bytes());
    }
}

/// Writes `row` from the cursor's column, then erases what is left of it
/// past its last drawn cell, or, `whole`, writes every cell so the next
/// one written wraps.
fn draw_row(row: &Row<Cell>, whole: bool, out: &mut Vec<u8>, pen: &mut Pen) {
    let columns = row.len();
    let end = if whole {
        columns
    } else {
        (0..columns)
            .rev()
            .find(|&column| !blank(&row[Column(column)]))
            .map_or(0, |last| last + 1)
    };
    for cell in row.into_iter().take(end) {
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let next = Pen::of(cell);
        next.change(pen, out);
        *pen = next;
        write_cell(cell, out);
    }
    if end < columns {
        Pen::default().change(pen, out);
        *pen = Pen::default();
        out.extend_from_slice(ERASE_RIGHT);
    }
}

/// `row` on its own, from the cursor's column, ending with the pen reset.
pub(super) fn row(row: &Row<Cell>, out: &mut Vec<u8>) {
    let mut pen = Pen::default();
    draw_row(row, false, out, &mut pen);
    Pen::default().change(&pen, out);
}

pub(super) fn move_to(line: usize, column: usize, out: &mut Vec<u8>) {
    out.extend_from_slice(CSI_START);
    let _ = write!(out, "{}", line + 1);
    out.push(POSITION_SEPARATOR);
    let _ = write!(out, "{}", column + 1);
    out.push(POSITION_END);
}

/// Rewrites each row of `current` that differs from `shown`. A row that
/// wrapped is written whole and the next straight after it, so the page's
/// terminal wraps it too and knows the two for one line.
pub(super) fn rows(current: &Grid<Cell>, shown: &Grid<Cell>, out: &mut Vec<u8>) {
    let lines = current.screen_lines();
    let mut pen = Pen::default();
    let mut wrapping = false;
    for line in 0..lines {
        let row = &current[Line(line as i32)];
        if !wrapping {
            if same_row(row, &shown[Line(line as i32)]) {
                continue;
            }
            move_to(line, 0, out);
        }
        wrapping = wrapped(row) && line + 1 < lines;
        draw_row(row, wrapping, out, &mut pen);
    }
    Pen::default().change(&pen, out);
}

/// Puts the cursor where it is in `current`, pending a wrap where it is.
pub(super) fn cursor(current: &Grid<Cell>, out: &mut Vec<u8>) {
    let mut pen = Pen::default();
    let cursor = &current.cursor;
    let line = cursor.point.line;
    let mut column = cursor.point.column;
    if cursor.input_needs_wrap {
        if current[line][column]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
            && column.0 > 0
        {
            column = Column(column.0 - 1);
        }
        let cell = &current[line][column];
        move_to(line.0 as usize, column.0, out);
        let next = Pen::of(cell);
        next.change(&pen, out);
        pen = next;
        write_cell(cell, out);
    } else {
        move_to(line.0 as usize, column.0, out);
    }
    Pen::default().change(&pen, out);
}

/// Writes the modes of `current` that differ from `shown`, or all of them
/// when what the page has is not known.
pub(super) fn modes(current: TermMode, shown: Option<TermMode>, out: &mut Vec<u8>) {
    let differs =
        |mode: TermMode| shown.is_none_or(|shown| shown.contains(mode) != current.contains(mode));
    let mouse_changed = shown.is_none_or(|shown| {
        shown.intersection(TermMode::MOUSE_MODE) != current.intersection(TermMode::MOUSE_MODE)
    });
    if mouse_changed {
        out.extend_from_slice(MOUSE_OFF);
    }
    for (mode, number) in SYNCED_MODES {
        let write = if TermMode::MOUSE_MODE.contains(mode) {
            mouse_changed && current.contains(mode)
        } else {
            differs(mode)
        };
        if write {
            out.extend_from_slice(MODE_START);
            let _ = write!(out, "{number}");
            out.push(if current.contains(mode) {
                MODE_SET
            } else {
                MODE_RESET
            });
        }
    }
    if differs(TermMode::APP_KEYPAD) {
        out.extend_from_slice(if current.contains(TermMode::APP_KEYPAD) {
            KEYPAD_ON
        } else {
            KEYPAD_OFF
        });
    }
}

/// Writes the cursor's shape when it differs from `shown`, or when what the
/// page has is not known.
pub(super) fn cursor_style(current: CursorStyle, shown: Option<CursorStyle>, out: &mut Vec<u8>) {
    if shown == Some(current) {
        return;
    }
    let blinking = match current.shape {
        CursorShape::Underline => UNDERLINE_STYLE,
        CursorShape::Beam => BAR_STYLE,
        CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => BLOCK_STYLE,
    };
    let style = blinking + u8::from(!current.blinking);
    out.extend_from_slice(CSI_START);
    let _ = write!(out, "{style}");
    out.extend_from_slice(CURSOR_STYLE_END);
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::grid::Dimensions;
    use test_case::test_case;

    use super::super::Emulator;
    use super::*;

    const ROWS: usize = 4;
    const COLUMNS: usize = 10;

    fn emulator(output: &[u8]) -> Emulator {
        let mut emulator = Emulator::new(ROWS, COLUMNS, 0);
        emulator.feed(output);
        emulator
    }

    /// What `rows` writes takes a blank emulator to `output`'s screen.
    #[test_case(b"plain" ; "plain_text")]
    #[test_case(b"\x1b[1;3;4:3;31;48;5;200;58;2;1;2;3mstyled\x1b[m" ; "every_attribute")]
    #[test_case(b"\x1b[9;2;8;7;94mlit\x1b[38;2;10;20;30mrgb" ; "bright_and_true_colours")]
    #[test_case("wide \u{4e2d}\u{6587} e\u{301}".as_bytes() ; "wide_and_combining")]
    #[test_case(b"\x1b]8;id=a;https://example.com\x1b\\link\x1b]8;;\x1b\\ text" ; "hyperlink")]
    #[test_case(b"0123456789" ; "pending_wrap")]
    #[test_case("012345678\u{4e2d}".as_bytes() ; "pending_wrap_after_a_wide_character")]
    #[test_case(b"\x1b[44m   \x1b[m\x1b[2;3Hx" ; "coloured_blanks")]
    fn rows_reproduce_the_screen(output: &[u8]) {
        let current = emulator(output);
        let mut shown = emulator(b"");
        let mut out = Vec::new();

        rows(current.term.grid(), shown.term.grid(), &mut out);
        shown.feed(&out);

        assert!(
            current.same_screen(&shown),
            "{}",
            String::from_utf8_lossy(&out)
        );
        assert_eq!(
            current.term.grid().cursor.input_needs_wrap,
            shown.term.grid().cursor.input_needs_wrap
        );
    }

    #[test]
    fn unchanged_rows_are_not_written() {
        let current = emulator(b"one\r\ntwo");
        let shown = emulator(b"one\r\nold");
        let mut out = Vec::new();

        rows(current.term.grid(), shown.term.grid(), &mut out);

        let written = String::from_utf8_lossy(&out);
        assert!(
            written.contains("two") && !written.contains("one"),
            "{written}"
        );
        assert_eq!(current.term.grid().screen_lines(), ROWS);
    }

    #[test_case(b"\x1b[?1h\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b=\x1b[?25l" ; "set")]
    #[test_case(b"" ; "defaults")]
    fn modes_reproduce_what_the_page_needs(output: &[u8]) {
        let current = emulator(output);
        let mut shown = emulator(b"\x1b[?1000h\x1b[?1004h");
        let mut out = Vec::new();

        modes(*current.term.mode(), None, &mut out);
        cursor_style(current.term.cursor_style(), None, &mut out);
        shown.feed(&out);

        assert!(
            current.same_screen(&shown),
            "{}",
            String::from_utf8_lossy(&out)
        );
    }

    #[test_case(b"\x1b[5 q" ; "blinking_bar")]
    #[test_case(b"\x1b[4 q" ; "steady_underline")]
    fn cursor_shape_reaches_the_page(output: &[u8]) {
        let current = emulator(output);
        let mut shown = emulator(b"");
        let mut out = Vec::new();

        cursor_style(
            current.term.cursor_style(),
            Some(shown.term.cursor_style()),
            &mut out,
        );
        shown.feed(&out);

        assert_eq!(current.term.cursor_style(), shown.term.cursor_style());
    }
}
