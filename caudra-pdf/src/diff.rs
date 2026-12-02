//! What changed between two PDFs: pages aligned by their text, so that a page inserted or removed
//! shifts the pages after it, and for each aligned pair the words that changed and boxes around
//! the areas whose pixels differ.

use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use hayro::RenderCache;
use hayro::vello_cpu::Pixmap;
use hayro_interpret::InterpreterCache;
use hayro_interpret::hayro_syntax::Pdf;
use serde::{Deserialize, Serialize};
use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};

use crate::render::pixmap;
use crate::{MAX_DIFF_PAGES, MAX_PAGE_CHARS, PdfError, open, round, round_ratio, selected};

/// The most characters a text change keeps of either of its sides.
pub const MAX_CHANGE_CHARS: usize = 400;
/// The most bytes of text changes a diff carries, over all its pages. The rest count as omitted.
pub const MAX_DIFF_TEXT_BYTES: usize = 1024 * 1024;

/// The resolution pages are compared at: coarse, so that a diff stays fast, and fine enough for
/// cells of a few points.
const DIFF_PPI: f32 = 50.0;
const POINTS_PER_PIXEL: f64 = 72.0 / DIFF_PPI as f64;
/// The side of a square cell, in pixels, that pixel changes are counted in.
const CELL_PIXELS: usize = 5;
/// The largest difference in a color channel that still counts as the same pixel.
const PIXEL_TOLERANCE: u8 = 24;
/// The fewest changed pixels that mark a cell changed.
const MIN_CHANGED_PIXELS: usize = 2;
/// Changed cells this many cells apart or closer share a box.
const MERGE_DISTANCE_CELLS: usize = 2;
/// The most boxes one page lists; past it, boxes merge across wider gaps.
const MAX_BOXES: usize = 64;
/// Pages less similar than this never align with each other.
const MIN_PAGE_SIMILARITY: f64 = 0.25;
/// The most text changes one page lists.
const MAX_TEXT_CHANGES: usize = 200;
/// How long one page's word diff may search before it settles for a coarser answer.
const TEXT_DIFF_TIME: Duration = Duration::from_secs(2);
const WHITE: [u8; 3] = [u8::MAX; 3];
const WORD_SEPARATOR: &str = " ";
const SHORTENED: char = '…';

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiffOptions {
    /// The pages of the first PDF to compare, numbered from 1; every page when none.
    pub a_pages: Option<Vec<usize>>,
    /// The pages of the second PDF to compare.
    pub b_pages: Option<Vec<usize>>,
}

/// Two pages that align, or a page on one side only, with the size of each as displayed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PagePair {
    pub a: Option<usize>,
    pub b: Option<usize>,
    pub a_size: Option<PageSize>,
    pub b_size: Option<PageSize>,
}

/// A page's size as displayed, in points: after its `/Rotate` and scaled by its `/UserUnit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageSize {
    pub width: f64,
    pub height: f64,
}

/// Words removed from the first page and the words added in their place, either possibly empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextChange {
    pub removed: String,
    pub added: String,
}

/// An area whose pixels differ, in points from the top-left corner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// What changed in one aligned pair, or that a page is on one side only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageDiff {
    pub a: Option<usize>,
    pub b: Option<usize>,
    /// At most [`MAX_CHANGE_CHARS`] of each side, and in all pages at most
    /// [`MAX_DIFF_TEXT_BYTES`].
    pub text_changes: Vec<TextChange>,
    /// Text changes left out past [`MAX_TEXT_CHANGES`] or [`MAX_DIFF_TEXT_BYTES`].
    pub omitted_text_changes: usize,
    pub boxes: Vec<DiffBox>,
    /// The share of the page inside the boxes, from 0 to 1; 1 for a page on one side only.
    pub changed_ratio: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Diff {
    /// Every page of both sides in order, paired where they align.
    pub alignment: Vec<PagePair>,
    /// The pairs that changed.
    pub pages: Vec<PageDiff>,
    /// The share of all pages' area that changed, weighing each pair by its area.
    pub changed_ratio: f64,
}

/// What changed from `a` to `b`: every pair with a changed area or changed words, however small.
pub fn diff(a: Vec<u8>, b: Vec<u8>, options: &DiffOptions) -> Result<Diff, PdfError> {
    let (pdf_a, pdf_b) = (open(a)?, open(b)?);
    let side_a = Side::read(&pdf_a, options.a_pages.as_deref())?;
    let side_b = Side::read(&pdf_b, options.b_pages.as_deref())?;
    let settings = workcell_pdf_text::settings();
    let (cache_a, cache_b) = (RenderCache::new(), RenderCache::new());
    let pages_a = pdf_a.pages();
    let pages_b = pdf_b.pages();
    let mut alignment = Vec::new();
    let mut pages = Vec::new();
    let (mut changed_area, mut total_area) = (0.0, 0.0);
    for (left, right) in align(&side_a.pages, &side_b.pages) {
        let left = left.map(|index| &side_a.pages[index]);
        let right = right.map(|index| &side_b.pages[index]);
        let (a, b) = (
            left.map(|page| page.index + 1),
            right.map(|page| page.index + 1),
        );
        alignment.push(PagePair {
            a,
            b,
            a_size: left.map(SidePage::size),
            b_size: right.map(SidePage::size),
        });
        let page = match (left, right) {
            (Some(left), Some(right)) => {
                let image_a = pixmap(
                    &pages_a[left.index],
                    left.index,
                    DIFF_PPI,
                    &cache_a,
                    &settings,
                )?;
                let image_b = pixmap(
                    &pages_b[right.index],
                    right.index,
                    DIFF_PPI,
                    &cache_b,
                    &settings,
                )?;
                let (boxes, canvas) = changed_boxes(&image_a, &image_b);
                let canvas_area = canvas.0 as f64 * canvas.1 as f64;
                let boxed: f64 = boxes.iter().map(|cells| cells.area()).sum();
                let ratio = (boxed / canvas_area).min(1.0);
                let area = canvas_area * POINTS_PER_PIXEL * POINTS_PER_PIXEL;
                changed_area += ratio * area;
                total_area += area;
                let (text_changes, omitted_text_changes) = text_changes(&left.words, &right.words);
                PageDiff {
                    a,
                    b,
                    text_changes,
                    omitted_text_changes,
                    boxes: boxes.iter().map(PixelBox::points).collect(),
                    changed_ratio: round_ratio(ratio),
                }
            }
            (Some(only), None) | (None, Some(only)) => {
                changed_area += only.area;
                total_area += only.area;
                PageDiff {
                    a,
                    b,
                    text_changes: Vec::new(),
                    omitted_text_changes: 0,
                    boxes: vec![DiffBox {
                        x: 0.0,
                        y: 0.0,
                        w: round(only.width),
                        h: round(only.height),
                    }],
                    changed_ratio: 1.0,
                }
            }
            (None, None) => continue,
        };
        if !page.boxes.is_empty() || !page.text_changes.is_empty() {
            pages.push(page);
        }
    }
    bound(&mut pages);
    Ok(Diff {
        alignment,
        pages,
        changed_ratio: match total_area > 0.0 {
            true => round_ratio(changed_area / total_area),
            false => 0.0,
        },
    })
}

/// Cuts each text change of `pages` to [`MAX_CHANGE_CHARS`] a side, and keeps the changes in page
/// order until one passes [`MAX_DIFF_TEXT_BYTES`] in all, it and every later one counted as
/// omitted.
pub(crate) fn bound(pages: &mut [PageDiff]) {
    let mut room = MAX_DIFF_TEXT_BYTES;
    for page in pages {
        let mut kept = 0;
        for change in &mut page.text_changes {
            shorten(&mut change.removed);
            shorten(&mut change.added);
            let size = change.removed.len() + change.added.len();
            if size > room {
                room = 0;
                break;
            }
            room -= size;
            kept += 1;
        }
        page.omitted_text_changes += page.text_changes.len() - kept;
        page.text_changes.truncate(kept);
    }
}

fn shorten(text: &mut String) {
    if let Some((cut, _)) = text.char_indices().nth(MAX_CHANGE_CHARS) {
        text.truncate(cut);
        text.push(SHORTENED);
    }
}

/// One side's pages as a diff compares them.
struct Side {
    pages: Vec<SidePage>,
}

struct SidePage {
    index: usize,
    words: Vec<String>,
    /// The words' hashes, sorted, which similarity compares.
    hashes: Vec<u64>,
    width: f64,
    height: f64,
    area: f64,
}

impl Side {
    fn read(pdf: &Pdf, pages: Option<&[usize]>) -> Result<Self, PdfError> {
        let all = pdf.pages();
        let indices = selected(pages, all.len(), MAX_DIFF_PAGES)?;
        let settings = workcell_pdf_text::settings();
        let cache = InterpreterCache::new();
        let pages = indices
            .into_iter()
            .map(|index| {
                let page = &all[index];
                let text = workcell_pdf_text::page_text(page, &cache, &settings);
                if text.cut {
                    return Err(PdfError::TooMuchText {
                        page: index + 1,
                        limit: MAX_PAGE_CHARS,
                    });
                }
                let words: Vec<String> =
                    text.text().split_whitespace().map(str::to_owned).collect();
                let mut hashes: Vec<u64> = words.iter().map(|word| hash(word)).collect();
                hashes.sort_unstable();
                let (_, bounds) = workcell_pdf_text::displayed(page);
                let (width, height) = (bounds.width(), bounds.height());
                Ok(SidePage {
                    index,
                    words,
                    hashes,
                    width,
                    height,
                    area: width * height,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { pages })
    }
}

impl SidePage {
    fn size(&self) -> PageSize {
        PageSize {
            width: round(self.width),
            height: round(self.height),
        }
    }
}

fn hash(word: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    word.hash(&mut hasher);
    hasher.finish()
}

/// How alike two pages' words are, from 0 to 1, by the Dice coefficient of their word counts.
/// Two pages without words are alike.
fn similarity(a: &[u64], b: &[u64]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let (mut i, mut j, mut shared) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                shared += 1;
                i += 1;
                j += 1;
            }
        }
    }
    2.0 * shared as f64 / (a.len() + b.len()) as f64
}

/// The alignment of `a` with `b` that keeps both orders and pairs the most similar pages: each
/// item a pair of indices, or an index on one side only.
fn align(a: &[SidePage], b: &[SidePage]) -> Vec<(Option<usize>, Option<usize>)> {
    let columns = b.len() + 1;
    let similarities: Vec<f64> = a
        .iter()
        .flat_map(|left| {
            b.iter()
                .map(|right| similarity(&left.hashes, &right.hashes))
        })
        .collect();
    let mut score = vec![0.0_f64; (a.len() + 1) * columns];
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let pair = similarities[(i - 1) * b.len() + j - 1];
            let matched = match pair >= MIN_PAGE_SIMILARITY {
                true => score[(i - 1) * columns + j - 1] + pair,
                false => f64::NEG_INFINITY,
            };
            score[i * columns + j] = matched
                .max(score[(i - 1) * columns + j])
                .max(score[i * columns + j - 1]);
        }
    }
    let mut pairs = VecDeque::new();
    let (mut i, mut j) = (a.len(), b.len());
    while i > 0 || j > 0 {
        let here = score[i * columns + j];
        if i > 0 && j > 0 {
            let pair = similarities[(i - 1) * b.len() + j - 1];
            if pair >= MIN_PAGE_SIMILARITY && here == score[(i - 1) * columns + j - 1] + pair {
                pairs.push_front((Some(i - 1), Some(j - 1)));
                i -= 1;
                j -= 1;
                continue;
            }
        }
        if i > 0 && (j == 0 || here == score[(i - 1) * columns + j]) {
            pairs.push_front((Some(i - 1), None));
            i -= 1;
        } else {
            pairs.push_front((None, Some(j - 1)));
            j -= 1;
        }
    }
    pairs.into()
}

/// The words that changed from `a` to `b`, at most [`MAX_TEXT_CHANGES`], and how many more did.
fn text_changes(a: &[String], b: &[String]) -> (Vec<TextChange>, usize) {
    let deadline = Instant::now() + TEXT_DIFF_TIME;
    let changes: Vec<TextChange> =
        capture_diff_slices_deadline(Algorithm::Myers, a, b, Some(deadline))
            .iter()
            .map(|operation| operation.as_tag_tuple())
            .filter(|(tag, _, _)| *tag != DiffTag::Equal)
            .map(|(_, removed, added)| TextChange {
                removed: a[removed].join(WORD_SEPARATOR),
                added: b[added].join(WORD_SEPARATOR),
            })
            .collect();
    let omitted = changes.len().saturating_sub(MAX_TEXT_CHANGES);
    (
        changes.into_iter().take(MAX_TEXT_CHANGES).collect(),
        omitted,
    )
}

/// A box of whole cells, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PixelBox {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl PixelBox {
    fn area(&self) -> f64 {
        ((self.x1 - self.x0) * (self.y1 - self.y0)) as f64
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }

    fn union(&self, other: &Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn points(&self) -> DiffBox {
        let points = |pixels: usize| round(pixels as f64 * POINTS_PER_PIXEL);
        DiffBox {
            x: points(self.x0),
            y: points(self.y0),
            w: points(self.x1 - self.x0),
            h: points(self.y1 - self.y0),
        }
    }
}

/// Boxes around the areas where `a` and `b` differ, laid over each other from their top-left
/// corners, with white past the smaller one's edges, and the size of the canvas they share.
fn changed_boxes(a: &Pixmap, b: &Pixmap) -> (Vec<PixelBox>, (usize, usize)) {
    let width = usize::from(a.width().max(b.width()));
    let height = usize::from(a.height().max(b.height()));
    let (columns, rows) = (width.div_ceil(CELL_PIXELS), height.div_ceil(CELL_PIXELS));
    let mut counts = vec![0_usize; columns * rows];
    for y in 0..height {
        for x in 0..width {
            if color(a, x, y)
                .iter()
                .zip(color(b, x, y))
                .any(|(left, right)| left.abs_diff(right) > PIXEL_TOLERANCE)
            {
                counts[(y / CELL_PIXELS) * columns + x / CELL_PIXELS] += 1;
            }
        }
    }
    let changed: Vec<bool> = counts
        .iter()
        .map(|&count| count >= MIN_CHANGED_PIXELS)
        .collect();
    let mut distance = MERGE_DISTANCE_CELLS;
    let boxes = loop {
        let boxes = merged(&changed, columns, rows, distance, (width, height));
        if boxes.len() <= MAX_BOXES {
            break boxes;
        }
        distance *= 2;
    };
    (boxes, (width, height))
}

fn color(image: &Pixmap, x: usize, y: usize) -> [u8; 3] {
    let (width, height) = (usize::from(image.width()), usize::from(image.height()));
    match x < width && y < height {
        true => {
            let pixel = image.data()[y * width + x];
            [pixel.r, pixel.g, pixel.b]
        }
        false => WHITE,
    }
}

/// The changed cells grouped with those `distance` cells away or closer, as boxes in pixels
/// within `canvas`, merged until none overlap.
fn merged(
    changed: &[bool],
    columns: usize,
    rows: usize,
    distance: usize,
    canvas: (usize, usize),
) -> Vec<PixelBox> {
    let mut seen = vec![false; changed.len()];
    let mut boxes: Vec<PixelBox> = Vec::new();
    for start in 0..changed.len() {
        if !changed[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut queue = VecDeque::from([start]);
        let (mut x0, mut y0, mut x1, mut y1) = (columns, rows, 0, 0);
        while let Some(cell) = queue.pop_front() {
            let (column, row) = (cell % columns, cell / columns);
            (x0, y0, x1, y1) = (x0.min(column), y0.min(row), x1.max(column), y1.max(row));
            for near_row in row.saturating_sub(distance)..=(row + distance).min(rows - 1) {
                for near_column in
                    column.saturating_sub(distance)..=(column + distance).min(columns - 1)
                {
                    let near = near_row * columns + near_column;
                    if changed[near] && !seen[near] {
                        seen[near] = true;
                        queue.push_back(near);
                    }
                }
            }
        }
        boxes.push(PixelBox {
            x0: x0 * CELL_PIXELS,
            y0: y0 * CELL_PIXELS,
            x1: ((x1 + 1) * CELL_PIXELS).min(canvas.0),
            y1: ((y1 + 1) * CELL_PIXELS).min(canvas.1),
        });
    }
    loop {
        let overlap = (0..boxes.len()).find_map(|i| {
            (i + 1..boxes.len())
                .find(|&j| boxes[i].overlaps(&boxes[j]))
                .map(|j| (i, j))
        });
        let Some((i, j)) = overlap else {
            return boxes;
        };
        let other = boxes.swap_remove(j);
        boxes[i] = boxes[i].union(&other);
    }
}
