use std::sync::Arc;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::selection::SelectionRange;
use alacritty_terminal::term::TermDamage;
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{Color, CursorShape as AlacrittyCursorShape, NamedColor, Rgb};

use crate::theme::{argb, dim};
use crate::{State, TerminalModes};

const BLANK: char = ' ';
const STYLE_FLAGS: Flags = Flags::INVERSE
    .union(Flags::BOLD)
    .union(Flags::ITALIC)
    .union(Flags::ALL_UNDERLINES)
    .union(Flags::DIM)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT);

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Underline {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl From<Flags> for Underline {
    fn from(flags: Flags) -> Self {
        if flags.contains(Flags::DOUBLE_UNDERLINE) {
            Underline::Double
        } else if flags.contains(Flags::UNDERCURL) {
            Underline::Curly
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            Underline::Dotted
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            Underline::Dashed
        } else if flags.contains(Flags::UNDERLINE) {
            Underline::Single
        } else {
            Underline::None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

impl From<AlacrittyCursorShape> for CursorShape {
    fn from(shape: AlacrittyCursorShape) -> Self {
        match shape {
            AlacrittyCursorShape::Block => CursorShape::Block,
            AlacrittyCursorShape::Underline => CursorShape::Underline,
            AlacrittyCursorShape::Beam => CursorShape::Beam,
            AlacrittyCursorShape::HollowBlock => CursorShape::HollowBlock,
            AlacrittyCursorShape::Hidden => CursorShape::Hidden,
        }
    }
}

/// The cursor in viewport cells. Its shape is Hidden when the program hid it or it is scrolled out of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct Cursor {
    pub row: u16,
    pub column: u16,
    pub shape: CursorShape,
    pub blinking: bool,
    /// The cursor covers a wide character, two cells.
    pub wide: bool,
    pub color: u32,
}

/// Cells of one style. `text` holds `columns` cells, each a character and its combining marks, except that a
/// wide character is a run of its own with `columns` 2. Inverse, dim, hidden and bold-as-bright are already
/// resolved into the colors.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TextRun {
    pub column: u16,
    pub columns: u16,
    pub single_cell: bool,
    pub text: String,
    pub foreground: u32,
    pub background: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: Underline,
    pub underline_color: Option<u32>,
    pub strikeout: bool,
    pub selected: bool,
    pub hyperlink: Option<String>,
}

/// One viewport row. Fill it with `Frame::background`, then draw its runs: blank runs on the default
/// background are left out.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FrameLine {
    pub row: u16,
    pub runs: Vec<TextRun>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Frame {
    pub columns: u16,
    pub rows: u16,
    /// How many lines the view is scrolled into the scrollback.
    pub display_offset: u32,
    pub history_lines: u32,
    /// Every row is in `lines`; otherwise only the rows that changed since the last render.
    pub full: bool,
    pub lines: Vec<FrameLine>,
    pub cursor: Cursor,
    pub foreground: u32,
    pub background: u32,
    pub modes: TerminalModes,
}

#[derive(PartialEq)]
struct Style {
    foreground: u32,
    background: u32,
    bold: bool,
    italic: bool,
    underline: Underline,
    underline_color: Option<u32>,
    strikeout: bool,
    selected: bool,
    hyperlink: Option<Hyperlink>,
}

struct Run {
    column: usize,
    columns: usize,
    text: String,
    isolated: bool,
    style: Style,
}

impl Run {
    /// Whether blank cells of this run look the same as the line's background fill.
    fn is_plain(&self, background: u32) -> bool {
        let style = &self.style;
        !self.isolated
            && style.background == background
            && !style.selected
            && style.underline == Underline::None
            && !style.strikeout
            && style.hyperlink.is_none()
    }

    fn is_blank(&self, background: u32) -> bool {
        self.is_plain(background) && self.text.chars().all(|character| character == BLANK)
    }

    /// Drops the blank cells on the default background that end a line, which Alacritty keeps as spaces.
    fn trim_trailing_blanks(&mut self, background: u32) {
        if self.is_plain(background) {
            let trimmed = self.text.trim_end_matches(BLANK).len();
            self.columns -= self.text.len() - trimmed;
            self.text.truncate(trimmed);
        }
    }

    fn into_text_run(self) -> TextRun {
        let style = self.style;
        TextRun {
            column: to_u16(self.column),
            columns: to_u16(self.columns),
            single_cell: self.isolated || self.columns == 1,
            text: self.text,
            foreground: style.foreground,
            background: style.background,
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            underline_color: style.underline_color,
            strikeout: style.strikeout,
            selected: style.selected,
            hyperlink: style.hyperlink.map(|link| link.uri().to_owned()),
        }
    }
}

impl State {
    pub(crate) fn render(&mut self, force_full: bool) -> Frame {
        let rows = self.term.screen_lines();
        let damaged = match self.term.damage() {
            TermDamage::Full => None,
            TermDamage::Partial(lines) => Some(
                lines
                    .map(|line| line.line)
                    .filter(|row| *row < rows)
                    .collect(),
            ),
        };
        self.term.reset_damage();
        let full = force_full || self.full_redraw || damaged.is_none();
        self.full_redraw = false;
        let rows_to_draw: Vec<usize> = match damaged {
            Some(rows_changed) if !full => rows_changed,
            _ => (0..rows).collect(),
        };

        let selection = self
            .term
            .selection
            .as_ref()
            .and_then(|selection| selection.to_range(&self.term));
        let background = self.named(NamedColor::Background);
        let lines = rows_to_draw
            .into_iter()
            .map(|row| self.render_line(row, selection.as_ref(), background))
            .collect();
        let grid = self.term.grid();
        Frame {
            columns: to_u16(self.term.columns()),
            rows: to_u16(rows),
            display_offset: to_u32(grid.display_offset()),
            history_lines: to_u32(grid.history_size()),
            full,
            lines,
            cursor: self.cursor(),
            foreground: self.named(NamedColor::Foreground),
            background,
            modes: (*self.term.mode()).into(),
        }
    }

    fn named(&self, color: NamedColor) -> u32 {
        argb(self.palette.color(self.term.colors(), color as usize))
    }

    fn render_line(
        &self,
        row: usize,
        selection: Option<&SelectionRange>,
        background: u32,
    ) -> FrameLine {
        let grid = self.term.grid();
        let line = Line(row as i32 - grid.display_offset() as i32);
        let cells = &grid[line];
        let mut runs = Vec::new();
        let mut current: Option<Run> = None;
        let mut previous: Option<(&Cell, bool)> = None;
        for column in 0..grid.columns() {
            let cell = &cells[Column(column)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let selected =
                selection.is_some_and(|range| range.contains(Point::new(line, Column(column))));
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let isolated = wide || cell.zerowidth().is_some_and(|marks| !marks.is_empty());
            let character = if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                BLANK
            } else {
                cell.c
            };
            let styled_like_previous =
                previous
                    .replace((cell, selected))
                    .is_some_and(|(before, was_selected)| {
                        was_selected == selected && same_attributes(before, cell)
                    });
            if let Some(run) = current
                .as_mut()
                .filter(|run| styled_like_previous && !isolated && !run.isolated)
            {
                run.columns += 1;
                push_cell(&mut run.text, character, cell);
                continue;
            }
            let style = self.style(cell, selected);
            match current.as_mut() {
                Some(run) if !isolated && !run.isolated && run.style == style => {
                    run.columns += 1;
                    push_cell(&mut run.text, character, cell);
                }
                _ => {
                    runs.extend(current.take());
                    let mut text = String::new();
                    push_cell(&mut text, character, cell);
                    current = Some(Run {
                        column,
                        columns: if wide { 2 } else { 1 },
                        text,
                        isolated,
                        style,
                    });
                }
            }
        }
        if let Some(mut run) = current {
            run.trim_trailing_blanks(background);
            runs.push(run);
        }
        FrameLine {
            row: to_u16(row),
            runs: runs
                .into_iter()
                .filter(|run| !run.is_blank(background))
                .map(Run::into_text_run)
                .collect(),
        }
    }

    fn style(&self, cell: &Cell, selected: bool) -> Style {
        let colors = self.term.colors();
        let flags = cell.flags;
        let mut foreground = argb(self.foreground(cell));
        let mut background = argb(self.palette.resolve(colors, cell.bg));
        if flags.contains(Flags::INVERSE) {
            (foreground, background) = (background, foreground);
        }
        if flags.contains(Flags::HIDDEN) {
            foreground = background;
        }
        Style {
            foreground,
            background,
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            underline: flags.into(),
            underline_color: cell
                .underline_color()
                .map(|color| argb(self.palette.resolve(colors, color))),
            strikeout: flags.contains(Flags::STRIKEOUT),
            selected,
            hyperlink: cell.hyperlink(),
        }
    }

    /// The foreground as Alacritty draws it, with bold as bright and dim applied.
    fn foreground(&self, cell: &Cell) -> Rgb {
        let colors = self.term.colors();
        let bold_is_bright = self.palette.bold_is_bright();
        let weight = cell.flags & Flags::DIM_BOLD;
        match cell.fg {
            Color::Spec(rgb) if weight == Flags::DIM => dim(rgb),
            Color::Spec(rgb) => rgb,
            Color::Named(named) => {
                let named = match (bold_is_bright, weight) {
                    (true, Flags::BOLD) => named.to_bright(),
                    (_, Flags::DIM) | (false, Flags::DIM_BOLD) => named.to_dim(),
                    _ => named,
                };
                self.palette.color(colors, named as usize)
            }
            Color::Indexed(index) => {
                let index = usize::from(index);
                let index = match (bold_is_bright, weight, index) {
                    (true, Flags::BOLD, 0..=7) => index + 8,
                    (_, Flags::DIM, 8..=15) => index - 8 + NamedColor::DimBlack as usize,
                    (_, Flags::DIM, 0..=7) => index + NamedColor::DimBlack as usize,
                    _ => index,
                };
                self.palette.color(colors, index)
            }
        }
    }

    fn cursor(&self) -> Cursor {
        let content = self.term.renderable_content();
        let grid = self.term.grid();
        let point = content.cursor.point;
        let row = point.line.0 + grid.display_offset() as i32;
        let visible = (0..self.term.screen_lines() as i32).contains(&row);
        let shape = if visible {
            content.cursor.shape.into()
        } else {
            CursorShape::Hidden
        };
        Cursor {
            row: to_u16(row.max(0) as usize),
            column: to_u16(point.column.0),
            shape,
            blinking: self.term.cursor_style().blinking,
            wide: grid[point].flags.contains(Flags::WIDE_CHAR),
            color: self.named(NamedColor::Cursor),
        }
    }
}

fn push_cell(text: &mut String, character: char, cell: &Cell) {
    text.push(character);
    if let Some(marks) = cell.zerowidth() {
        text.extend(marks);
    }
}

/// Whether two cells resolve to the same style, so the second needs no color resolution of its own.
fn same_attributes(first: &Cell, second: &Cell) -> bool {
    let extras_shared = match (&first.extra, &second.extra) {
        (None, None) => true,
        (Some(first), Some(second)) => Arc::ptr_eq(first, second),
        _ => false,
    };
    extras_shared
        && first.fg == second.fg
        && first.bg == second.bg
        && first.flags & STYLE_FLAGS == second.flags & STYLE_FLAGS
}

fn to_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
