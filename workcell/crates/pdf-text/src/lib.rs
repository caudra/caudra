#![forbid(unsafe_code)]

//! Text from PDF pages, read with hayro, with lines in the order the page draws them.
//!
//! Positions are in PDF points on the page as displayed: scaled by the page's `/UserUnit`, the
//! origin is the top-left corner after its `/Rotate`, and y grows downwards. A run's box spans
//! its glyphs' advances, from three quarters of the font size above the baseline to a quarter
//! below.
//!
//! Glyphs fall into four groups by writing direction. Within one, glyphs that follow each other
//! on a baseline form runs, and runs form lines in content-stream order: a line ends when the
//! baseline changes or the text jumps back to the left. Right-to-left lines are turned back into
//! logical order. The order is the producer's, which is reading order for nearly every PDF.

mod layout;

use std::sync::Arc;

use hayro_interpret::font::{FontQuery, Glyph, GlyphRun, StandardFont};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, RenderContent, SoftMask, TransformExt, interpret_page,
};
use kurbo::{Affine, BezPath, Point, Rect};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unicode_normalization::char::is_combining_mark;

pub use hayro_interpret;
pub use layout::{Line, PageText, Run, join_line};

use layout::{Char, Quadrant};

/// What starts every PDF file, within [`HEADER_WINDOW`] bytes of its start.
pub const PDF_MAGIC: &[u8] = b"%PDF-";
/// Separates pages in [`document_text`].
pub const PAGE_SEPARATOR: char = '\u{000c}';
/// The most characters one page collects; the rest of the page is left out.
pub const MAX_PAGE_CHARS: usize = 500_000;
const HEADER_WINDOW: usize = 1024;
/// How far before its end a complete file holds its last `startxref` and `%%EOF`. Past it, a
/// file may still end in padding, after a last `startxref` that leads to a cross-reference.
const TRAILER_WINDOW: usize = 8 * 1024;
/// What starts a cross-reference table, as against a stream.
pub const CROSS_REFERENCE_TABLE: &[u8] = b"xref";
const DECIMAL: usize = 10;
const USER_UNIT: &[u8] = b"UserUnit";
const END_OF_FILE: &[u8] = b"%%EOF";
const START_XREF: &[u8] = b"startxref";
const UTF16_BOM: &[u8] = &[0xFE, 0xFF];
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UNITS_PER_EM: f64 = 1000.0;
/// How far outside the page, in points, a glyph's origin may lie and still count.
const BOUNDS_MARGIN: f64 = 2.0;
/// Glyphs smaller than this, in points, are left out.
const MIN_GLYPH_SIZE: f64 = 0.5;
/// A glyph drawn again within this share of its size from the last one is a fake-bold copy.
const DUPLICATE_DISTANCE: f64 = 0.1;

/// Why a PDF could not be opened.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenError {
    #[error("the file is not a PDF")]
    NotPdf,
    #[error("the PDF is cut off before its end, so it cannot be read")]
    Truncated,
    #[error("the PDF is damaged and cannot be read")]
    Malformed,
    #[error("the PDF is protected by a password")]
    PasswordProtected,
    #[error("the PDF is encrypted in a way that cannot be read")]
    UnsupportedEncryption,
}

/// Opens `bytes` as a PDF. An encrypted PDF opens when its user password is empty.
///
/// A file with neither a cross-reference its last `startxref` leads to nor `%%EOF` near its end
/// is cut off, even when hayro repairs it, since the repair loses what the trailer held, such as
/// the encryption. A file that fails to open without a cross-reference is cut off too, since
/// fonts may hold `%%EOF` of their own.
pub fn open(bytes: Vec<u8>) -> Result<Pdf, OpenError> {
    let header = &bytes[..bytes.len().min(HEADER_WINDOW)];
    if !contains(header, PDF_MAGIC) {
        return Err(OpenError::NotPdf);
    }
    let tail = &bytes[bytes.len().saturating_sub(TRAILER_WINDOW)..];
    let cross_reference = contains(tail, START_XREF) || last_cross_reference(&bytes).is_some();
    let complete = cross_reference || contains(tail, END_OF_FILE);
    match Pdf::new(Arc::new(bytes)) {
        Ok(_) if !complete => Err(OpenError::Truncated),
        Ok(pdf) => Ok(pdf),
        Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => {
            Err(OpenError::PasswordProtected)
        }
        Err(LoadPdfError::Decryption(_)) => Err(OpenError::UnsupportedEncryption),
        Err(LoadPdfError::Invalid) if cross_reference => Err(OpenError::Malformed),
        Err(LoadPdfError::Invalid) => Err(OpenError::Truncated),
    }
}

/// The bytes from where the last `startxref` of `bytes` leads, when a cross-reference table or
/// stream starts at that offset inside them.
pub fn last_cross_reference(bytes: &[u8]) -> Option<&[u8]> {
    let at = bytes
        .windows(START_XREF.len())
        .rposition(|window| window == START_XREF)?;
    let offset = bytes[at + START_XREF.len()..]
        .trim_ascii_start()
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .try_fold(0_usize, |offset, digit| {
            offset
                .checked_mul(DECIMAL)?
                .checked_add(usize::from(digit - b'0'))
        })?;
    bytes
        .get(offset..)
        .map(<[u8]>::trim_ascii_start)
        .filter(|target| {
            target.starts_with(CROSS_REFERENCE_TABLE)
                || target.first().is_some_and(u8::is_ascii_digit)
        })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The scale of one unit of `page`'s space: its `/UserUnit` in points, 1 when it names none.
pub fn user_unit(page: &Page<'_>) -> f64 {
    page.raw()
        .get::<f64>(USER_UNIT)
        .filter(|unit| unit.is_finite() && *unit > 0.0)
        .unwrap_or(1.0)
}

/// How `page`'s content maps onto the page as displayed, in points with its `/UserUnit` and
/// `/Rotate` applied, and the displayed page's bounds.
pub fn displayed(page: &Page<'_>) -> (Affine, Rect) {
    let unit = user_unit(page);
    let (width, height) = page.render_dimensions();
    (
        Affine::scale(unit) * page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, f64::from(width) * unit, f64::from(height) * unit),
    )
}

/// A PDF text string, such as a title: UTF-16 or UTF-8 after a byte order mark, else
/// PDFDocEncoding, read as Latin-1, which it matches for letters. Runs of whitespace become one
/// space, and empty text is none.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    let text = if let Some(utf16) = bytes.strip_prefix(UTF16_BOM) {
        let units: Vec<u16> = utf16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(utf8) = bytes.strip_prefix(UTF8_BOM) {
        String::from_utf8_lossy(utf8).into_owned()
    } else {
        bytes.iter().map(|&byte| char::from(byte)).collect()
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// How hayro reads pages for text and images: the 14 standard fonts come from Typst's assets,
/// predefined CMaps that a PDF does not embed are not loaded, and annotations count, so filled-in
/// form fields read too.
pub fn settings() -> InterpreterSettings {
    InterpreterSettings {
        font_resolver: Arc::new(|query| {
            let font = match query {
                FontQuery::Standard(font) => *font,
                FontQuery::Fallback(fallback) => fallback.pick_standard_font(),
            };
            Some((Arc::new(standard_font(font)), 0))
        }),
        cmap_resolver: Arc::new(|_| None),
        warning_sink: Arc::new(|_| {}),
        render_content: RenderContent::all(),
    }
}

fn standard_font(font: StandardFont) -> &'static [u8] {
    use typst_assets::pdf;
    match font {
        StandardFont::Helvetica => pdf::SANS,
        StandardFont::HelveticaBold => pdf::SANS_BOLD,
        StandardFont::HelveticaOblique => pdf::SANS_ITALIC,
        StandardFont::HelveticaBoldOblique => pdf::SANS_BOLD_ITALIC,
        StandardFont::Courier => pdf::FIXED,
        StandardFont::CourierBold => pdf::FIXED_BOLD,
        StandardFont::CourierOblique => pdf::FIXED_ITALIC,
        StandardFont::CourierBoldOblique => pdf::FIXED_BOLD_ITALIC,
        StandardFont::TimesRoman => pdf::SERIF,
        StandardFont::TimesBold => pdf::SERIF_BOLD,
        StandardFont::TimesItalic => pdf::SERIF_ITALIC,
        StandardFont::TimesBoldItalic => pdf::SERIF_BOLD_ITALIC,
        StandardFont::ZapfDingBats => pdf::DING_BATS,
        StandardFont::Symbol => pdf::SYMBOL,
    }
}

/// The text of every page of `pdf`, separated by [`PAGE_SEPARATOR`], stopping once it passes
/// `max_bytes`. Tells whether it left text out: it stopped early, or a page held more than
/// [`MAX_PAGE_CHARS`].
pub fn document_text(pdf: &Pdf, max_bytes: usize) -> (String, bool) {
    let settings = settings();
    let cache = InterpreterCache::new();
    let mut text = String::new();
    let mut cut = false;
    for (index, page) in pdf.pages().iter().enumerate() {
        if index > 0 {
            text.push(PAGE_SEPARATOR);
        }
        let page = page_text(page, &cache, &settings);
        cut |= page.cut;
        text.push_str(&page.text());
        if text.len() > max_bytes {
            let mut end = max_bytes;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            return (text, true);
        }
    }
    (text, cut)
}

/// The text of `page` in lines, with each run's position.
pub fn page_text<'a>(
    page: &Page<'a>,
    cache: &InterpreterCache<'a>,
    settings: &InterpreterSettings,
) -> PageText {
    let (transform, bounds) = displayed(page);
    let mut context = Context::new(transform, bounds, cache, page.xref(), settings.clone());
    let mut collector = Collector {
        groups: Default::default(),
        bounds: bounds.inflate(BOUNDS_MARGIN, BOUNDS_MARGIN),
        chars: 0,
        unmapped: 0,
        visible_chars: 0,
    };
    interpret_page(page, &mut context, &mut collector);
    let mut text = layout::assemble(&collector.groups);
    text.unmapped = collector.unmapped;
    text.visible_chars = collector.visible_chars;
    text.cut = collector.chars >= MAX_PAGE_CHARS;
    text
}

/// Collects each glyph's text and position, grouped by writing direction.
struct Collector {
    groups: [Vec<Char>; Quadrant::COUNT],
    bounds: Rect,
    chars: usize,
    unmapped: usize,
    visible_chars: usize,
}

impl<'a> Device<'a> for Collector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if matches!(mode, DrawMode::Stroke(_)) {
            return;
        }
        let visible = !matches!(mode, DrawMode::Invisible);
        for glyph in run.glyphs() {
            self.collect(glyph, props.transform * glyph.transform(), visible);
        }
    }
}

impl Collector {
    fn collect(&mut self, glyph: &Glyph<'_>, full: Affine, visible: bool) {
        if self.chars >= MAX_PAGE_CHARS {
            return;
        }
        let Some(unicode) = glyph.as_unicode() else {
            self.unmapped += 1;
            return;
        };
        let origin = full * Point::ZERO;
        if !self.bounds.contains(origin) {
            return;
        }
        let size = (full * Point::new(0.0, UNITS_PER_EM) - origin).hypot();
        if !size.is_finite() || size < MIN_GLYPH_SIZE {
            return;
        }
        let (advance, font) = match glyph {
            Glyph::Outline(outline) => (
                outline.advance_width().map(f64::from),
                Some(outline.identifier().font_key()),
            ),
            Glyph::Type3(_) => (None, None),
        };
        let advance = advance
            .filter(|advance| *advance > 0.0)
            .unwrap_or(UNITS_PER_EM / 2.0);
        let end = full * Point::new(advance, 0.0);
        let quadrant = Quadrant::of(end - origin);
        let (start, finish) = (quadrant.to_frame(origin), quadrant.to_frame(end));
        let text = match unicode {
            BfString::Char(character) => layout::expand_ligature(character),
            BfString::String(text) => text,
        };
        let chars = &mut self.groups[quadrant as usize];
        if text.chars().all(is_combining_mark)
            && let Some(base) = chars.last_mut()
        {
            base.text.push_str(&text);
            return;
        }
        if let Some(last) = chars.last()
            && last.text == text
            && (last.x0 - start.x).abs() < DUPLICATE_DISTANCE * size
            && (last.baseline - start.y).abs() < DUPLICATE_DISTANCE * size
        {
            return;
        }
        if visible {
            self.visible_chars += 1;
        }
        self.chars += 1;
        chars.push(Char {
            rtl: text.chars().any(layout::is_rtl),
            text,
            x0: start.x,
            x1: finish.x.max(start.x),
            baseline: start.y,
            size,
            font,
        });
    }
}

#[cfg(test)]
mod tests;
