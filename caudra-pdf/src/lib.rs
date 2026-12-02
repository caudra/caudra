//! Reads PDF files with hayro: what a document holds ([`info`]), its text with positions and
//! blocks ([`text`]), page images ([`render`]), the raster images a page places ([`images`]),
//! and what changed between two documents ([`diff`]).
//!
//! Every function is pure over the file's bytes, with no I/O, and holds its work to the named
//! limits below, refusing past them with a [`PdfError`]. Untrusted files belong in an engine
//! process with a time and memory cap: a limit here bounds what a call asks for, not how long
//! hayro takes.
//!
//! Positions and sizes are in PDF points (1/72 inch) on the page as displayed: scaled by the
//! page's `/UserUnit`, the origin is its top-left corner after its `/Rotate`, x grows to the right
//! and y grows downwards. Pages are numbered from 1.

mod diff;
mod fonts;
mod images;
mod info;
mod render;
mod text;

use hayro_interpret::hayro_syntax::Pdf;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use workcell_pdf_text::OpenError;

pub use diff::{
    Diff, DiffBox, DiffOptions, MAX_CHANGE_CHARS, MAX_DIFF_TEXT_BYTES, PageDiff, PagePair,
    PageSize, TextChange, diff,
};
pub use fonts::FontInfo;
pub use images::{ImageFormat, PageImage, images};
pub use info::{Info, Metadata, OutlineEntry, PageInfo, info};
pub use render::{RenderOptions, RenderPages, RenderedPage, render};
pub use text::{Block, PageText, Run, TextOptions, TextPages, text};

const MEBIBYTE: u64 = 1024 * 1024;
/// The largest PDF file read.
pub const MAX_INPUT_BYTES: u64 = 256 * MEBIBYTE;
/// The most pages a document read may have.
pub const MAX_PAGES: usize = 10_000;
/// The most characters one page's text may hold.
pub const MAX_PAGE_CHARS: usize = workcell_pdf_text::MAX_PAGE_CHARS;
/// The most bytes one call's answer may carry: text, page images, or embedded images.
pub const MAX_OUTPUT_BYTES: u64 = 128 * MEBIBYTE;
/// The most pages one render call draws.
pub const MAX_RENDER_PAGES: usize = 50;
/// The lowest and highest resolutions a page renders at, in pixels per inch.
pub const MIN_PPI: f32 = 9.0;
pub const MAX_PPI: f32 = 600.0;
/// The most pixels one rendered page may have: about 160 MiB of RGBA.
pub const MAX_RENDER_PIXELS: u64 = 40_000_000;
/// The most raster images one page may place.
pub const MAX_PAGE_IMAGES: usize = 200;
/// The most pixels one embedded image may have.
pub const MAX_IMAGE_PIXELS: u64 = 64_000_000;
/// The most pages each side of a diff may have.
pub const MAX_DIFF_PAGES: usize = 200;
/// Points per inch, which turns resolutions into scale factors.
const POINTS_PER_INCH: f32 = 72.0;
/// Positions and sizes are rounded to this many steps per point.
const ROUNDING: f64 = 100.0;
/// Shares are rounded to this many steps.
const RATIO_ROUNDING: f64 = 1_000_000.0;

/// Why a PDF could not be read as asked.
#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
pub enum PdfError {
    #[error("the PDF is {size} bytes, over the {limit}-byte limit")]
    TooLarge { size: u64, limit: u64 },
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
    #[error("the PDF has {pages} pages, over the {limit}-page limit")]
    TooManyPages { pages: usize, limit: usize },
    #[error("page {page} does not exist; the PDF has {pages} pages")]
    NoSuchPage { page: usize, pages: usize },
    #[error("{selected} pages were asked for, over the {limit}-page limit")]
    TooManyPagesSelected { selected: usize, limit: usize },
    #[error("page {page} holds more than {limit} characters")]
    TooMuchText { page: usize, limit: usize },
    #[error("{ppi} pixels per inch is outside the {min} to {max} range")]
    Ppi { ppi: f32, min: f32, max: f32 },
    #[error(
        "page {page} would be {width}x{height} pixels, over the {limit}-pixel limit; ask for fewer pixels per inch"
    )]
    RenderTooLarge {
        page: usize,
        width: u64,
        height: u64,
        limit: u64,
    },
    #[error("page {page} places more than {limit} images")]
    TooManyImages { page: usize, limit: usize },
    #[error("an image on page {page} is {width}x{height} pixels, over the {limit}-pixel limit")]
    ImageTooLarge {
        page: usize,
        width: u64,
        height: u64,
        limit: u64,
    },
    #[error("the answer would be over the {limit}-byte limit; ask for fewer pages")]
    OutputTooLarge { limit: u64 },
    #[error("an image could not be encoded: {0}")]
    Encode(String),
}

impl From<OpenError> for PdfError {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::NotPdf => Self::NotPdf,
            OpenError::Truncated => Self::Truncated,
            OpenError::Malformed => Self::Malformed,
            OpenError::PasswordProtected => Self::PasswordProtected,
            OpenError::UnsupportedEncryption => Self::UnsupportedEncryption,
        }
    }
}

/// Opens `bytes` within [`MAX_INPUT_BYTES`] and [`MAX_PAGES`].
fn open(bytes: Vec<u8>) -> Result<Pdf, PdfError> {
    let size = bytes.len() as u64;
    if size > MAX_INPUT_BYTES {
        return Err(PdfError::TooLarge {
            size,
            limit: MAX_INPUT_BYTES,
        });
    }
    let pdf = workcell_pdf_text::open(bytes)?;
    let pages = pdf.pages().len();
    if pages > MAX_PAGES {
        return Err(PdfError::TooManyPages {
            pages,
            limit: MAX_PAGES,
        });
    }
    Ok(pdf)
}

/// The zero-based indices of `pages`, numbered from 1, in the order given, or every page when
/// none are named; at most `limit` of them.
fn selected(pages: Option<&[usize]>, count: usize, limit: usize) -> Result<Vec<usize>, PdfError> {
    let indices: Vec<usize> = match pages {
        None if count > limit => {
            return Err(PdfError::TooManyPages {
                pages: count,
                limit,
            });
        }
        None => (0..count).collect(),
        Some(pages) => pages
            .iter()
            .map(|&page| match page {
                1.. if page <= count => Ok(page - 1),
                _ => Err(PdfError::NoSuchPage { page, pages: count }),
            })
            .collect::<Result<_, _>>()?,
    };
    if indices.len() > limit {
        return Err(PdfError::TooManyPagesSelected {
            selected: indices.len(),
            limit,
        });
    }
    Ok(indices)
}

/// Adds `bytes` to what an answer carries so far, within [`MAX_OUTPUT_BYTES`].
fn count_output(total: &mut u64, bytes: usize) -> Result<(), PdfError> {
    *total = total.saturating_add(bytes as u64);
    match *total > MAX_OUTPUT_BYTES {
        true => Err(PdfError::OutputTooLarge {
            limit: MAX_OUTPUT_BYTES,
        }),
        false => Ok(()),
    }
}

fn round(value: f64) -> f64 {
    (value * ROUNDING).round() / ROUNDING
}

/// `ratio`, a share from 0 to 1, rounded finely enough that a change of a few points on a page
/// still shows.
fn round_ratio(ratio: f64) -> f64 {
    (ratio * RATIO_ROUNDING).round() / RATIO_ROUNDING
}

fn scale(ppi: f32) -> f32 {
    ppi / POINTS_PER_INCH
}

#[cfg(test)]
mod tests;
