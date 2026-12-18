//! The screen around a pointer call's target: compared before the call is sent, to refuse one
//! whose target moved since its screenshot, and after it, to tell the agent what changed, and
//! cropped from the screenshot with a marker for the approval card.

use std::collections::HashSet;
use std::sync::Arc;

use caudra_config::computers::MAX_PREVIEW_PNG_BYTES;
use image::{Rgb, RgbImage};

use super::input::Point;
use super::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};
use super::shots::{self, Encoded, ShotError};

/// The widest change that counts as caret-sized: a block text cursor, which xfce4-terminal
/// draws 10 by 19 desktop pixels, with room for a larger font.
pub const CARET_MAX_WIDTH: u16 = 16;
/// The tallest change that counts as caret-sized.
pub const CARET_MAX_HEIGHT: u16 = 48;
/// The screen around a target that must still look as its screenshot showed it.
pub const PATCH_WIDTH: u16 = 240;
pub const PATCH_HEIGHT: u16 = 108;
/// A patch more than this share of which animates on its own is refused, as too busy to tell
/// whether its target is still there.
const MOST_ANIMATED_NUMERATOR: u64 = 1;
const MOST_ANIMATED_DENOMINATOR: u64 = 4;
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
const NO_TARGET: &str = "a preview needs a target";

/// The pixels around a call's targets that changed between two looks at the screen with
/// nothing sent in between, like a blinking caret, which comparisons around the targets skip.
#[derive(Debug, Clone, Default)]
pub struct Animated(HashSet<usize>);

impl Animated {
    /// Adds the pixels within `regions` that differ between `one` and `other`.
    pub fn add(&mut self, one: &Frame, other: &Frame, regions: &[Rect]) {
        if size(one) != size(other) {
            return;
        }
        for region in regions {
            each_change(one, other, region, |index| {
                self.0.insert(index);
                false
            });
        }
    }

    /// Adds the pixels `other` holds.
    pub fn merge(&mut self, other: &Animated) {
        self.0.extend(&other.0);
    }

    /// Whether more than a quarter of any of `regions` of a screen `width` pixels wide animates.
    pub fn exceeds(&self, width: u16, regions: &[Rect]) -> bool {
        regions.iter().any(|region| {
            let animated = (region.y..region.y.saturating_add(region.height))
                .flat_map(|row| {
                    let start = usize::from(row) * usize::from(width) + usize::from(region.x);
                    start..start + usize::from(region.width)
                })
                .filter(|index| self.0.contains(index))
                .count() as u64;
            animated * MOST_ANIMATED_DENOMINATOR > region.pixels() * MOST_ANIMATED_NUMERATOR
        })
    }
}

/// What the screen around a pointer call's targets must still look like as its input goes out.
#[derive(Debug, Clone)]
pub struct TargetCheck {
    /// The screenshot the call aims into.
    pub id: String,
    /// The screen that screenshot shows.
    pub reference: Frame,
    /// The patch around each target.
    pub regions: Vec<Rect>,
    pub animated: Animated,
}

impl TargetCheck {
    /// The screen the call's coordinates point into.
    pub fn aimed(&self) -> &Geometry {
        &self.reference.geometry
    }

    /// Whether `current` no longer looks as the screenshot showed it around a target.
    pub fn changed(&self, current: &Frame) -> bool {
        self.regions
            .iter()
            .any(|region| differs(&self.reference, current, Some(region), &self.animated))
    }
}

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

fn size(frame: &Frame) -> (u16, u16) {
    (frame.geometry.width, frame.geometry.height)
}

pub(crate) fn whole(frame: &Frame) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: frame.geometry.width,
        height: frame.geometry.height,
    }
}

/// How much of the screen changed between two looks, apart from what animates on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Nothing,
    /// Everything that changed fits in one box no larger than a text cursor, as a blinking caret
    /// or a ticked checkbox does, too small to tell an effect from the caret.
    CaretSized,
    Larger,
}

/// How much of `after` looks different from `before` in the pixels `animated` leaves out.
/// Screens of different sizes differ in full.
pub fn change(before: &Frame, after: &Frame, animated: &Animated) -> Change {
    if size(before) != size(after) {
        return Change::Larger;
    }
    if Arc::ptr_eq(&before.pixels, &after.pixels) {
        return Change::Nothing;
    }
    let width = usize::from(before.geometry.width);
    let mut changed: Option<(usize, usize, usize, usize)> = None;
    let larger = each_change(before, after, &whole(before), |index| {
        if animated.0.contains(&index) {
            return false;
        }
        let (x, y) = (index % width, index / width);
        let (left, top, right, bottom) = changed.unwrap_or((x, y, x, y));
        let bounds = (left.min(x), top.min(y), right.max(x), bottom.max(y));
        changed = Some(bounds);
        bounds.2 - bounds.0 >= usize::from(CARET_MAX_WIDTH)
            || bounds.3 - bounds.1 >= usize::from(CARET_MAX_HEIGHT)
    });
    match (larger, changed) {
        (true, _) => Change::Larger,
        (false, Some(_)) => Change::CaretSized,
        (false, None) => Change::Nothing,
    }
}

/// Whether `after` looks different from `before` within `region`, or anywhere without one, in
/// any pixel `animated` leaves out. Screens of different sizes differ.
pub fn differs(before: &Frame, after: &Frame, region: Option<&Rect>, animated: &Animated) -> bool {
    if size(before) != size(after) {
        return true;
    }
    if Arc::ptr_eq(&before.pixels, &after.pixels) {
        return false;
    }
    let whole = whole(before);
    each_change(before, after, region.unwrap_or(&whole), |index| {
        !animated.0.contains(&index)
    })
}

/// Whether more of a region than may animate differs between `before` and `after`, so that no
/// animation can explain the change.
pub fn mostly_changed(before: &Frame, after: &Frame, regions: &[Rect]) -> bool {
    if size(before) != size(after) {
        return true;
    }
    let mut changed = Animated::default();
    changed.add(before, after, regions);
    changed.exceeds(before.geometry.width, regions)
}

/// Calls `found` with the index of each pixel within `region` whose colour differs between
/// `before` and `after`, two screens of the same size, until it answers true. True when it did,
/// or when a row of `region` lies outside either screen.
fn each_change(
    before: &Frame,
    after: &Frame,
    region: &Rect,
    mut found: impl FnMut(usize) -> bool,
) -> bool {
    let width = usize::from(before.geometry.width);
    for row in region.y..region.y.saturating_add(region.height) {
        let first = usize::from(row) * width + usize::from(region.x);
        let start = first * BYTES_PER_PIXEL;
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
            if was[..RGB_BYTES] != is[..RGB_BYTES] && found(first + column) {
                return true;
            }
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
        .ok_or_else(|| ShotError::Encode(NO_TARGET.to_owned()))?;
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
        Animated, CARET_MAX_HEIGHT, CARET_MAX_WIDTH, Change, PATCH_HEIGHT, PATCH_WIDTH,
        TargetCheck, change, differs, patch_around, preview,
    };
    use crate::desktop::input::Point;
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};

    const WIDTH: u16 = 640;
    const HEIGHT: u16 = 400;
    const PNG_MAGIC: &[u8] = b"\x89PNG";
    const MIDDLE: Point = (320, 200);
    const CORNER: Point = (WIDTH - 1, HEIGHT - 1);
    const FAR: Point = (20, 20);
    const SHOT: &str = "shot";
    /// A block cursor beside the target.
    const CURSOR: Point = (330, 190);
    const CURSOR_WIDTH: u16 = 8;
    const CURSOR_HEIGHT: u16 = 16;
    const PROGRESS_STEP: u16 = 4;
    const PROGRESS_HEIGHT: u16 = 2;
    /// A dialog drawn over the target, the size of the button that was there.
    const DIALOG: Point = (280, 185);
    const DIALOG_WIDTH: u16 = 80;
    const DIALOG_HEIGHT: u16 = 30;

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

    fn caret(shown: bool) -> Frame {
        match shown {
            true => painted(&blank(), CURSOR, CURSOR_WIDTH, CURSOR_HEIGHT),
            false => blank(),
        }
    }

    fn progress() -> Frame {
        painted(&blank(), MIDDLE, PROGRESS_STEP, PROGRESS_HEIGHT)
    }

    fn dialog() -> Frame {
        painted(&blank(), DIALOG, DIALOG_WIDTH, DIALOG_HEIGHT)
    }

    /// A patch whose every other row repaints between two looks.
    fn busy(phase: u16) -> Frame {
        let patch = patch_around(&geometry(), MIDDLE);
        (patch.y..patch.y + patch.height)
            .filter(|row| (row + phase).is_multiple_of(2))
            .fold(blank(), |frame, row| {
                painted(&frame, (patch.x, row), patch.width, 1)
            })
    }

    #[test_case(MIDDLE, Rect { x: 200, y: 146, width: PATCH_WIDTH, height: PATCH_HEIGHT } ; "in_the_middle")]
    #[test_case((0, 0), Rect { x: 0, y: 0, width: PATCH_WIDTH, height: PATCH_HEIGHT } ; "at_the_top_left")]
    #[test_case(CORNER, Rect { x: WIDTH - PATCH_WIDTH, y: HEIGHT - PATCH_HEIGHT, width: PATCH_WIDTH, height: PATCH_HEIGHT } ; "at_the_bottom_right")]
    fn the_patch_stays_inside_the_screen(point: Point, expected: Rect) {
        assert_eq!(patch_around(&geometry(), point), expected);
    }

    #[test_case(MIDDLE, 1, 1, true ; "one_pixel")]
    #[test_case(MIDDLE, PROGRESS_STEP, PROGRESS_HEIGHT, true ; "a_thin_progress_bar_step")]
    #[test_case(FAR, PATCH_WIDTH, PATCH_HEIGHT, false ; "a_change_outside_the_patch")]
    fn the_patch_differs_in_any_pixel(at: Point, width: u16, height: u16, expected: bool) {
        let before = blank();
        let after = painted(&before, at, width, height);
        let patch = patch_around(&geometry(), MIDDLE);

        assert_eq!(
            differs(&before, &after, Some(&patch), &Animated::default()),
            expected
        );
    }

    /// The screenshot, the screen as a call is about to go out, and a second look a moment later
    /// with nothing sent: whether the patch around `MIDDLE` still counts as changed once what
    /// animated between the two looks is left out, and whether too much of it animated.
    #[test_case(caret(true), caret(false), caret(true), false, false ; "a_blinking_block_cursor")]
    #[test_case(blank(), progress(), progress(), true, false ; "a_progress_bar_that_moved_on")]
    #[test_case(blank(), dialog(), dialog(), true, false ; "a_dialog_the_size_of_the_button_it_replaced")]
    #[test_case(blank(), busy(1), busy(2), false, true ; "a_patch_that_mostly_animates")]
    fn what_animates_between_two_looks_is_left_out(
        shot: Frame,
        now: Frame,
        later: Frame,
        changed: bool,
        too_busy: bool,
    ) {
        let regions = vec![patch_around(&geometry(), MIDDLE)];
        let mut animated = Animated::default();
        animated.add(&now, &later, &regions);
        let check = TargetCheck {
            id: SHOT.to_owned(),
            reference: shot,
            regions: regions.clone(),
            animated: animated.clone(),
        };

        assert_eq!(check.changed(&later), changed);
        assert_eq!(animated.exceeds(WIDTH, &regions), too_busy);
    }

    #[test_case(&[] , Change::Nothing ; "nothing")]
    #[test_case(&[(MIDDLE, CARET_MAX_WIDTH, CARET_MAX_HEIGHT)], Change::CaretSized ; "a_block_as_large_as_a_caret")]
    #[test_case(&[(MIDDLE, CARET_MAX_WIDTH + 1, 1)], Change::Larger ; "a_line_wider_than_a_caret")]
    #[test_case(&[(MIDDLE, 1, CARET_MAX_HEIGHT + 1)], Change::Larger ; "a_line_taller_than_a_caret")]
    #[test_case(&[(MIDDLE, 1, 1), (FAR, 1, 1)], Change::Larger ; "two_specks_far_apart")]
    fn a_change_is_caret_sized_when_one_caret_covers_all_of_it(
        blocks: &[(Point, u16, u16)],
        expected: Change,
    ) {
        let before = blank();
        let after = blocks.iter().fold(blank(), |frame, (at, width, height)| {
            painted(&frame, *at, *width, *height)
        });

        assert_eq!(change(&before, &after, &Animated::default()), expected);
    }

    #[test]
    fn a_blinking_caret_learned_as_animated_leaves_nothing_changed() {
        let mut animated = Animated::default();
        animated.add(
            &caret(true),
            &caret(false),
            &[patch_around(&geometry(), MIDDLE)],
        );

        assert_eq!(
            change(&caret(false), &caret(true), &animated),
            Change::Nothing
        );
    }

    #[test]
    fn two_specks_far_apart_are_a_change() {
        let before = blank();
        let after = painted(&painted(&before, MIDDLE, 1, 1), FAR, 1, 1);

        assert!(differs(&before, &after, None, &Animated::default()));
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

        assert!(!differs(&before, &after, None, &Animated::default()));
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
