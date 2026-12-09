//! Pages drawn to PNG with hayro's renderer.

use hayro::vello_cpu::Pixmap;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use hayro_interpret::InterpreterSettings;
use hayro_interpret::hayro_syntax::page::Page;
use serde::{Deserialize, Serialize};

use crate::{
    MAX_PPI, MAX_RENDER_PAGES, MAX_RENDER_PIXELS, MIN_PPI, PdfError, count_output, open, scale,
    selected,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderOptions {
    pub pages: RenderPages,
    /// Pixels per inch: 72 draws one pixel per point.
    pub ppi: f32,
}

/// The pages a render draws, at most [`MAX_RENDER_PAGES`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RenderPages {
    /// These pages, numbered from 1, each of which must exist.
    Listed(Vec<usize>),
    /// The first this many pages, or every page of a PDF with fewer.
    First(usize),
}

/// A page drawn on white.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderedPage {
    pub page: usize,
    pub width: u32,
    pub height: u32,
    /// The PNG file, which crosses between processes beside the answer rather than in it.
    #[serde(skip)]
    pub png: Vec<u8>,
}

/// The pages `options` names drawn as PNG files.
pub fn render(bytes: Vec<u8>, options: &RenderOptions) -> Result<Vec<RenderedPage>, PdfError> {
    check_ppi(options.ppi)?;
    let pdf = open(bytes)?;
    let pages = pdf.pages();
    let indices = match &options.pages {
        RenderPages::Listed(listed) => selected(Some(listed), pages.len(), MAX_RENDER_PAGES)?,
        RenderPages::First(first) => {
            let first: Vec<usize> = (1..=(*first).min(pages.len())).collect();
            selected(Some(&first), pages.len(), MAX_RENDER_PAGES)?
        }
    };
    let settings = workcell_pdf_text::settings();
    let cache = RenderCache::new();
    let mut total = 0;
    indices
        .into_iter()
        .map(|index| {
            let pixmap = pixmap(&pages[index], index, options.ppi, &cache, &settings)?;
            let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
            let png = pixmap
                .into_png()
                .map_err(|error| PdfError::Encode(error.to_string()))?;
            count_output(&mut total, png.len())?;
            Ok(RenderedPage {
                page: index + 1,
                width,
                height,
                png,
            })
        })
        .collect()
}

pub(crate) fn check_ppi(ppi: f32) -> Result<(), PdfError> {
    match (MIN_PPI..=MAX_PPI).contains(&ppi) {
        true => Ok(()),
        false => Err(PdfError::Ppi {
            ppi,
            min: MIN_PPI,
            max: MAX_PPI,
        }),
    }
}

/// `page`, the page at `index`, drawn on white at `ppi` as displayed, its `/UserUnit` applied,
/// within [`MAX_RENDER_PIXELS`].
pub(crate) fn pixmap<'a>(
    page: &'a Page<'a>,
    index: usize,
    ppi: f32,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
) -> Result<Pixmap, PdfError> {
    let factor = scale(ppi);
    let (_, bounds) = workcell_pdf_text::displayed(page);
    let pixels = |points: f64| (points * f64::from(factor)).floor().max(0.0) as u64;
    let (width, height) = (pixels(bounds.width()), pixels(bounds.height()));
    let unit = workcell_pdf_text::user_unit(page) as f32;
    let side = u64::from(u16::MAX);
    if width == 0 || height == 0 {
        return Err(PdfError::Malformed);
    }
    if width > side || height > side || width * height > MAX_RENDER_PIXELS {
        return Err(PdfError::RenderTooLarge {
            page: index + 1,
            width,
            height,
            limit: MAX_RENDER_PIXELS,
        });
    }
    let pixmap_settings = PixmapSettings {
        x_scale: factor * unit,
        y_scale: factor * unit,
        bg_color: WHITE,
    };
    Ok(hayro::render(
        page,
        cache,
        settings,
        &RenderSettings::default(),
        &pixmap_settings,
    ))
}
