//! Page text, with positioned runs and lines grouped into blocks when asked.

use hayro_font::FontCache;
use hayro_interpret::InterpreterCache;
use serde::{Deserialize, Serialize};
use workcell_pdf_text::{Line, join_line};

use crate::fonts::{FontTable, page_fonts};
use crate::{MAX_PAGE_CHARS, MAX_PAGES, PdfError, count_output, open, round, selected};

/// What a run or block adds to an answer's size beside its text.
const ITEM_BYTES: usize = 96;
/// Lines whose sizes differ by more than this share of the larger one belong to different blocks.
const BLOCK_SIZE_TOLERANCE: f64 = 0.15;
/// The widest gap between one line's box and the next one's, as a share of the font size, that
/// keeps them in one block. Leading leaves about 0.2 of the size; a paragraph break leaves more.
const BLOCK_MAX_GAP: f64 = 0.8;
/// How far a line's box may reach up into the line before it, as a share of the font size, and
/// stay in its block.
const BLOCK_MAX_OVERLAP: f64 = 0.5;
const BLOCK_LINE_SEPARATOR: char = ' ';

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextOptions {
    /// The pages to read, numbered from 1; every page when none.
    pub pages: Option<Vec<usize>>,
    /// Adds each page's positioned runs.
    pub positions: bool,
    /// Adds each page's lines grouped into blocks.
    pub blocks: bool,
    /// Stops before a page that would take the answer past this many bytes, counted as
    /// [`crate::MAX_OUTPUT_BYTES`] counts them, rather than refusing past that bound.
    pub budget: Option<usize>,
}

/// The pages [`text`] read, and the page it stopped before to keep within its budget.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextPages {
    pub pages: Vec<PageText>,
    pub stopped_before: Option<usize>,
}

/// One page's text: lines in drawing order, joined by line breaks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageText {
    pub page: usize,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<Vec<Run>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<Block>>,
}

/// Glyphs that follow each other on one baseline, with the top-left corner and size of their box.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub font_size: f64,
}

/// Lines that read as one paragraph, heading, or caption: of one size and style, stacked closely,
/// and overlapping across. The text joins its lines with spaces.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// The name of the font most of its characters use, without a subset tag; empty when the
    /// font names none.
    pub font: String,
    /// The font size most of its characters use, in points.
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
}

/// The text of the pages `options` names.
pub fn text(bytes: Vec<u8>, options: &TextOptions) -> Result<TextPages, PdfError> {
    let pdf = open(bytes)?;
    let pages = pdf.pages();
    let indices = selected(options.pages.as_deref(), pages.len(), MAX_PAGES)?;
    let settings = workcell_pdf_text::settings();
    let cache = InterpreterCache::new();
    let fonts = FontCache::new();
    let mut read = TextPages::default();
    let mut total = 0_u64;
    for index in indices {
        let page = &pages[index];
        let extracted = workcell_pdf_text::page_text(page, &cache, &settings);
        if extracted.cut {
            return Err(PdfError::TooMuchText {
                page: index + 1,
                limit: MAX_PAGE_CHARS,
            });
        }
        let text = extracted.text();
        let runs = options.positions.then(|| runs(&extracted.lines));
        let blocks = options
            .blocks
            .then(|| blocks(&extracted.lines, &page_fonts(page, &fonts, &settings)));
        let items = runs
            .iter()
            .flatten()
            .map(|run| &run.text)
            .chain(blocks.iter().flatten().map(|block| &block.text))
            .map(|item| item.len() + ITEM_BYTES);
        let size = items.fold(text.len(), usize::saturating_add);
        if options
            .budget
            .is_some_and(|budget| total.saturating_add(size as u64) > budget as u64)
        {
            read.stopped_before = Some(index + 1);
            break;
        }
        count_output(&mut total, size)?;
        read.pages.push(PageText {
            page: index + 1,
            text,
            runs,
            blocks,
        });
    }
    Ok(read)
}

fn runs(lines: &[Line]) -> Vec<Run> {
    lines
        .iter()
        .flat_map(|line| &line.runs)
        .map(|run| Run {
            text: run.text.clone(),
            x: round(run.x),
            y: round(run.y),
            w: round(run.w),
            h: round(run.h),
            font_size: round(run.font_size),
        })
        .collect()
}

/// A line as blocks compare it.
struct Summary {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    size: f64,
    font: Option<u128>,
    bold: bool,
    italic: bool,
    chars: usize,
}

impl Summary {
    fn of(line: &Line, fonts: &FontTable) -> Self {
        let size = majority(
            line.runs
                .iter()
                .map(|run| (round(run.font_size), run.chars)),
        );
        let font = majority(line.runs.iter().map(|run| (run.font, run.chars))).flatten();
        let style = font.and_then(|key| fonts.get(&key));
        Self {
            x0: fold(line, |run| run.x, f64::min),
            y0: fold(line, |run| run.y, f64::min),
            x1: fold(line, |run| run.x + run.w, f64::max),
            y1: fold(line, |run| run.y + run.h, f64::max),
            size: size.unwrap_or_default(),
            font,
            bold: style.is_some_and(|font| font.bold),
            italic: style.is_some_and(|font| font.italic),
            chars: line.runs.iter().map(|run| run.chars).sum(),
        }
    }

    /// Whether this line continues the block that `last` ends, spanning `x0` to `x1`.
    fn continues(&self, last: &Self, x0: f64, x1: f64) -> bool {
        let larger = self.size.max(last.size);
        let gap = self.y0 - last.y1;
        (self.size - last.size).abs() <= BLOCK_SIZE_TOLERANCE * larger
            && (self.bold, self.italic) == (last.bold, last.italic)
            && (-BLOCK_MAX_OVERLAP * larger..=BLOCK_MAX_GAP * larger).contains(&gap)
            && self.x0 < x1
            && self.x1 > x0
    }
}

fn fold(
    line: &Line,
    value: impl Fn(&workcell_pdf_text::Run) -> f64,
    pick: fn(f64, f64) -> f64,
) -> f64 {
    line.runs.iter().map(value).reduce(pick).unwrap_or_default()
}

/// The value with the most weight, the first of equals.
fn majority<T: PartialEq>(weighted: impl Iterator<Item = (T, usize)>) -> Option<T> {
    let mut totals: Vec<(T, usize)> = Vec::new();
    for (value, weight) in weighted {
        match totals.iter_mut().find(|(seen, _)| *seen == value) {
            Some((_, total)) => *total += weight,
            None => totals.push((value, weight)),
        }
    }
    let best = totals.iter().map(|(_, total)| *total).max()?;
    totals
        .into_iter()
        .find(|(_, total)| *total == best)
        .map(|(value, _)| value)
}

fn blocks(lines: &[Line], fonts: &FontTable) -> Vec<Block> {
    let mut groups: Vec<Vec<(&Line, Summary)>> = Vec::new();
    for line in lines.iter().filter(|line| !line.runs.is_empty()) {
        let summary = Summary::of(line, fonts);
        let joins = groups.last().is_some_and(|group| {
            let x0 = group
                .iter()
                .map(|(_, s)| s.x0)
                .fold(f64::INFINITY, f64::min);
            let x1 = group
                .iter()
                .map(|(_, s)| s.x1)
                .fold(f64::NEG_INFINITY, f64::max);
            group
                .last()
                .is_some_and(|(_, last)| summary.continues(last, x0, x1))
        });
        match groups.last_mut() {
            Some(group) if joins => group.push((line, summary)),
            _ => groups.push(vec![(line, summary)]),
        }
    }
    groups.iter().map(|group| block(group, fonts)).collect()
}

fn block(group: &[(&Line, Summary)], fonts: &FontTable) -> Block {
    let mut text = String::new();
    for (line, _) in group {
        join_line(&mut text, &line.text, BLOCK_LINE_SEPARATOR);
    }
    let summaries = || group.iter().map(|(_, summary)| summary);
    let x0 = summaries().map(|s| s.x0).fold(f64::INFINITY, f64::min);
    let y0 = summaries().map(|s| s.y0).fold(f64::INFINITY, f64::min);
    let x1 = summaries().map(|s| s.x1).fold(f64::NEG_INFINITY, f64::max);
    let y1 = summaries().map(|s| s.y1).fold(f64::NEG_INFINITY, f64::max);
    let first = &group[0].1;
    let font = majority(summaries().map(|s| (s.font, s.chars)))
        .flatten()
        .and_then(|key| fonts.get(&key))
        .map(|font| font.name.clone())
        .unwrap_or_default();
    Block {
        text,
        x: round(x0),
        y: round(y0),
        w: round(x1 - x0),
        h: round(y1 - y0),
        font,
        size: round(majority(summaries().map(|s| (s.size, s.chars))).unwrap_or_default()),
        bold: first.bold,
        italic: first.italic,
    }
}
