//! What the desktop viewer streams: the part of the screen that changed since the frame sent
//! last, as a JPEG scaled for the viewer's link.

use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use image::error::{ParameterError, ParameterErrorKind};
use image::imageops::{self, FilterType};
use image::{ImageError, RgbImage};

use super::screen::{BYTES_PER_PIXEL, Frame, Rect};

const RGB_BYTES: usize = 3;

/// The whole of `frame`'s screen.
pub fn whole(frame: &Frame) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: frame.geometry.width,
        height: frame.geometry.height,
    }
}

/// The smallest rectangle holding every pixel of `now` that differs from `before`, the whole
/// screen when there is no `before` of the same size. None when nothing changed.
pub fn damage(before: Option<&Frame>, now: &Frame) -> Option<Rect> {
    let Some(before) = before.filter(|before| {
        (before.geometry.width, before.geometry.height) == (now.geometry.width, now.geometry.height)
    }) else {
        return Some(whole(now));
    };
    if Arc::ptr_eq(&before.pixels, &now.pixels) {
        return None;
    }
    let stride = usize::from(now.geometry.width) * BYTES_PER_PIXEL;
    let mut bounds: Option<(usize, usize, usize, usize)> = None;
    let rows = before
        .pixels
        .chunks_exact(stride)
        .zip(now.pixels.chunks_exact(stride));
    for (y, (old, new)) in rows.enumerate() {
        if old == new {
            continue;
        }
        let pixels = || {
            old.as_chunks::<BYTES_PER_PIXEL>()
                .0
                .iter()
                .zip(new.as_chunks::<BYTES_PER_PIXEL>().0)
        };
        let (Some(first), Some(last)) = (
            pixels().position(|(old, new)| old != new),
            pixels().rposition(|(old, new)| old != new),
        ) else {
            continue;
        };
        bounds = Some(match bounds {
            Some((left, top, right, _)) => (left.min(first), top, right.max(last), y),
            None => (first, y, last, y),
        });
    }
    let (left, top, right, bottom) = bounds?;
    let edge = |at: usize| u16::try_from(at).unwrap_or(u16::MAX);
    Some(Rect {
        x: edge(left),
        y: edge(top),
        width: edge(right - left + 1),
        height: edge(bottom - top + 1),
    })
}

/// `rect` of `frame`, scaled by `scale`, as a JPEG of `quality`.
pub fn encode(frame: &Frame, rect: &Rect, scale: f64, quality: u8) -> Result<Vec<u8>, ImageError> {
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
    let (width, height) = (u32::from(rect.width), u32::from(rect.height));
    let image = RgbImage::from_raw(width, height, rgb).ok_or_else(|| {
        ImageError::Parameter(ParameterError::from_kind(
            ParameterErrorKind::DimensionMismatch,
        ))
    })?;
    let shrink = |edge: u32| ((f64::from(edge) * scale).round() as u32).clamp(1, edge);
    let image = match (shrink(width), shrink(height)) {
        (scaled_width, scaled_height) if (scaled_width, scaled_height) != (width, height) => {
            imageops::resize(&image, scaled_width, scaled_height, FilterType::Triangle)
        }
        _ => image,
    };
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&image)?;
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use test_case::test_case;

    use super::{damage, encode, whole};
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};

    const WIDTH: u16 = 8;
    const HEIGHT: u16 = 6;
    const QUALITY: u8 = 70;
    const HALF: f64 = 0.5;
    const JPEG_START: [u8; 2] = [0xFF, 0xD8];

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

    #[test_case(&[(2, 1), (5, 3)], Some(Rect { x: 2, y: 1, width: 4, height: 3 }) ; "the box around every change")]
    #[test_case(&[(7, 5)], Some(Rect { x: 7, y: 5, width: 1, height: 1 }) ; "one corner pixel")]
    #[test_case(&[], None ; "nothing changed")]
    fn damage_bounds_the_changed_pixels(changed: &[(usize, usize)], expected: Option<Rect>) {
        assert_eq!(
            damage(Some(&frame(WIDTH, &[])), &frame(WIDTH, changed)),
            expected
        );
    }

    #[test]
    fn a_first_frame_or_a_new_size_sends_the_whole_screen() {
        let now = frame(WIDTH, &[]);

        assert_eq!(damage(None, &now), Some(whole(&now)));
        assert_eq!(
            damage(Some(&frame(WIDTH + 1, &[])), &now),
            Some(whole(&now))
        );
    }

    #[test]
    fn the_same_pixels_are_no_damage() {
        let now = frame(WIDTH, &[(1, 1)]);

        assert_eq!(damage(Some(&now.clone()), &now), None);
    }

    #[test]
    fn a_rectangle_encodes_as_a_jpeg() {
        let now = frame(WIDTH, &[(1, 1)]);

        let jpeg = encode(&now, &whole(&now), HALF, QUALITY).unwrap();

        assert!(jpeg.starts_with(&JPEG_START));
    }
}
