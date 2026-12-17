//! The screen around a pointer call's target: compared before the call is sent, to refuse one
//! whose target moved since its screenshot, and after it, to tell the agent what changed, and
//! cropped from the screenshot with a marker for the approval card.

use std::sync::Arc;

use caudra_config::computers::MAX_PREVIEW_PNG_BYTES;
use image::{Rgb, RgbImage};

use super::input::Point;
use super::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};
use super::shots::{self, Encoded, ShotError};

/// The screen around a target that must still look as its screenshot showed it.
pub const PATCH_WIDTH: u16 = 240;
pub const PATCH_HEIGHT: u16 = 108;
/// A change no wider and no taller than this, in desktop pixels, is a blinking caret, not a
/// change.
pub const CARET_WIDTH: u16 = 3;
pub const CARET_HEIGHT: u16 = 48;
/// The approval card shows twice the patch around each target.
const PREVIEW_SPAN: u16 = 2;
pub const PREVIEW_MAX_DIMENSION: u32 = 960;
const MARKER_RADIUS: f32 = 14.0;
const MARKER_HALF_WIDTH: f32 = 1.5;
const MARKER_OUTLINE: f32 = 1.0;
const MARKER_DOT: f32 = 2.5;
const MARKER: Rgb<u8> = Rgb([255, 32, 96]);
const OUTLINE: Rgb<u8> = Rgb([255, 255, 255]);
const RGB_BYTES: usize = 3;
const PIXEL_CENTRE: f32 = 0.5;

/// The patch of `geometry` centred on `point`, moved inside the screen at its edges.
pub fn patch_around(geometry: &Geometry, point: Point) -> Rect {
    around(geometry, point, PATCH_WIDTH, PATCH_HEIGHT)
}

fn around(geometry: &Geometry, (x, y): Point, width: u16, height: u16) -> Rect {
    let width = width.min(geometry.width);
    let height = height.min(geometry.height);
    let centred = |at: u16, span: u16, edge: u16| at.saturating_sub(span / 2).min(edge - span);
    Rect {
        x: centred(x, width, geometry.width),
        y: centred(y, height, geometry.height),
        width,
        height,
    }
}

/// Whether `after` looks different from `before` within `region`, or anywhere without one, by
/// more than a blinking caret. Screens of different sizes differ.
pub fn differs(before: &Frame, after: &Frame, region: Option<&Rect>) -> bool {
    let size = |frame: &Frame| (frame.geometry.width, frame.geometry.height);
    if size(before) != size(after) {
        return true;
    }
    if Arc::ptr_eq(&before.pixels, &after.pixels) {
        return false;
    }
    let whole = Rect {
        x: 0,
        y: 0,
        width: before.geometry.width,
        height: before.geometry.height,
    };
    let region = region.unwrap_or(&whole);
    let stride = usize::from(before.geometry.width) * BYTES_PER_PIXEL;
    let mut changed: Option<(u16, u16, u16, u16)> = None;
    for row in region.y..region.y.saturating_add(region.height) {
        let start = usize::from(row) * stride + usize::from(region.x) * BYTES_PER_PIXEL;
        let end = start + usize::from(region.width) * BYTES_PER_PIXEL;
        let (Some(was), Some(is)) = (before.pixels.get(start..end), after.pixels.get(start..end))
        else {
            return true;
        };
        if was == is {
            continue;
        }
        let pixels = was.as_chunks::<BYTES_PER_PIXEL>().0.iter();
        for (column, (was, is)) in pixels.zip(is.as_chunks::<BYTES_PER_PIXEL>().0).enumerate() {
            if was[..RGB_BYTES] == is[..RGB_BYTES] {
                continue;
            }
            let x = region.x + column as u16;
            let (left, top, right, bottom) = changed.unwrap_or((x, row, x, row));
            let bounds = (left.min(x), top, right.max(x), row.max(bottom));
            if bounds.2 - bounds.0 >= CARET_WIDTH || bounds.3 - bounds.1 >= CARET_HEIGHT {
                return true;
            }
            changed = Some(bounds);
        }
    }
    false
}

/// The screen of `frame` around `points` as a PNG for the approval card, with a marker on each.
pub fn preview(frame: &Frame, points: &[Point]) -> Result<Encoded, ShotError> {
    let span = |patch: u16| patch.saturating_mul(PREVIEW_SPAN);
    let region = points
        .iter()
        .map(|point| {
            around(
                &frame.geometry,
                *point,
                span(PATCH_WIDTH),
                span(PATCH_HEIGHT),
            )
        })
        .reduce(|one, other| union(&one, &other))
        .ok_or_else(|| ShotError::Encode("a preview needs a target".to_owned()))?;
    let mut image = shots::rgb(frame, &region)?;
    for (x, y) in points {
        mark(
            &mut image,
            f32::from(x - region.x) + PIXEL_CENTRE,
            f32::from(y - region.y) + PIXEL_CENTRE,
        );
    }
    shots::encode_image(&image, PREVIEW_MAX_DIMENSION, MAX_PREVIEW_PNG_BYTES)
}

fn union(one: &Rect, other: &Rect) -> Rect {
    let x = one.x.min(other.x);
    let y = one.y.min(other.y);
    let right = (one.x + one.width).max(other.x + other.width);
    let bottom = (one.y + one.height).max(other.y + other.height);
    Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    }
}

/// Draws a ring around (`x`, `y`) with a dot in its middle, outlined so it shows on any screen.
fn mark(image: &mut RgbImage, x: f32, y: f32) {
    let reach = MARKER_RADIUS + MARKER_HALF_WIDTH + MARKER_OUTLINE;
    let (width, height) = image.dimensions();
    let low = |at: f32| (at - reach).max(0.0) as u32;
    let high = |at: f32, edge: u32| ((at + reach).ceil() as u32).min(edge);
    for row in low(y)..high(y, height) {
        for column in low(x)..high(x, width) {
            let distance = (column as f32 + PIXEL_CENTRE - x).hypot(row as f32 + PIXEL_CENTRE - y);
            let from_ring = (distance - MARKER_RADIUS).abs();
            let colour = if from_ring <= MARKER_HALF_WIDTH || distance <= MARKER_DOT {
                MARKER
            } else if from_ring <= MARKER_HALF_WIDTH + MARKER_OUTLINE
                || distance <= MARKER_DOT + MARKER_OUTLINE
            {
                OUTLINE
            } else {
                continue;
            };
            image.put_pixel(column, row, colour);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use test_case::test_case;

    use super::{
        CARET_HEIGHT, CARET_WIDTH, PATCH_HEIGHT, PATCH_WIDTH, differs, patch_around, preview,
    };
    use crate::desktop::input::Point;
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};

    const WIDTH: u16 = 640;
    const HEIGHT: u16 = 400;
    const PNG_MAGIC: &[u8] = b"\x89PNG";
    const MIDDLE: Point = (320, 200);
    const CORNER: Point = (WIDTH - 1, HEIGHT - 1);
    const FAR: Point = (20, 20);

    fn geometry() -> Geometry {
        Geometry {
            width: WIDTH,
            height: HEIGHT,
            generation: 0,
            epoch: 1,
        }
    }

    fn blank() -> Frame {
        Frame {
            geometry: geometry(),
            pixels: Arc::new(vec![
                0;
                usize::from(WIDTH)
                    * usize::from(HEIGHT)
                    * BYTES_PER_PIXEL
            ]),
        }
    }

    /// `frame` with the `width` by `height` block at `at` painted white.
    fn painted(frame: &Frame, (x, y): Point, width: u16, height: u16) -> Frame {
        let mut pixels = frame.pixels.to_vec();
        for row in y..y + height {
            for column in x..x + width {
                let start =
                    (usize::from(row) * usize::from(WIDTH) + usize::from(column)) * BYTES_PER_PIXEL;
                pixels[start..start + 3].fill(u8::MAX);
            }
        }
        Frame {
            geometry: frame.geometry.clone(),
            pixels: Arc::new(pixels),
        }
    }

    #[test_case(MIDDLE, Rect { x: 200, y: 146, width: PATCH_WIDTH, height: PATCH_HEIGHT } ; "in_the_middle")]
    #[test_case((0, 0), Rect { x: 0, y: 0, width: PATCH_WIDTH, height: PATCH_HEIGHT } ; "at_the_top_left")]
    #[test_case(CORNER, Rect { x: WIDTH - PATCH_WIDTH, y: HEIGHT - PATCH_HEIGHT, width: PATCH_WIDTH, height: PATCH_HEIGHT } ; "at_the_bottom_right")]
    fn the_patch_stays_inside_the_screen(point: Point, expected: Rect) {
        assert_eq!(patch_around(&geometry(), point), expected);
    }

    #[test_case(MIDDLE, CARET_WIDTH, CARET_HEIGHT, false ; "a_blinking_caret")]
    #[test_case(MIDDLE, CARET_WIDTH + 1, 1, true ; "a_wider_change")]
    #[test_case(MIDDLE, 1, CARET_HEIGHT + 1, true ; "a_taller_change")]
    #[test_case(FAR, PATCH_WIDTH, PATCH_HEIGHT, false ; "a_change_outside_the_patch")]
    fn the_patch_differs_by_more_than_a_caret(at: Point, width: u16, height: u16, expected: bool) {
        let before = blank();
        let after = painted(&before, at, width, height);
        let patch = patch_around(&geometry(), MIDDLE);

        assert_eq!(differs(&before, &after, Some(&patch)), expected);
    }

    #[test]
    fn two_carets_far_apart_are_a_change() {
        let before = blank();
        let after = painted(&painted(&before, MIDDLE, 1, 1), FAR, 1, 1);

        assert!(differs(&before, &after, None));
    }

    #[test]
    fn the_unused_byte_never_counts() {
        let before = blank();
        let mut pixels = before.pixels.to_vec();
        pixels
            .iter_mut()
            .skip(3)
            .step_by(BYTES_PER_PIXEL)
            .for_each(|unused| *unused = 1);
        let after = Frame {
            geometry: geometry(),
            pixels: Arc::new(pixels),
        };

        assert!(!differs(&before, &after, None));
    }

    #[test]
    fn a_preview_of_a_drag_shows_both_ends() {
        let frame = blank();

        let one = preview(&frame, &[MIDDLE]).unwrap();
        let both = preview(&frame, &[FAR, CORNER]).unwrap();

        assert!(one.png.starts_with(PNG_MAGIC));
        assert_eq!(
            (one.width, one.height),
            (u32::from(PATCH_WIDTH) * 2, u32::from(PATCH_HEIGHT) * 2)
        );
        assert_eq!(
            (both.width, both.height),
            (u32::from(WIDTH), u32::from(HEIGHT))
        );
    }
}
