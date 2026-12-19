//! What the desktop viewer streams: the bands of the screen that changed since the frame sent
//! last, as JPEGs scaled for the viewer's link, and once the screen stands still, as PNGs.

use std::ops::Range;
use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::error::{ParameterError, ParameterErrorKind};
use image::imageops::{self, FilterType};
use image::{ExtendedColorType, ImageEncoder, ImageError, RgbImage};

use super::screen::{BYTES_PER_PIXEL, Frame, Rect};

const RGB_BYTES: usize = 3;
/// The rows of one band, the unit of the screen a viewer is sent again once it changed.
pub const BAND_ROWS: u16 = 64;

/// The whole of `frame`'s screen.
pub fn whole(frame: &Frame) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: frame.geometry.width,
        height: frame.geometry.height,
    }
}

/// Which bands of [`BAND_ROWS`] rows of `now` hold a pixel that differs from `before`, every one
/// when there is no `before` of the same size.
pub fn changed_bands(before: Option<&Frame>, now: &Frame) -> Vec<bool> {
    let (width, height) = (now.geometry.width, now.geometry.height);
    let count = usize::from(height.div_ceil(BAND_ROWS));
    let Some(before) =
        before.filter(|before| (before.geometry.width, before.geometry.height) == (width, height))
    else {
        return vec![true; count];
    };
    if Arc::ptr_eq(&before.pixels, &now.pixels) {
        return vec![false; count];
    }
    let band_bytes = usize::from(width) * BYTES_PER_PIXEL * usize::from(BAND_ROWS);
    before
        .pixels
        .chunks(band_bytes)
        .zip(now.pixels.chunks(band_bytes))
        .map(|(old, new)| old != new)
        .collect()
}

/// The rows of `frame`'s screen that `bands` covers, the whole width of each.
pub fn band_rect(frame: &Frame, bands: &Range<usize>) -> Rect {
    let row = |band: usize| {
        u16::try_from(band * usize::from(BAND_ROWS))
            .unwrap_or(u16::MAX)
            .min(frame.geometry.height)
    };
    let top = row(bands.start);
    Rect {
        x: 0,
        y: top,
        width: frame.geometry.width,
        height: row(bands.end) - top,
    }
}

/// The `pending` bands as at most `most` runs, each the bands from its first pending one to its
/// last. Past `most`, the last run takes in every pending band after it.
pub fn runs(pending: &[bool], most: usize) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (band, _) in pending.iter().enumerate().filter(|(_, pending)| **pending) {
        let full = runs.len() >= most;
        match runs.last_mut() {
            Some(run) if run.end == band || full => run.end = band + 1,
            _ => runs.push(band..band + 1),
        }
    }
    runs
}

/// How a rectangle of the screen is encoded for a viewer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Encoding {
    Jpeg {
        quality: u8,
        scale: f64,
    },
    /// Lossless, at the screen's own size, compressed for speed.
    Png,
}

/// `rect` of `frame` as `encoding` asks.
pub fn encode(frame: &Frame, rect: &Rect, encoding: Encoding) -> Result<Vec<u8>, ImageError> {
    let image = rgb(frame, rect)?;
    let mut encoded = Vec::new();
    match encoding {
        Encoding::Jpeg { quality, scale } => {
            let (width, height) = image.dimensions();
            let shrink = |edge: u32| ((f64::from(edge) * scale).round() as u32).clamp(1, edge);
            let image = match (shrink(width), shrink(height)) {
                (scaled_width, scaled_height)
                    if (scaled_width, scaled_height) != (width, height) =>
                {
                    imageops::resize(&image, scaled_width, scaled_height, FilterType::Triangle)
                }
                _ => image,
            };
            JpegEncoder::new_with_quality(&mut encoded, quality).encode_image(&image)?;
        }
        Encoding::Png => {
            PngEncoder::new_with_quality(&mut encoded, CompressionType::Fast, PngFilter::Adaptive)
                .write_image(
                    image.as_raw(),
                    image.width(),
                    image.height(),
                    ExtendedColorType::Rgb8,
                )?;
        }
    }
    Ok(encoded)
}

/// `rect` of `frame` as RGB pixels.
fn rgb(frame: &Frame, rect: &Rect) -> Result<RgbImage, ImageError> {
    let stride = usize::from(frame.geometry.width) * BYTES_PER_PIXEL;
    let row_bytes = usize::from(rect.width) * BYTES_PER_PIXEL;
    let mut rgb =
        Vec::with_capacity(usize::from(rect.width) * usize::from(rect.height) * RGB_BYTES);
    for y in usize::from(rect.y)..usize::from(rect.y) + usize::from(rect.height) {
        let start = y * stride + usize::from(rect.x) * BYTES_PER_PIXEL;
        let row = &frame.pixels[start..start + row_bytes];
        rgb.extend(
            row.as_chunks::<BYTES_PER_PIXEL>()
                .0
                .iter()
                .flat_map(|pixel| &pixel[..RGB_BYTES]),
        );
    }
    RgbImage::from_raw(u32::from(rect.width), u32::from(rect.height), rgb).ok_or_else(|| {
        ImageError::Parameter(ParameterError::from_kind(
            ParameterErrorKind::DimensionMismatch,
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use test_case::test_case;

    use super::{BAND_ROWS, Encoding, band_rect, changed_bands, encode, runs, whole};
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};

    const WIDTH: u16 = 8;
    /// Two whole bands and part of a third.
    const HEIGHT: u16 = BAND_ROWS * 2 + 6;
    const BANDS: usize = 3;
    const LAST_ROW: usize = HEIGHT as usize - 1;
    const QUALITY: u8 = 70;
    const HALF: f64 = 0.5;
    const JPEG_START: [u8; 2] = [0xFF, 0xD8];
    const PNG_START: [u8; 4] = [0x89, b'P', b'N', b'G'];

    fn frame(width: u16, changed: &[(usize, usize)]) -> Frame {
        let mut pixels = vec![0; usize::from(width) * usize::from(HEIGHT) * BYTES_PER_PIXEL];
        for (x, y) in changed {
            pixels[(y * usize::from(width) + x) * BYTES_PER_PIXEL] = u8::MAX;
        }
        Frame {
            geometry: Geometry {
                width,
                height: HEIGHT,
                generation: 0,
                epoch: 1,
            },
            pixels: Arc::new(pixels),
        }
    }

    #[test_case(&[(2, 1), (5, 3)], [true, false, false] ; "changes_in_one_band")]
    #[test_case(&[(7, LAST_ROW)], [false, false, true] ; "the_short_last_band")]
    #[test_case(&[(0, 0), (7, LAST_ROW)], [true, false, true] ; "bands_apart")]
    #[test_case(&[], [false; BANDS] ; "nothing_changed")]
    fn the_bands_that_changed(changed: &[(usize, usize)], expected: [bool; BANDS]) {
        assert_eq!(
            changed_bands(Some(&frame(WIDTH, &[])), &frame(WIDTH, changed)),
            expected
        );
    }

    #[test]
    fn a_first_frame_or_a_new_size_sends_every_band() {
        let now = frame(WIDTH, &[]);

        assert_eq!(changed_bands(None, &now), [true; BANDS]);
        assert_eq!(
            changed_bands(Some(&frame(WIDTH + 1, &[])), &now),
            [true; BANDS]
        );
    }

    #[test]
    fn the_same_pixels_change_no_band() {
        let now = frame(WIDTH, &[(1, 1)]);

        assert_eq!(changed_bands(Some(&now.clone()), &now), [false; BANDS]);
    }

    #[test_case(&[true, false, true], 2, &[(0, 1), (2, 3)] ; "runs_apart")]
    #[test_case(&[true, true, false], 2, &[(0, 2)] ; "neighbours_join")]
    #[test_case(&[true, false, true, false, true], 2, &[(0, 1), (2, 5)] ; "the_last_run_takes_the_rest")]
    #[test_case(&[false, false], 2, &[] ; "nothing_pending")]
    fn pending_bands_make_at_most_so_many_runs(
        pending: &[bool],
        most: usize,
        expected: &[(usize, usize)],
    ) {
        let made: Vec<_> = runs(pending, most)
            .into_iter()
            .map(|run| (run.start, run.end))
            .collect();
        assert_eq!(made, expected);
    }

    #[test]
    fn a_run_covers_its_bands_rows_clipped_to_the_screen() {
        let now = frame(WIDTH, &[]);

        assert_eq!(
            band_rect(&now, &(1..BANDS)),
            Rect {
                x: 0,
                y: BAND_ROWS,
                width: WIDTH,
                height: HEIGHT - BAND_ROWS
            }
        );
        assert_eq!(band_rect(&now, &(0..BANDS)), whole(&now));
    }

    #[test_case(Encoding::Jpeg { quality: QUALITY, scale: HALF }, &JPEG_START ; "a_jpeg")]
    #[test_case(Encoding::Png, &PNG_START ; "a_png")]
    fn a_rectangle_encodes_as_asked(encoding: Encoding, start: &[u8]) {
        let now = frame(WIDTH, &[(1, 1)]);

        let encoded = encode(&now, &whole(&now), encoding).unwrap();

        assert!(encoded.starts_with(start));
    }

    #[test]
    fn a_png_keeps_every_pixel_of_its_rectangle() {
        let now = frame(WIDTH, &[(1, 1)]);
        let rect = band_rect(&now, &(0..1));

        let png = encode(&now, &rect, Encoding::Png).unwrap();

        let decoded = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(
            decoded.dimensions(),
            (u32::from(WIDTH), u32::from(BAND_ROWS))
        );
        assert_eq!(decoded.get_pixel(1, 1).0, [u8::MAX, 0, 0]);
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 0, 0]);
    }
}
