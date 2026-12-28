//! Images of the page for the agent: the viewport with a numbered box on each element an
//! observation lists, drawn here rather than in the page, and crops, each kept within the size an
//! image request takes.

use std::io::Cursor;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageFormat, ImageReader, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::BrowserError;

/// The largest image a decision request takes, `MAX_IMAGE_BYTES` in caudra-decision.
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const PNG: &str = "image/png";
pub const JPEG: &str = "image/jpeg";
const JPEG_QUALITY: u8 = 80;
/// Each step down keeps this share of the width and height.
const SHRINK_NUMERATOR: u32 = 3;
const SHRINK_DENOMINATOR: u32 = 4;
const MIN_SIDE: u32 = 16;
const OUTLINE: i64 = 2;
const GLYPH_WIDTH: i64 = 3;
const GLYPH_HEIGHT: i64 = 5;
/// Device pixels per glyph pixel.
const GLYPH_SCALE: i64 = 2;
const LABEL_PADDING: i64 = 2;
const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);
const PALETTE: [Rgba<u8>; 6] = [
    Rgba([230, 25, 75, 255]),
    Rgba([0, 130, 200, 255]),
    Rgba([60, 160, 60, 255]),
    Rgba([245, 130, 48, 255]),
    Rgba([145, 30, 180, 255]),
    Rgba([0, 128, 128, 255]),
];
/// Digits 0 to 9, three pixels wide and five tall, one row per byte with the left pixel highest.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];
/// The letters of the id of an element in a frame, drawn as [`DIGITS`] are.
const FRAME_LETTER: [u8; 5] = [0b111, 0b100, 0b110, 0b100, 0b100];
const ELEMENT_LETTER: [u8; 5] = [0b111, 0b100, 0b110, 0b100, 0b111];

/// An encoded image, PNG or JPEG, within [`MAX_IMAGE_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub mime: String,
    pub width: u32,
    pub height: u32,
    /// The encoded bytes in base64.
    pub data: String,
}

/// Draws a box and its number on viewport PNG `png` for each of `boxes`: an element id, `e<N>` or
/// `f<N>e<N>`, and its box in CSS pixels of a viewport `css_width` wide.
pub fn draw(
    png: &[u8],
    css_width: i64,
    boxes: &[(String, [i64; 4])],
) -> Result<Image, BrowserError> {
    let mut image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(unreadable)?
        .to_rgba8();
    let scale = f64::from(image.width()) / css_width.max(1) as f64;
    let device = |css: i64| (css as f64 * scale).round() as i64;
    for (index, (id, [x, y, width, height])) in boxes.iter().enumerate() {
        let color = PALETTE[index % PALETTE.len()];
        let (left, top) = (device(*x), device(*y));
        let (right, bottom) = (device(x + width), device(y + height));
        outline(&mut image, [left, top, right, bottom], color);
        label(&mut image, left, top, id.trim_start_matches('e'), color);
    }
    encode_within(image, MAX_IMAGE_BYTES)
}

/// PNG `png` as it is when within [`MAX_IMAGE_BYTES`], else re-encoded to fit.
pub(crate) fn fit(png: &[u8]) -> Result<Image, BrowserError> {
    if png.len() > MAX_IMAGE_BYTES {
        let image = image::load_from_memory_with_format(png, ImageFormat::Png)
            .map_err(unreadable)?
            .to_rgba8();
        return encode_within(image, MAX_IMAGE_BYTES);
    }
    let (width, height) = ImageReader::with_format(Cursor::new(png), ImageFormat::Png)
        .into_dimensions()
        .map_err(unreadable)?;
    Ok(encoded(PNG, width, height, png))
}

/// `image` as a PNG within `limit` bytes, else a JPEG, made smaller until it fits.
fn encode_within(mut image: RgbaImage, limit: usize) -> Result<Image, BrowserError> {
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(unreadable)?;
    if png.len() <= limit {
        return Ok(encoded(PNG, image.width(), image.height(), &png));
    }
    loop {
        let mut jpeg = Vec::new();
        DynamicImage::ImageRgba8(image.clone())
            .to_rgb8()
            .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY))
            .map_err(unreadable)?;
        if jpeg.len() <= limit {
            return Ok(encoded(JPEG, image.width(), image.height(), &jpeg));
        }
        let (width, height) = (
            image.width() * SHRINK_NUMERATOR / SHRINK_DENOMINATOR,
            image.height() * SHRINK_NUMERATOR / SHRINK_DENOMINATOR,
        );
        if width.min(height) < MIN_SIDE {
            return Err(BrowserError::Refused(format!(
                "the image does not fit in {limit} bytes"
            )));
        }
        image = imageops::resize(&image, width, height, FilterType::Triangle);
    }
}

fn encoded(mime: &str, width: u32, height: u32, bytes: &[u8]) -> Image {
    Image {
        mime: mime.to_owned(),
        width,
        height,
        data: STANDARD.encode(bytes),
    }
}

fn unreadable(error: image::ImageError) -> BrowserError {
    BrowserError::Refused(format!("could not draw the page image: {error}"))
}

/// Fills `[left, top, right, bottom)` of `image` with `color`, as far as it lies on the image.
fn fill(image: &mut RgbaImage, [left, top, right, bottom]: [i64; 4], color: Rgba<u8>) {
    let clamp = |value: i64, end: u32| value.clamp(0, i64::from(end)) as u32;
    for y in clamp(top, image.height())..clamp(bottom, image.height()) {
        for x in clamp(left, image.width())..clamp(right, image.width()) {
            image.put_pixel(x, y, color);
        }
    }
}

fn outline(image: &mut RgbaImage, [left, top, right, bottom]: [i64; 4], color: Rgba<u8>) {
    fill(image, [left, top, right, top + OUTLINE], color);
    fill(image, [left, bottom - OUTLINE, right, bottom], color);
    fill(image, [left, top, left + OUTLINE, bottom], color);
    fill(image, [right - OUTLINE, top, right, bottom], color);
}

/// Writes `name`, digits and the letters of a frame's element, in white on a tab of `color` just above the box at `left`, `top`, or inside
/// its top when the box touches the top of the image.
fn label(image: &mut RgbaImage, left: i64, top: i64, name: &str, color: Rgba<u8>) {
    let glyphs: Vec<_> = name.chars().filter_map(glyph).collect();
    let count = glyphs.len() as i64;
    let width = count * GLYPH_WIDTH * GLYPH_SCALE + (count - 1).max(0) * GLYPH_SCALE;
    let height = GLYPH_HEIGHT * GLYPH_SCALE;
    let outer = [width + 2 * LABEL_PADDING, height + 2 * LABEL_PADDING];
    let top = match top >= outer[1] {
        true => top - outer[1],
        false => top,
    };
    fill(image, [left, top, left + outer[0], top + outer[1]], color);
    for (place, glyph) in glyphs.into_iter().enumerate() {
        let origin_x = left + LABEL_PADDING + place as i64 * (GLYPH_WIDTH + 1) * GLYPH_SCALE;
        for (row, bits) in glyph.iter().enumerate() {
            for column in 0..GLYPH_WIDTH {
                if bits & (1 << (GLYPH_WIDTH - 1 - column)) != 0 {
                    let x = origin_x + column * GLYPH_SCALE;
                    let y = top + LABEL_PADDING + row as i64 * GLYPH_SCALE;
                    fill(image, [x, y, x + GLYPH_SCALE, y + GLYPH_SCALE], WHITE);
                }
            }
        }
    }
}

fn glyph(character: char) -> Option<[u8; 5]> {
    match character {
        'f' => Some(FRAME_LETTER),
        'e' => Some(ELEMENT_LETTER),
        digit => digit.to_digit(10).map(|digit| DIGITS[digit as usize]),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const GREY: Rgba<u8> = Rgba([200, 200, 200, 255]);
    const SMALL_LIMIT: usize = 64 * 1024;

    fn png(width: u32, height: u32, color: Rgba<u8>) -> Vec<u8> {
        let mut bytes = Vec::new();
        RgbaImage::from_pixel(width, height, color)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn decoded(image: &Image) -> RgbaImage {
        image::load_from_memory(&STANDARD.decode(&image.data).unwrap())
            .unwrap()
            .to_rgba8()
    }

    #[test]
    fn a_box_and_its_number_land_on_the_element() {
        let marked = draw(
            &png(200, 100, GREY),
            200,
            &[("e7".to_owned(), [40, 40, 60, 30])],
        )
        .unwrap();
        let pixels = decoded(&marked);

        assert_eq!(
            (marked.mime.as_str(), marked.width, marked.height),
            (PNG, 200, 100)
        );
        assert_eq!(*pixels.get_pixel(40, 55), PALETTE[0], "left edge");
        assert_eq!(*pixels.get_pixel(99, 55), PALETTE[0], "right edge");
        assert_eq!(*pixels.get_pixel(70, 55), GREY, "inside stays clear");
        let tab_top = 40 - (GLYPH_HEIGHT * GLYPH_SCALE + 2 * LABEL_PADDING) as u32;
        let tab_row = tab_top + LABEL_PADDING as u32;
        let digit_pixels = (40..60)
            .filter(|x| *pixels.get_pixel(*x, tab_row) == WHITE)
            .count();
        assert_eq!(
            *pixels.get_pixel(40, tab_top),
            PALETTE[0],
            "the tab above the box"
        );
        assert!(digit_pixels > 0, "the 7 starts with a full row");
    }

    /// The width of the tab tells how many characters it holds.
    #[test_case("e7", 1 ; "of_the_page")]
    #[test_case("f1e3", 4 ; "of_a_frame")]
    fn a_tab_names_the_element(id: &str, characters: i64) {
        let marked = draw(
            &png(200, 100, GREY),
            200,
            &[(id.to_owned(), [40, 40, 100, 30])],
        )
        .unwrap();
        let pixels = decoded(&marked);

        let tab_top = 40 - (GLYPH_HEIGHT * GLYPH_SCALE + 2 * LABEL_PADDING) as u32;
        let width = (40..200)
            .take_while(|x| *pixels.get_pixel(*x, tab_top) == PALETTE[0])
            .count() as i64;
        let glyphs = characters * (GLYPH_WIDTH + 1) * GLYPH_SCALE - GLYPH_SCALE;
        assert_eq!(width, glyphs + 2 * LABEL_PADDING);
    }

    #[test]
    fn boxes_follow_the_device_pixel_ratio() {
        let marked = draw(
            &png(200, 200, GREY),
            100,
            &[("e1".to_owned(), [10, 60, 20, 20])],
        )
        .unwrap();

        assert_eq!(*decoded(&marked).get_pixel(20, 140), PALETTE[0]);
        assert_eq!(*decoded(&marked).get_pixel(18, 140), GREY);
    }

    #[test]
    fn an_image_too_large_becomes_a_smaller_jpeg() {
        let mut seed = 7_u32;
        let noise = RgbaImage::from_fn(400, 300, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [red, green, blue, _] = seed.to_le_bytes();
            Rgba([red, green, blue, 255])
        });

        let fitted = encode_within(noise, SMALL_LIMIT).unwrap();

        assert_eq!(fitted.mime, JPEG);
        assert!(STANDARD.decode(&fitted.data).unwrap().len() <= SMALL_LIMIT);
        assert!(fitted.width < 400 && fitted.height < 300);
        assert_eq!(decoded(&fitted).dimensions(), (fitted.width, fitted.height));
    }

    #[test]
    fn a_small_png_passes_unchanged() {
        let original = png(30, 20, GREY);

        let fitted = fit(&original).unwrap();

        assert_eq!(
            (fitted.mime.as_str(), fitted.width, fitted.height),
            (PNG, 30, 20)
        );
        assert_eq!(STANDARD.decode(&fitted.data).unwrap(), original);
    }
}
