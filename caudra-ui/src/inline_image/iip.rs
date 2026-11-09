//! iTerm2 inline images (`OSC 1337 ; File=`), for a terminal that draws a
//! picture at the cursor and knows no placeholders, such as xterm.js with its
//! image addon. Pictures are laid out as Kitty placeholder cells all the same.
//! Once a frame is composed, [`Screen::place`] reads them back out of it,
//! blanks them, and returns what to send after the frame. Text written over a
//! picture's cells erases it there, so a picture is sent again whenever its
//! cells moved or were written, and only then.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use crossterm::Command;
use crossterm::cursor::MoveTo;
use image::buffer::ConvertBuffer;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{FilterType, crop_imm, resize};
use image::{ImageFormat, RgbImage, RgbaImage};
use lru::LruCache;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::{Buffer, CellDiffOption, CellWidth};
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;

use super::{ImageLayout, kitty};

const ESCAPE_START: &str = "\u{1b}]1337;File=inline=1";
const ESCAPE_END: char = '\u{7}';
/// DECSC and DECRC, which keep the cursor ratatui left where it was.
const SAVE_CURSOR: &str = "\u{1b}7";
const RESTORE_CURSOR: &str = "\u{1b}8";
const CROP_CACHE_ENTRIES: usize = 32;
const CROP_CACHE_BYTES: usize = 32 * 1024 * 1024;
const JPEG_QUALITY: u8 = 85;
const ALPHA: usize = 3;
/// Encoded bytes a picture may take, well under the 2 MiB a browser
/// terminal keeps to replay, after base64 adds a third.
const MAX_PICTURE_BYTES: usize = 384 * 1024;
const MAX_SHRINKS: usize = 4;
/// Undershoots the size estimate, as encoded bytes fall slower than pixels.
const SHRINK_MARGIN: f64 = 0.9;
const SHRINK_FILTER: FilterType = FilterType::Triangle;

/// A picture fitted to its cells: the escape that draws it whole, and the
/// pixels a placement scrolled partly out of view is cut from.
pub(super) struct Picture {
    layout: ImageLayout,
    whole: Arc<str>,
    pixels: RgbaImage,
    serial: u64,
}

impl Picture {
    pub fn new(pixels: RgbaImage, layout: ImageLayout) -> Result<Self, String> {
        let whole = escape(&encode(&pixels)?, layout.cols, layout.rows).into();
        Ok(Self {
            layout,
            whole,
            pixels,
            serial: 0,
        })
    }

    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.layout.cols, self.layout.rows)
    }
}

/// Draws `encoded` at the cursor across `cols` by `rows` cells. The picture
/// was fitted to those cells, so keeping its aspect ratio would only let a
/// rounding error spill it into the row below.
fn escape(encoded: &[u8], cols: u16, rows: u16) -> String {
    format!(
        "{ESCAPE_START};size={};width={cols};height={rows};preserveAspectRatio=0:{}{ESCAPE_END}",
        encoded.len(),
        STANDARD.encode(encoded)
    )
}

/// JPEG when every pixel is opaque, PNG otherwise, scaled down until it fits
/// [`MAX_PICTURE_BYTES`], which a browser terminal can still replay. The
/// escape names the cells, so a smaller picture fills them all the same.
fn encode(pixels: &RgbaImage) -> Result<Vec<u8>, String> {
    let opaque = pixels.pixels().all(|pixel| pixel[ALPHA] == u8::MAX);
    let mut encoded = encode_as(pixels, opaque)?;
    let mut dimensions = pixels.dimensions();
    for _ in 0..MAX_SHRINKS {
        if encoded.len() <= MAX_PICTURE_BYTES {
            break;
        }
        let scale = (MAX_PICTURE_BYTES as f64 / encoded.len() as f64).sqrt() * SHRINK_MARGIN;
        let scaled = |side: u32| ((f64::from(side) * scale) as u32).max(1);
        dimensions = (scaled(dimensions.0), scaled(dimensions.1));
        let shrunk = resize(pixels, dimensions.0, dimensions.1, SHRINK_FILTER);
        encoded = encode_as(&shrunk, opaque)?;
    }
    Ok(encoded)
}

fn encode_as(pixels: &RgbaImage, opaque: bool) -> Result<Vec<u8>, String> {
    let mut encoded = Vec::new();
    if opaque {
        let rgb: RgbImage = pixels.convert();
        JpegEncoder::new_with_quality(&mut encoded, JPEG_QUALITY)
            .encode_image(&rgb)
            .map_err(|e| e.to_string())?;
    } else {
        pixels
            .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
            .map_err(|e| e.to_string())?;
    }
    Ok(encoded)
}

/// The pixels under `cells` of a picture `total_pixels` across `total_cells`.
fn pixel_range(cells: Range<u16>, total_cells: u16, total_pixels: u32) -> Range<u32> {
    let edge = |cell: u16| {
        (u64::from(cell) * u64::from(total_pixels) / u64::from(total_cells.max(1))) as u32
    };
    let start = edge(cells.start);
    start..edge(cells.end).max(start + 1)
}

/// Where a picture shows: the screen cell of its top-left cell, off screen
/// once it scrolled past, and the part of it in view, in its own cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Placement {
    id: u8,
    origin: (i32, i32),
    shown: Rect,
}

impl Placement {
    fn screen(self) -> Rect {
        Rect {
            x: (self.origin.0 + i32::from(self.shown.x)) as u16,
            y: (self.origin.1 + i32::from(self.shown.y)) as u16,
            ..self.shown
        }
    }
}

/// A placement found in a frame, with the cells inside it that something
/// else covers, such as a popup, which are written again over the picture.
struct Found {
    placement: Placement,
    cells: u32,
    covered: Vec<Position>,
}

struct Painted {
    placement: Placement,
    serial: u64,
    cells: Option<u64>,
}

/// The id, the origin and the picture cell a placeholder cell names.
fn marker(buffer: &Buffer, position: Position) -> Option<(u8, (i32, i32), Position)> {
    let cell = &buffer[position];
    let (row, column) = kitty::read_placeholder(cell.symbol())?;
    let Color::Indexed(id) = cell.fg else {
        return None;
    };
    let origin = (
        i32::from(position.x) - i32::from(column),
        i32::from(position.y) - i32::from(row),
    );
    Some((id, origin, Position::new(column, row)))
}

fn scan(buffer: &Buffer) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for position in buffer.area.positions() {
        let Some((id, origin, cell)) = marker(buffer, position) else {
            continue;
        };
        let at = Rect::new(cell.x, cell.y, 1, 1);
        match found
            .iter_mut()
            .find(|found| found.placement.id == id && found.placement.origin == origin)
        {
            Some(found) => {
                found.placement.shown = found.placement.shown.union(at);
                found.cells += 1;
            }
            None => found.push(Found {
                placement: Placement {
                    id,
                    origin,
                    shown: at,
                },
                cells: 1,
                covered: Vec::new(),
            }),
        }
    }
    for found in &mut found {
        if found.cells < found.placement.shown.area() {
            found.covered = covered(buffer, found.placement);
        }
    }
    found
}

/// Cells inside `placement` that are not its own, leaving out the right
/// half of a wide character, which its left half draws.
fn covered(buffer: &Buffer, placement: Placement) -> Vec<Position> {
    let screen = placement.screen();
    screen
        .positions()
        .filter(|&position| {
            marker(buffer, position)
                .is_none_or(|(id, origin, _)| id != placement.id || origin != placement.origin)
                && !(position.x > screen.x && buffer[(position.x - 1, position.y)].cell_width() > 1)
        })
        .collect()
}

fn blank(buffer: &mut Buffer, found: &[Found]) {
    for found in found {
        for position in found.placement.screen().positions() {
            if marker(buffer, position).is_some() {
                buffer[position].set_symbol(" ").set_fg(Color::Reset);
            }
        }
    }
}

/// What ratatui compares to decide whether to write `area` again, or `None`
/// when it writes some of it every frame regardless.
fn fingerprint(buffer: &Buffer, area: Rect) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    for position in area.positions() {
        let cell = &buffer[position];
        if cell.diff_option == CellDiffOption::AlwaysUpdate {
            return None;
        }
        cell.hash(&mut hasher);
    }
    Some(hasher.finish())
}

fn paint(output: &mut String, buffer: &Buffer, found: &Found, escape: &str) {
    if output.is_empty() {
        output.push_str(SAVE_CURSOR);
    }
    let screen = found.placement.screen();
    if MoveTo(screen.x, screen.y).write_ansi(output).is_err() {
        return;
    }
    output.push_str(escape);
    if found.covered.is_empty() {
        return;
    }
    let mut written = Vec::new();
    if CrosstermBackend::new(&mut written)
        .draw(
            found
                .covered
                .iter()
                .map(|&position| (position.x, position.y, &buffer[position])),
        )
        .is_ok()
    {
        output.push_str(&String::from_utf8_lossy(&written));
    }
}

/// Escapes for the parts of pictures in view, so scrolling back and forth
/// cuts and encodes each part once.
struct Crops {
    escapes: LruCache<(u64, Rect), Arc<str>>,
    bytes: usize,
}

impl Crops {
    fn new() -> Self {
        Self {
            escapes: LruCache::new(NonZeroUsize::new(CROP_CACHE_ENTRIES).unwrap()),
            bytes: 0,
        }
    }

    fn clear(&mut self) {
        self.escapes.clear();
        self.bytes = 0;
    }

    fn escape(&mut self, picture: &Picture, shown: Rect) -> Result<Arc<str>, String> {
        if shown == picture.bounds() {
            return Ok(Arc::clone(&picture.whole));
        }
        let key = (picture.serial, shown);
        if let Some(escape) = self.escapes.get(&key) {
            return Ok(Arc::clone(escape));
        }
        let columns = pixel_range(
            shown.left()..shown.right(),
            picture.layout.cols,
            picture.pixels.width(),
        );
        let rows = pixel_range(
            shown.top()..shown.bottom(),
            picture.layout.rows,
            picture.pixels.height(),
        );
        let part = crop_imm(
            &picture.pixels,
            columns.start,
            rows.start,
            columns.end - columns.start,
            rows.end - rows.start,
        )
        .to_image();
        let escape: Arc<str> = escape(&encode(&part)?, shown.width, shown.height).into();
        if escape.len() <= CROP_CACHE_BYTES {
            while self.bytes + escape.len() > CROP_CACHE_BYTES {
                let Some((_, old)) = self.escapes.pop_lru() else {
                    break;
                };
                self.bytes -= old.len();
            }
            self.bytes += escape.len();
            if let Some((_, old)) = self.escapes.push(key, Arc::clone(&escape)) {
                self.bytes -= old.len();
            }
        }
        Ok(escape)
    }
}

/// The pictures the terminal may be asked to draw, and where it last drew
/// them.
pub(super) struct Screen {
    pictures: HashMap<u8, Picture>,
    crops: Crops,
    painted: Vec<Painted>,
    area: Rect,
    serial: u64,
}

impl Screen {
    pub fn new() -> Self {
        Self {
            pictures: HashMap::new(),
            crops: Crops::new(),
            painted: Vec::new(),
            area: Rect::default(),
            serial: 0,
        }
    }

    pub fn insert(&mut self, id: u8, mut picture: Picture) {
        self.serial += 1;
        picture.serial = self.serial;
        self.pictures.insert(id, picture);
    }

    pub fn remove(&mut self, id: u8) {
        self.pictures.remove(&id);
    }

    /// Forgets every picture, but not where they were drawn, so the next
    /// frame still writes over those cells.
    pub fn clear(&mut self) {
        self.pictures.clear();
        self.crops.clear();
        self.repaint();
    }

    /// Sends every picture in view again with the next frame, for when the
    /// terminal may have lost them.
    pub fn repaint(&mut self) {
        for painted in &mut self.painted {
            painted.cells = None;
        }
    }

    /// Blanks the placeholder cells in `buffer`, marks for rewriting the
    /// cells a picture left, and returns the escapes that draw every picture
    /// that moved or whose cells the frame writes, to send after it.
    pub fn place(&mut self, buffer: &mut Buffer) -> String {
        if buffer.area != self.area {
            self.area = buffer.area;
            self.repaint();
        }
        let found = scan(buffer);
        if found.is_empty() && self.painted.is_empty() {
            return String::new();
        }
        blank(buffer, &found);
        let mut output = String::new();
        let mut painted = Vec::with_capacity(found.len());
        for found in &found {
            let placement = found.placement;
            let Some(picture) = self.pictures.get(&placement.id) else {
                continue;
            };
            let cells = fingerprint(buffer, placement.screen());
            let kept = cells.is_some()
                && self.painted.iter().any(|old| {
                    old.placement == placement && old.serial == picture.serial && old.cells == cells
                });
            if !kept {
                match self.crops.escape(picture, placement.shown) {
                    Ok(escape) => paint(&mut output, buffer, found, &escape),
                    Err(error) => {
                        tracing::warn!(%error, "inline image part did not encode");
                        continue;
                    }
                }
            }
            painted.push(Painted {
                placement,
                serial: picture.serial,
                cells,
            });
        }
        for stale in &self.painted {
            let left = stale.placement.screen();
            if painted.iter().any(|now| now.placement.screen() == left) {
                continue;
            }
            for position in left.intersection(buffer.area).positions() {
                if !painted
                    .iter()
                    .any(|now| now.placement.screen().contains(position))
                {
                    buffer[position].set_diff_option(CellDiffOption::AlwaysUpdate);
                }
            }
        }
        self.painted = painted;
        if !output.is_empty() {
            output.push_str(RESTORE_CURSOR);
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use image::{Rgba, RgbaImage};
    use ratatui::buffer::{Buffer, CellDiffOption};
    use ratatui::layout::{Position, Rect};
    use ratatui::style::{Color, Style};
    use ratatui::widgets::{Paragraph, Widget};
    use test_case::test_case;

    use super::super::{ImageLayout, kitty};
    use super::{
        ESCAPE_END, MAX_PICTURE_BYTES, Picture, RESTORE_CURSOR, SAVE_CURSOR, Screen, encode,
        escape, pixel_range,
    };

    const ID: u8 = 9;
    const NOISE_SIDE: u32 = 1000;
    const NOISE_SEED: u32 = 0x9E37_79B9;
    const JPEG_MAGIC: &[u8] = &[0xFF, 0xD8, 0xFF];
    const PNG_MAGIC: &[u8] = &[0x89, 0x50, 0x4E, 0x47];
    const LAYOUT: ImageLayout = ImageLayout { cols: 4, rows: 3 };
    const SCREEN: Rect = Rect::new(0, 0, 20, 10);
    const AT: Position = Position::new(2, 3);
    const PIXELS_PER_CELL: (u32, u32) = (2, 4);
    const MOVE_TO_AT: &str = "\u{1b}[4;3H";
    const TINY_ESCAPE: &str =
        "\u{1b}]1337;File=inline=1;size=3;width=4;height=2;preserveAspectRatio=0:AQID\u{7}";
    const COVER: &str = "x";

    fn picture() -> Picture {
        let pixels = RgbaImage::from_pixel(
            u32::from(LAYOUT.cols) * PIXELS_PER_CELL.0,
            u32::from(LAYOUT.rows) * PIXELS_PER_CELL.1,
            Rgba([10, 200, 30, 255]),
        );
        Picture::new(pixels, LAYOUT).unwrap()
    }

    fn screen() -> Screen {
        let mut screen = Screen::new();
        screen.insert(ID, picture());
        screen
    }

    /// A frame with the picture's top-left cell at `at`, its first
    /// `scrolled` rows out of view above `at`.
    fn frame(area: Rect, at: Position, scrolled: u16) -> Buffer {
        let mut buffer = Buffer::empty(area);
        let cells = Rect::new(at.x, at.y, LAYOUT.cols, LAYOUT.rows - scrolled);
        Paragraph::new(kitty::placeholder_lines(ID, LAYOUT))
            .scroll((scrolled, 0))
            .render(cells, &mut buffer);
        buffer
    }

    fn whole(screen: &Screen) -> Arc<str> {
        Arc::clone(&screen.pictures[&ID].whole)
    }

    /// A 1 MP picture of xorshift noise, which no encoder compresses, its
    /// alpha set by `alpha` from the pixel's index and a noise byte.
    fn noise(alpha: fn(u32, u8) -> u8) -> RgbaImage {
        let mut state = NOISE_SEED;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()
        };
        let mut pixels = RgbaImage::new(NOISE_SIDE, NOISE_SIDE);
        for (index, pixel) in pixels.pixels_mut().enumerate() {
            let [r, g, b, a] = next();
            *pixel = Rgba([r, g, b, alpha(index as u32, a)]);
        }
        pixels
    }

    #[test_case(|_, _| u8::MAX, JPEG_MAGIC ; "opaque_as_jpeg")]
    #[test_case(|index, _| if index == 0 { 0 } else { u8::MAX }, PNG_MAGIC ; "one_transparent_pixel_as_png")]
    #[test_case(|_, a| a, PNG_MAGIC ; "noisy_alpha_as_png")]
    fn a_large_picture_shrinks_into_the_budget(alpha: fn(u32, u8) -> u8, magic: &[u8]) {
        let encoded = encode(&noise(alpha)).unwrap();
        assert!(encoded.starts_with(magic));
        assert!(
            encoded.len() <= MAX_PICTURE_BYTES,
            "{} bytes",
            encoded.len()
        );
    }

    #[test]
    fn a_shrunk_picture_keeps_its_cells_and_names_its_size() {
        let whole = Picture::new(noise(|_, a| a), LAYOUT).unwrap().whole;
        let (head, payload) = whole.split_once(':').unwrap();
        let payload = STANDARD
            .decode(payload.trim_end_matches(ESCAPE_END))
            .unwrap();
        assert!(head.ends_with(&format!(
            ";size={};width={};height={};preserveAspectRatio=0",
            payload.len(),
            LAYOUT.cols,
            LAYOUT.rows
        )));
    }

    #[test]
    fn an_escape_names_its_size_and_cells() {
        assert_eq!(escape(&[1, 2, 3], 4, 2), TINY_ESCAPE);
    }

    #[test_case(0..2, 4, 100, 0..50 ; "first_half")]
    #[test_case(1..3, 3, 10, 3..10 ; "rounds_down_to_the_last_pixel")]
    #[test_case(0..1, 4, 2, 0..1 ; "never_empty")]
    fn cells_map_to_pixels(
        cells: std::ops::Range<u16>,
        total_cells: u16,
        total_pixels: u32,
        expected: std::ops::Range<u32>,
    ) {
        assert_eq!(pixel_range(cells, total_cells, total_pixels), expected);
    }

    #[test]
    fn a_new_placement_is_drawn_at_its_cell_and_its_cells_blanked() {
        let mut screen = screen();
        let mut buffer = frame(SCREEN, AT, 0);
        let output = screen.place(&mut buffer);
        assert_eq!(
            output,
            format!(
                "{SAVE_CURSOR}{MOVE_TO_AT}{}{RESTORE_CURSOR}",
                whole(&screen)
            )
        );
        let cells = Rect::new(AT.x, AT.y, LAYOUT.cols, LAYOUT.rows);
        assert!(cells.positions().all(|p| buffer[p].symbol() == " "));
        assert!(cells.positions().all(|p| buffer[p].fg == Color::Reset));
    }

    #[test]
    fn an_unchanged_frame_sends_no_image() {
        let mut screen = screen();
        screen.place(&mut frame(SCREEN, AT, 0));
        assert_eq!(screen.place(&mut frame(SCREEN, AT, 0)), "");
    }

    #[derive(Clone, Copy, Debug)]
    enum Change {
        Moved,
        Rewritten,
        Resized,
        Lost,
    }

    #[test_case(Change::Moved ; "moved")]
    #[test_case(Change::Rewritten ; "cells_rewritten")]
    #[test_case(Change::Resized ; "terminal_resized")]
    #[test_case(Change::Lost ; "terminal_lost_pictures")]
    fn a_changed_placement_is_drawn_again(change: Change) {
        let mut screen = screen();
        screen.place(&mut frame(SCREEN, AT, 0));
        let mut buffer = match change {
            Change::Moved => frame(SCREEN, Position::new(AT.x, AT.y + 1), 0),
            Change::Rewritten => {
                let mut buffer = frame(SCREEN, AT, 0);
                buffer.set_style(
                    Rect::new(AT.x, AT.y, 1, 1),
                    Style::new().bg(Color::Indexed(1)),
                );
                buffer
            }
            Change::Resized => frame(
                Rect {
                    width: 30,
                    ..SCREEN
                },
                AT,
                0,
            ),
            Change::Lost => {
                screen.repaint();
                frame(SCREEN, AT, 0)
            }
        };
        assert!(screen.place(&mut buffer).contains(&*whole(&screen)));
    }

    #[test]
    fn a_scrolled_placement_sends_only_the_rows_in_view_and_cuts_them_once() {
        let mut screen = screen();
        let at = Position::new(AT.x, 0);
        let first = screen.place(&mut frame(SCREEN, at, 1));
        assert!(!first.contains(&*whole(&screen)));
        assert!(first.contains(&format!(
            "width={};height={};",
            LAYOUT.cols,
            LAYOUT.rows - 1
        )));
        screen.repaint();
        assert_eq!(screen.place(&mut frame(SCREEN, at, 1)), first);
        assert_eq!(screen.crops.escapes.len(), 1);
    }

    #[test]
    fn cells_a_picture_left_are_written_again() {
        let mut screen = screen();
        screen.place(&mut frame(SCREEN, AT, 0));
        let mut moved = frame(SCREEN, Position::new(AT.x + 1, AT.y), 0);
        screen.place(&mut moved);
        let forced: Vec<Position> = SCREEN
            .positions()
            .filter(|&p| moved[p].diff_option == CellDiffOption::AlwaysUpdate)
            .collect();
        let left_column: Vec<Position> = (AT.y..AT.y + LAYOUT.rows)
            .map(|y| Position::new(AT.x, y))
            .collect();
        assert_eq!(forced, left_column);
    }

    #[test]
    fn covered_cells_are_written_over_the_picture() {
        let mut screen = screen();
        let mut buffer = frame(SCREEN, AT, 0);
        buffer[(AT.x + 1, AT.y + 1)].set_symbol(COVER);
        let output = screen.place(&mut buffer);
        let (image, after) = output.split_once(&*whole(&screen)).unwrap();
        assert!(image.ends_with(MOVE_TO_AT));
        assert!(after.contains(COVER));
        assert_eq!(buffer[(AT.x + 1, AT.y + 1)].symbol(), COVER);
    }

    #[test]
    fn placeholders_of_an_unknown_picture_are_blanked_but_never_drawn() {
        let mut screen = Screen::new();
        let mut buffer = frame(SCREEN, AT, 0);
        assert_eq!(screen.place(&mut buffer), "");
        assert_eq!(buffer[AT].symbol(), " ");
    }
}
