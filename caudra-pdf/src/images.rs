//! The raster images a page places, where it places them, as PNG files, or as the JPEG files the
//! PDF holds when they can pass through as they are.

use std::io::Cursor;

use hayro_interpret::font::Glyph;
use hayro_interpret::hayro_syntax::Filter;
use hayro_interpret::hayro_syntax::object::{Array, Name, Stream};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, GlyphDrawMode, Image, ImageData, InterpreterCache,
    LumaData, Paint, PathDrawMode, RasterImage, SoftMask, TransformExt, interpret_page,
};
use image::{
    DynamicImage, GrayAlphaImage, GrayImage, ImageFormat as Encoding, RgbImage, RgbaImage,
};
use kurbo::{Affine, BezPath, Rect};
use serde::{Deserialize, Serialize};

use crate::{MAX_IMAGE_PIXELS, MAX_PAGE_IMAGES, PdfError, count_output, open, round, selected};

const DEVICE_COLOR_SPACES: &[&str] = &["DeviceRGB", "DeviceGray"];
const ICC_BASED: &str = "ICCBased";
/// The components of an ICC-based color space a JPEG viewer shows as the PDF does: gray and RGB.
const PLAIN_COMPONENTS: &[u32] = &[1, 3];
/// Entries that change how a JPEG's pixels show on the page, so that its file alone would show
/// them otherwise.
const ALTERING_KEYS: [&[u8]; 3] = [b"SMask", b"Mask", b"Decode"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
}

/// An image a page places, with the box it fills on the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageImage {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub width_px: u32,
    pub height_px: u32,
    pub format: ImageFormat,
    /// The image file, which crosses between processes beside the answer rather than in it.
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

/// The raster images page `page` places, in drawing order, each time it places one.
pub fn images(bytes: &[u8], page: usize) -> Result<Vec<PageImage>, PdfError> {
    let pdf = open(bytes)?;
    let pages = pdf.pages();
    let index = selected(Some(&[page]), pages.len(), 1)?[0];
    let page = &pages[index];
    let cache = InterpreterCache::new();
    let (width, height) = page.render_dimensions();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        &cache,
        page.xref(),
        workcell_pdf_text::settings(),
    );
    let mut collector = Collector {
        page: index + 1,
        found: Vec::new(),
        total: 0,
        error: None,
    };
    interpret_page(page, &mut context, &mut collector);
    match collector.error {
        Some(error) => Err(error),
        None => Ok(collector.found),
    }
}

struct Collector {
    page: usize,
    found: Vec<PageImage>,
    total: u64,
    error: Option<PdfError>,
}

impl Collector {
    fn add(&mut self, raster: &RasterImage<'_>, transform: Affine) -> Result<(), PdfError> {
        if self.found.len() >= MAX_PAGE_IMAGES {
            return Err(PdfError::TooManyImages {
                page: self.page,
                limit: MAX_PAGE_IMAGES,
            });
        }
        let (width, height) = (raster.width(), raster.height());
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            return Err(PdfError::ImageTooLarge {
                page: self.page,
                width: width.into(),
                height: height.into(),
                limit: MAX_IMAGE_PIXELS,
            });
        }
        let placed =
            transform.transform_rect_bbox(Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
        let (format, bytes, width_px, height_px) = match passed_through(raster.stream()) {
            Some(jpeg) => (ImageFormat::Jpeg, jpeg, width, height),
            None => {
                let mut encoded = None;
                raster.with_rgba(|data, alpha| encoded = Some(png(data, alpha)), None);
                let Some(encoded) = encoded else {
                    return Ok(());
                };
                let (png, width, height) = encoded?;
                (ImageFormat::Png, png, width, height)
            }
        };
        count_output(&mut self.total, bytes.len())?;
        self.found.push(PageImage {
            x: round(placed.x0),
            y: round(placed.y0),
            w: round(placed.width()),
            h: round(placed.height()),
            width_px,
            height_px,
            format,
            bytes,
        });
        Ok(())
    }
}

impl<'a> Device<'a> for Collector {
    fn set_soft_mask(&mut self, _: Option<SoftMask<'a>>) {}
    fn set_blend_mode(&mut self, _: BlendMode) {}
    fn draw_path(&mut self, _: &BezPath, _: Affine, _: &Paint<'a>, _: &PathDrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph(
        &mut self,
        _: &Glyph<'a>,
        _: Affine,
        _: Affine,
        _: &Paint<'a>,
        _: &GlyphDrawMode,
    ) {
    }
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'a, '_>, transform: Affine) {
        if self.error.is_some() {
            return;
        }
        if let Image::Raster(raster) = image
            && let Err(error) = self.add(&raster, transform)
        {
            self.error = Some(error);
        }
    }
}

/// The JPEG file `stream` holds, when it holds only one and shows on the page as the file alone
/// would: gray or RGB, with no mask or decode array.
fn passed_through(stream: &Stream<'_>) -> Option<Vec<u8>> {
    let dict = stream.dict();
    let plain_colors = match dict.get::<Name<'_>>(b"ColorSpace") {
        Some(name) => DEVICE_COLOR_SPACES.contains(&name.as_str()),
        None => dict.get::<Array<'_>>(b"ColorSpace").is_some_and(|space| {
            let mut items = space.flex_iter();
            items
                .next::<Name<'_>>()
                .is_some_and(|name| name.as_str() == ICC_BASED)
                && items
                    .next::<Stream<'_>>()
                    .and_then(|profile| profile.dict().get::<u32>(b"N"))
                    .is_some_and(|components| PLAIN_COMPONENTS.contains(&components))
        }),
    };
    let plain = stream.filters().as_slice() == [Filter::DctDecode]
        && plain_colors
        && !ALTERING_KEYS.iter().any(|key| dict.contains_key(key));
    plain.then(|| stream.raw_data().into_owned())
}

/// `data` with `alpha`, when it matches in size, as a PNG file, and its size in pixels.
fn png(data: ImageData, alpha: Option<LumaData>) -> Result<(Vec<u8>, u32, u32), PdfError> {
    let (width, height) = (data.width(), data.height());
    let alpha = alpha.filter(|alpha| (alpha.width, alpha.height) == (width, height));
    let image = match (data, alpha) {
        (ImageData::Rgb(rgb), None) => {
            RgbImage::from_raw(width, height, rgb.data).map(DynamicImage::ImageRgb8)
        }
        (ImageData::Luma(luma), None) => {
            GrayImage::from_raw(width, height, luma.data).map(DynamicImage::ImageLuma8)
        }
        (ImageData::Rgb(rgb), Some(alpha)) => {
            let pixels = rgb
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .zip(&alpha.data)
                .flat_map(|(&[red, green, blue], &opacity)| [red, green, blue, opacity])
                .collect();
            RgbaImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgba8)
        }
        (ImageData::Luma(luma), Some(alpha)) => {
            let pixels = luma
                .data
                .iter()
                .zip(&alpha.data)
                .flat_map(|(&gray, &opacity)| [gray, opacity])
                .collect();
            GrayAlphaImage::from_raw(width, height, pixels).map(DynamicImage::ImageLumaA8)
        }
    }
    .ok_or_else(|| PdfError::Encode(format!("{width}x{height} pixels do not fill the image")))?;
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), Encoding::Png)
        .map_err(|error| PdfError::Encode(error.to_string()))?;
    Ok((png, width, height))
}
