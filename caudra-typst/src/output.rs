//! What a compiled document turns into: one PDF, or one PNG or SVG per selected page, held to the
//! output limits.

use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};
use typst::diag::SourceDiagnostic;
use typst::ecow::EcoVec;
use typst::foundations::{Datetime, Smart};
use typst::layout::PageRanges;
use typst::utils::Scalar;
use typst_layout::{Page, PagedDocument};
pub use typst_pdf::PdfStandard;
use typst_pdf::{PdfOptions, PdfStandards, Timestamp};
use typst_render::RenderOptions;
use typst_svg::SvgOptions;

use crate::{CompileError, Now};

/// The resolution a PNG is rendered at when the request names none.
pub const DEFAULT_PPI: f32 = 144.0;
pub const MIN_PPI: f32 = 1.0;
pub const MAX_PPI: f32 = 1200.0;
/// The most pages one compilation renders as PNG or SVG.
pub const MAX_IMAGE_PAGES: usize = 64;
/// The most pixels one PNG page may have: an A4 page at 600 ppi has about 35 million.
pub const MAX_PIXELS_PER_PAGE: u64 = 40_000_000;
/// The most bytes one compilation's output may hold together.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;
/// Typographic points in an inch.
const POINTS_PER_INCH: f64 = 72.0;
const SECONDS_PER_MINUTE: i32 = 60;
/// The PDF standards that require a tagged PDF, which a page selection leaves untagged.
const TAGGED_STANDARDS: &[(PdfStandard, &str)] = &[
    (PdfStandard::A_1a, "PDF/A-1a"),
    (PdfStandard::A_2a, "PDF/A-2a"),
    (PdfStandard::A_3a, "PDF/A-3a"),
    (PdfStandard::Ua_1, "PDF/UA-1"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Pdf,
    Png,
    Svg,
}

/// Pages `first` to `last`, 1-based and inclusive; an open end runs to the document's edge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRange {
    pub first: Option<NonZeroUsize>,
    pub last: Option<NonZeroUsize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputOptions {
    pub format: Format,
    /// The pages to produce; every page when none.
    #[serde(default)]
    pub pages: Option<Vec<PageRange>>,
    /// The resolution of a PNG; [`DEFAULT_PPI`] when none.
    #[serde(default)]
    pub ppi: Option<f32>,
    /// The PDF standards a PDF must conform to.
    #[serde(default)]
    pub pdf_standards: Vec<PdfStandard>,
    /// For PNG and SVG, the most pages rendered: the first of the selection, the rest left out.
    #[serde(default)]
    pub max_pages: Option<usize>,
    /// Whether the compilation stops once the document is laid out, producing no output, as a
    /// check does.
    #[serde(default)]
    pub layout_only: bool,
    /// The most bytes the output may hold, never above [`MAX_OUTPUT_BYTES`]; that limit when none.
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

/// [`OutputOptions`] checked and in Typst's terms.
pub(crate) struct Export {
    format: Format,
    pages: Option<PageRanges>,
    max_pages: usize,
    pub(crate) layout_only: bool,
    max_bytes: usize,
    pixel_per_pt: f64,
    standards: PdfStandards,
}

/// The 1-based numbers of the pages rendered, and the output's files.
type Exported = (Vec<usize>, Vec<Vec<u8>>);

impl OutputOptions {
    pub(crate) fn validated(&self) -> Result<Export, CompileError> {
        let ppi = self.ppi.unwrap_or(DEFAULT_PPI);
        if !(MIN_PPI..=MAX_PPI).contains(&ppi) {
            return Err(CompileError::Ppi(ppi));
        }
        let pages = self
            .pages
            .as_ref()
            .map(|ranges| {
                ranges
                    .iter()
                    .map(|range| match (range.first, range.last) {
                        (Some(first), Some(last)) if last < first => Err(CompileError::PageRange {
                            first: first.get(),
                            last: last.get(),
                        }),
                        (first, last) => Ok(first..=last),
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map(PageRanges::new)
            })
            .transpose()?;
        if pages.is_some()
            && let Some((_, name)) = TAGGED_STANDARDS
                .iter()
                .find(|(standard, _)| self.pdf_standards.contains(standard))
        {
            return Err(CompileError::PdfStandards(format!(
                "{name} needs a tagged PDF of the whole document, so it cannot be combined with a page selection"
            )));
        }
        let standards = PdfStandards::new(&self.pdf_standards)
            .map_err(|error| CompileError::PdfStandards(error.message().to_string()))?;
        Ok(Export {
            format: self.format,
            pages,
            max_pages: self.max_pages.unwrap_or(usize::MAX),
            layout_only: self.layout_only,
            max_bytes: self
                .max_bytes
                .map_or(MAX_OUTPUT_BYTES, |limit| limit.min(MAX_OUTPUT_BYTES)),
            pixel_per_pt: f64::from(ppi) / POINTS_PER_INCH,
            standards,
        })
    }
}

/// The output of `document` as `export` asks, or the errors the PDF export found, or why the
/// limits refuse it.
pub(crate) fn export(
    document: &PagedDocument,
    export: &Export,
    now: &Now,
) -> Result<Result<Exported, EcoVec<SourceDiagnostic>>, CompileError> {
    if export.format == Format::Pdf {
        return match pdf(document, export, now) {
            Ok(pdf) if pdf.len() > export.max_bytes => Err(CompileError::OutputTooLarge {
                limit: export.max_bytes,
            }),
            Ok(pdf) => Ok(Ok((Vec::new(), vec![pdf]))),
            Err(errors) => Ok(Err(errors)),
        };
    }
    let selected: Vec<(usize, &Page)> = document
        .pages()
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            export
                .pages
                .as_ref()
                .is_none_or(|ranges| ranges.includes_page_index(*index))
        })
        .map(|(index, page)| (index + 1, page))
        .take(export.max_pages)
        .collect();
    if selected.len() > MAX_IMAGE_PAGES {
        return Err(CompileError::TooManyPages {
            pages: selected.len(),
        });
    }
    let mut files = Vec::with_capacity(selected.len());
    let mut total = 0;
    for (number, page) in &selected {
        let file = match export.format {
            Format::Png => png(*number, page, export.pixel_per_pt)?,
            _ => typst_svg::svg(page, &SvgOptions::default()).into_bytes(),
        };
        total += file.len();
        if total > export.max_bytes {
            return Err(CompileError::OutputTooLarge {
                limit: export.max_bytes,
            });
        }
        files.push(file);
    }
    Ok(Ok((
        selected.into_iter().map(|(number, _)| number).collect(),
        files,
    )))
}

fn pdf(
    document: &PagedDocument,
    export: &Export,
    now: &Now,
) -> Result<Vec<u8>, EcoVec<SourceDiagnostic>> {
    let options = PdfOptions {
        ident: Smart::Auto,
        creator: Smart::Auto,
        timestamp: timestamp(now),
        page_ranges: export.pages.clone(),
        standards: export.standards.clone(),
        tagged: export.pages.is_none(),
        pretty: false,
    };
    typst_pdf::pdf(document, &options)
}

/// `now` as a PDF's creation date, in the local time zone.
fn timestamp(now: &Now) -> Option<Timestamp> {
    let local = now.at_offset(now.local_offset_seconds)?;
    let datetime = Datetime::from_ymd_hms(
        local.year().into(),
        local.month().try_into().ok()?,
        local.day().try_into().ok()?,
        local.hour().try_into().ok()?,
        local.minute().try_into().ok()?,
        local.second().try_into().ok()?,
    )?;
    Timestamp::new_local(datetime, now.local_offset_seconds / SECONDS_PER_MINUTE)
}

/// Page `number` rendered at `pixel_per_pt`, refused before it renders when it would be past
/// [`MAX_PIXELS_PER_PAGE`].
fn png(number: usize, page: &Page, pixel_per_pt: f64) -> Result<Vec<u8>, CompileError> {
    let size = page.frame.size();
    let side = |points: f64| (points * pixel_per_pt).round().max(1.0) as u64;
    let pixels = side(size.x.to_pt()).saturating_mul(side(size.y.to_pt()));
    if pixels > MAX_PIXELS_PER_PAGE {
        return Err(CompileError::PageTooLarge {
            page: number,
            pixels,
        });
    }
    let options = RenderOptions {
        pixel_per_pt: Scalar::new(pixel_per_pt),
        render_bleed: false,
    };
    typst_render::render(page, &options)
        .encode_png()
        .map_err(|error| CompileError::Png {
            page: number,
            why: error.to_string(),
        })
}
