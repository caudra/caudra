//! Glyphs into runs, runs into lines, and lines into text.

use kurbo::{Point, Rect, Vec2};

/// Glyphs on one baseline join a run while their baselines differ by less than this share of
/// the font size.
const RUN_SAME_LINE: f64 = 0.45;
/// The widest gap, as a share of the font size, between glyphs of one run.
const RUN_MAX_GAP: f64 = 0.8;
/// The most a glyph may overlap the one before it, as a share of the font size, and join its run.
const RUN_MAX_OVERLAP: f64 = 0.5;
/// A gap wider than this share of the font size between two glyphs is a space.
const WORD_GAP: f64 = 0.15;
/// Runs whose baselines differ by less than this share of the font size share a line.
const LINE_SAME_BASELINE: f64 = 0.5;
/// How far above the baseline a run's box reaches, as a share of the font size.
const ASCENT: f64 = 0.75;
/// How far below the baseline a run's box reaches, as a share of the font size.
const DESCENT: f64 = 0.25;
const HYPHEN: char = '-';
const SOFT_HYPHEN: char = '\u{00AD}';
const SPACE: &str = " ";
/// Characters that join the digits around them into one left-to-right number or date.
const NUMBER_SEPARATORS: &[char] = &['.', ',', ':', '/', '-'];

/// The direction a glyph advances in, on the page as displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Quadrant {
    Right,
    Down,
    Left,
    Up,
}

impl Quadrant {
    pub(crate) const COUNT: usize = 4;
    const ALL: [Self; Self::COUNT] = [Self::Right, Self::Down, Self::Left, Self::Up];

    pub(crate) fn of(advance: Vec2) -> Self {
        match (
            advance.x.abs() >= advance.y.abs(),
            advance.x >= 0.0,
            advance.y >= 0.0,
        ) {
            (true, true, _) => Self::Right,
            (true, false, _) => Self::Left,
            (false, _, true) => Self::Down,
            (false, _, false) => Self::Up,
        }
    }

    /// `point` turned so that text in this direction runs to the right.
    pub(crate) fn to_frame(self, point: Point) -> Point {
        match self {
            Self::Right => point,
            Self::Down => Point::new(point.y, -point.x),
            Self::Left => Point::new(-point.x, -point.y),
            Self::Up => Point::new(-point.y, point.x),
        }
    }

    fn to_page(self, point: Point) -> Point {
        match self {
            Self::Right => point,
            Self::Down => Point::new(-point.y, point.x),
            Self::Left => Point::new(-point.x, -point.y),
            Self::Up => Point::new(point.y, -point.x),
        }
    }
}

/// One glyph's text, in its group's frame, where text runs to the right.
#[derive(Clone, Debug)]
pub(crate) struct Char {
    pub text: String,
    pub x0: f64,
    pub x1: f64,
    pub baseline: f64,
    pub size: f64,
    pub rtl: bool,
    pub font: Option<u128>,
}

/// Glyphs that follow each other on one baseline.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The text in logical order.
    pub text: String,
    /// The left edge of the run's box, in points from the page's left edge.
    pub x: f64,
    /// The top edge of the run's box, in points from the page's top edge.
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// The largest glyph's size, in points.
    pub font_size: f64,
    /// The hayro cache key of the font most of the run's characters use.
    pub font: Option<u128>,
    /// How many characters the run holds.
    pub chars: usize,
}

/// One line of text, and the runs it holds in drawing order.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// The text in logical order.
    pub text: String,
    pub runs: Vec<Run>,
}

/// A page's text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    pub lines: Vec<Line>,
    /// Glyphs left out because their font maps them to no Unicode text.
    pub unmapped: usize,
    /// Characters drawn visibly, leaving out invisible text such as a scan's OCR layer.
    pub visible_chars: usize,
    /// The page held more than [`crate::MAX_PAGE_CHARS`] characters, and the rest is left out.
    pub cut: bool,
}

impl PageText {
    /// The lines joined by line breaks, as [`join_line`] joins them.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for line in &self.lines {
            join_line(&mut text, &line.text, '\n');
        }
        text
    }
}

/// Adds `line` to `text` after `separator`. A word hyphenated across the two is joined again
/// when `line` starts in lower case, and a soft hyphen at the end of `text` goes.
pub fn join_line(text: &mut String, line: &str, separator: char) {
    let hyphen = text
        .strip_suffix(HYPHEN)
        .or_else(|| text.strip_suffix(SOFT_HYPHEN))
        .filter(|before| before.ends_with(char::is_alphabetic));
    if let Some(before) = hyphen {
        let kept = before.len();
        if line.starts_with(char::is_lowercase) {
            text.truncate(kept);
            text.push_str(line);
            return;
        }
        if text.ends_with(SOFT_HYPHEN) {
            text.truncate(kept);
        }
    }
    if !text.is_empty() {
        text.push(separator);
    }
    text.push_str(line);
}

/// Built runs with what lines need of them.
struct BuiltRun {
    chars: Vec<Char>,
    baseline: f64,
    size: f64,
    x0: f64,
}

/// Every group's glyphs as lines, in drawing order, group by group.
pub(crate) fn assemble(groups: &[Vec<Char>; Quadrant::COUNT]) -> PageText {
    let mut lines = Vec::new();
    for (quadrant, chars) in Quadrant::ALL.into_iter().zip(groups) {
        let runs = build_runs(chars);
        for line in stream_lines(&runs) {
            lines.push(Line {
                text: line_text(line.iter().flat_map(|&index| &runs[index].chars)),
                runs: line
                    .iter()
                    .map(|&index| finish_run(&runs[index], quadrant))
                    .collect(),
            });
        }
    }
    PageText {
        lines,
        ..PageText::default()
    }
}

fn build_runs(chars: &[Char]) -> Vec<BuiltRun> {
    let mut runs: Vec<Vec<Char>> = Vec::new();
    for character in chars {
        let joins = runs.last().and_then(|run| run.last()).is_some_and(|last| {
            let size = last.size.max(character.size);
            let adjacent = |gap: f64| (-RUN_MAX_OVERLAP * size..=RUN_MAX_GAP * size).contains(&gap);
            (last.baseline - character.baseline).abs() < RUN_SAME_LINE * size
                && (adjacent(character.x0 - last.x1)
                    || ((character.rtl || last.rtl) && adjacent(last.x0 - character.x1)))
        });
        match runs.last_mut() {
            Some(run) if joins => run.push(character.clone()),
            _ => runs.push(vec![character.clone()]),
        }
    }
    runs.into_iter()
        .map(|mut chars| {
            chars.sort_by(|a, b| a.x0.total_cmp(&b.x0));
            let largest = chars
                .iter()
                .max_by(|a, b| a.size.total_cmp(&b.size))
                .map_or((0.0, 0.0), |c| (c.baseline, c.size));
            BuiltRun {
                x0: chars.first().map_or(0.0, |c| c.x0),
                baseline: largest.0,
                size: largest.1,
                chars,
            }
        })
        .collect()
}

/// Runs grouped into lines in drawing order: a line ends when the baseline changes or a
/// left-to-right run starts left of the one before it.
fn stream_lines(runs: &[BuiltRun]) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let same = lines
            .last()
            .and_then(|line| line.last())
            .is_some_and(|&last| {
                let previous = &runs[last];
                (run.baseline - previous.baseline).abs()
                    < LINE_SAME_BASELINE * previous.size.min(run.size)
                    && (run.x0 >= previous.x0 || run.chars.iter().any(|c| c.rtl))
            });
        match lines.last_mut() {
            Some(line) if same => line.push(index),
            _ => lines.push(vec![index]),
        }
    }
    lines
}

fn finish_run(run: &BuiltRun, quadrant: Quadrant) -> Run {
    let x1 = run.chars.iter().map(|c| c.x1).fold(run.x0, f64::max);
    let top = run
        .chars
        .iter()
        .map(|c| c.baseline - ASCENT * c.size)
        .fold(f64::INFINITY, f64::min);
    let bottom = run
        .chars
        .iter()
        .map(|c| c.baseline + DESCENT * c.size)
        .fold(f64::NEG_INFINITY, f64::max);
    let corners = [Point::new(run.x0, top), Point::new(x1, bottom)].map(|p| quadrant.to_page(p));
    let rect = Rect::from_points(corners[0], corners[1]);
    Run {
        text: line_text(&run.chars),
        x: rect.x0,
        y: rect.y0,
        w: rect.width(),
        h: rect.height(),
        font_size: run.size,
        font: majority_font(&run.chars),
        chars: run.chars.len(),
    }
}

fn majority_font(chars: &[Char]) -> Option<u128> {
    let mut counts: Vec<(u128, usize)> = Vec::new();
    for font in chars.iter().filter_map(|c| c.font) {
        match counts.iter_mut().find(|(key, _)| *key == font) {
            Some((_, count)) => *count += 1,
            None => counts.push((font, 1)),
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(font, _)| font)
}

/// The text of `chars` in logical order: left to right with spaces at wide gaps, and turned
/// around when most of its letters are right-to-left.
fn line_text<'a>(chars: impl IntoIterator<Item = &'a Char>) -> String {
    let mut chars: Vec<&Char> = chars.into_iter().collect();
    chars.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    let rtl = chars.iter().filter(|c| c.rtl).count();
    let ltr = chars
        .iter()
        .filter(|c| !c.rtl && c.text.chars().any(char::is_alphabetic))
        .count();
    let units = units(&chars);
    if rtl > ltr {
        reorder_rtl(&units)
    } else {
        units.concat()
    }
}

/// Each glyph's text in visual order, with a space at each wide gap.
fn units<'a>(chars: &[&'a Char]) -> Vec<&'a str> {
    let mut units = Vec::with_capacity(chars.len());
    let mut previous: Option<&Char> = None;
    for &character in chars {
        if let Some(last) = previous
            && character.x0 - last.x1 > WORD_GAP * last.size.min(character.size)
            && !last.text.ends_with(char::is_whitespace)
            && !character.text.starts_with(char::is_whitespace)
        {
            units.push(SPACE);
        }
        units.push(character.text.as_str());
        previous = Some(character);
    }
    units
}

pub(crate) fn expand_ligature(character: char) -> String {
    match character {
        '\u{FB00}' => "ff".into(),
        '\u{FB01}' => "fi".into(),
        '\u{FB02}' => "fl".into(),
        '\u{FB03}' => "ffi".into(),
        '\u{FB04}' => "ffl".into(),
        '\u{FB05}' | '\u{FB06}' => "st".into(),
        other => other.to_string(),
    }
}

/// Hebrew, Arabic, Syriac, Thaana, NKo, Samaritan, Mandaic, and their presentation forms.
pub(crate) fn is_rtl(character: char) -> bool {
    matches!(character as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// A right-to-left line's glyph texts in visual order turned into logical order, keeping
/// left-to-right sequences such as numbers, dates, and Latin words in their own direction. Each
/// glyph's text stays whole, so a ligature or a letter with its marks keeps its own order.
pub(crate) fn reorder_rtl(units: &[&str]) -> String {
    let mut segments: Vec<(bool, Vec<&str>)> = Vec::new();
    for (index, &unit) in units.iter().enumerate() {
        let first = unit.chars().next();
        let number_separator = unit.len() == 1
            && first.is_some_and(|c| NUMBER_SEPARATORS.contains(&c))
            && segments.last().is_some_and(|(ltr, _)| *ltr)
            && units
                .get(index + 1)
                .is_some_and(|next| next.starts_with(|c: char| c.is_ascii_digit()));
        let ltr = number_separator || first.is_some_and(|c| c.is_alphanumeric() && !is_rtl(c));
        match segments.last_mut() {
            Some((segment_ltr, items)) if *segment_ltr == ltr => items.push(unit),
            _ => segments.push((ltr, vec![unit])),
        }
    }
    segments
        .into_iter()
        .rev()
        .flat_map(|(ltr, mut items)| {
            if !ltr {
                items.reverse();
            }
            items
        })
        .collect()
}
