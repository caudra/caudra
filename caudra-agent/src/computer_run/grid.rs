//! How a step finds a point on a screen no element list covers: a picture of a region of the
//! screenshot split into nine numbered cells, the engine weighing which cells hold the target,
//! level after level. The smallest block of adjacent cells the engine is sure of together becomes
//! the next level's region, so a target that straddles cells is still followed, until the block is
//! small enough to click where the engine's weight centers. Regions count in thousandths of the
//! screenshot, which the point leaves in its pixels.

use std::io::Cursor;

use caudra_browser::marks::{self, JPEG};
use caudra_decision::DecisionImage;
use image::imageops::{self, FilterType};
use image::{ImageFormat, RgbaImage};

use super::ask::CELLS;
use crate::engine_run::{ACT_CONFIDENCE, decision_image};

/// The most levels a pointer target narrows through. A single cell a level reaches a third of the
/// screen's side, then a ninth, then a twenty-seventh, under 50 px of a 1280 px screenshot.
pub(super) const MAX_LEVELS: usize = 5;
pub(super) const GRID_IMAGE: &str = "grid";
const SIDE_CELLS: u32 = 3;
/// The most cells a block the engine is sure of may join, such as a two by two square, so each
/// level narrows the region.
const MAX_BLOCK_CELLS: usize = 4;
/// A block no wider or taller than this, in screenshot pixels, is clicked rather than narrowed.
const CLICK_SIDE_PX: u32 = 48;
const WHOLE: u32 = 1_000;
/// The shorter side a picture is enlarged toward, so a small region's cells read as clearly as
/// the whole screen's.
const MIN_PICTURE_SIDE: u32 = 600;
/// The most a picture is enlarged, past which it shows the engine blur rather than detail.
const MAX_UPSCALE: u32 = 4;
/// What a picture keeps of the brightness around its region, which it shows for context only.
const DIMMED_PERCENT: u16 = 40;
const PERCENT: u16 = 100;
const ELEMENT_PREFIX: &str = "e";
const UNREADABLE: &str = "the screenshot could not be read to narrow down a point";

/// A part of the screenshot, in thousandths of its width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Region {
    pub(super) const SCREEN: Self = Self {
        left: 0,
        top: 0,
        right: WHOLE,
        bottom: WHOLE,
    };

    /// Cell `index` of nine, left to right, then top to bottom, `None` past the ninth.
    pub(super) fn cell(self, index: usize) -> Option<Self> {
        let index = u32::try_from(index)
            .ok()
            .filter(|index| *index < SIDE_CELLS * SIDE_CELLS)?;
        let (column, row) = (index % SIDE_CELLS, index / SIDE_CELLS);
        let across = |from: u32, to: u32, at: u32| from + (to - from) * at / SIDE_CELLS;
        Some(Self {
            left: across(self.left, self.right, column),
            right: across(self.left, self.right, column + 1),
            top: across(self.top, self.bottom, row),
            bottom: across(self.top, self.bottom, row + 1),
        })
    }

    /// The part `cells` cover together, `None` for no cells or one past the ninth.
    pub(super) fn block(self, cells: &[usize]) -> Option<Self> {
        let mut covered: Option<Self> = None;
        for index in cells {
            let cell = self.cell(*index)?;
            covered = Some(match covered {
                None => cell,
                Some(so_far) => Self {
                    left: so_far.left.min(cell.left),
                    top: so_far.top.min(cell.top),
                    right: so_far.right.max(cell.right),
                    bottom: so_far.bottom.max(cell.bottom),
                },
            });
        }
        covered
    }

    /// Whether a click anywhere in the region lands close enough to its target on a `width` by
    /// `height` screenshot that no further level is needed.
    pub(super) fn clickable(self, width: u32, height: u32) -> bool {
        let (_, _, w, h) = self.pixels(width, height);
        w <= CLICK_SIDE_PX && h <= CLICK_SIDE_PX
    }

    /// The point a click lands on in `block`, a part of this region, in the pixels of a `width`
    /// by `height` screenshot: where `weights` over this region's cells center, when that lies in
    /// `block`, else `block`'s center.
    pub(super) fn aim(
        self,
        weights: &[f64; CELLS],
        block: Self,
        width: u32,
        height: u32,
    ) -> (u32, u32) {
        let total: f64 = weights.iter().sum();
        let (mut x, mut y) = (0.0, 0.0);
        for (index, weight) in weights.iter().enumerate() {
            if let Some(cell) = self.cell(index) {
                x += weight * f64::from(cell.left + cell.right) / 2.0;
                y += weight * f64::from(cell.top + cell.bottom) / 2.0;
            }
        }
        let (x, y) = (x / total, y / total);
        let inside = |at: f64, from: u32, to: u32| f64::from(from) <= at && at < f64::from(to);
        if total > 0.0 && inside(x, block.left, block.right) && inside(y, block.top, block.bottom) {
            let pixel = |at: f64, side: u32| {
                ((at * f64::from(side) / f64::from(WHOLE)) as u32).min(side.saturating_sub(1))
            };
            return (pixel(x, width), pixel(y, height));
        }
        block.center(width, height)
    }

    /// The region's center in the pixels of a `width` by `height` screenshot.
    pub(super) fn center(self, width: u32, height: u32) -> (u32, u32) {
        let at = |thousandths: u32, side: u32| {
            let pixel = u64::from(thousandths) * u64::from(side) / u64::from(WHOLE);
            u32::try_from(pixel)
                .unwrap_or_default()
                .min(side.saturating_sub(1))
        };
        (
            at((self.left + self.right) / 2, width),
            at((self.top + self.bottom) / 2, height),
        )
    }

    /// The region with half its width and height added on each side, within the screenshot.
    fn widened(self) -> Self {
        let (half_width, half_height) =
            ((self.right - self.left) / 2, (self.bottom - self.top) / 2);
        Self {
            left: self.left.saturating_sub(half_width),
            top: self.top.saturating_sub(half_height),
            right: (self.right + half_width).min(WHOLE),
            bottom: (self.bottom + half_height).min(WHOLE),
        }
    }

    /// `x`, `y`, width and height in the pixels of a `width` by `height` screenshot, at least one
    /// pixel each way.
    fn pixels(self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let at = |thousandths: u32, side: u32| {
            u32::try_from(u64::from(thousandths) * u64::from(side) / u64::from(WHOLE))
                .unwrap_or_default()
        };
        let (x, y) = (
            at(self.left, width).min(width - 1),
            at(self.top, height).min(height - 1),
        );
        let w = at(self.right, width).saturating_sub(x).clamp(1, width - x);
        let h = at(self.bottom, height)
            .saturating_sub(y)
            .clamp(1, height - y);
        (x, y, w, h)
    }

    /// Whether the region holds part of the box `[x, y, width, height]`, in the pixels of a
    /// `width` by `height` screenshot.
    #[cfg(test)]
    pub(super) fn overlaps(self, [bx, by, bw, bh]: [u32; 4], width: u32, height: u32) -> bool {
        let (x, y, w, h) = self.pixels(width, height);
        x < bx + bw && bx < x + w && y < by + bh && by < y + h
    }
}

/// The smallest block of adjacent cells, a rectangle of at most [`MAX_BLOCK_CELLS`], whose
/// `weights` together reach the act threshold, the heavier of two the same size first. `None` when
/// no block does.
pub(super) fn sure_block(weights: &[f64; CELLS]) -> Option<Vec<usize>> {
    let side = SIDE_CELLS as usize;
    let mut best: Option<(Vec<usize>, f64)> = None;
    for top in 0..side {
        for bottom in top..side {
            for left in 0..side {
                for right in left..side {
                    let cells: Vec<usize> = (top..=bottom)
                        .flat_map(|row| (left..=right).map(move |column| row * side + column))
                        .collect();
                    let weight: f64 = cells.iter().map(|index| weights[*index]).sum();
                    let smaller_or_heavier = best.as_ref().is_none_or(|(kept, held)| {
                        cells.len() < kept.len() || (cells.len() == kept.len() && weight > *held)
                    });
                    if cells.len() <= MAX_BLOCK_CELLS
                        && weight >= ACT_CONFIDENCE
                        && smaller_or_heavier
                    {
                        best = Some((cells, weight));
                    }
                }
            }
        }
    }
    best.map(|(cells, _)| cells)
}

/// How a level's note names the block it narrowed to, such as `boxes 4 and 5 of level 2`.
pub(super) fn named(level: usize, cells: &[usize]) -> String {
    let numbers: Vec<String> = cells.iter().map(|index| (index + 1).to_string()).collect();
    match numbers.split_last() {
        Some((last, [])) => format!("box {last} of level {level}"),
        Some((last, rest)) => format!("boxes {} and {last} of level {level}", rest.join(", ")),
        None => String::new(),
    }
}

/// Screenshot `png`'s `region` with its nine cells boxed and numbered 1 to 9, as the image a grid
/// level asks about. A region smaller than the screen shows with as much again around it, dimmed,
/// and is enlarged at most [`MAX_UPSCALE`] times.
pub(super) fn picture(png: &[u8], region: Region) -> Result<DecisionImage, String> {
    let screen = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|_| UNREADABLE.to_owned())?
        .to_rgba8();
    let (screen_width, screen_height) = (screen.width(), screen.height());
    if screen_width == 0 || screen_height == 0 {
        return Err(UNREADABLE.to_owned());
    }
    let context = match region == Region::SCREEN {
        true => region,
        false => region.widened(),
    };
    let (x, y, width, height) = context.pixels(screen_width, screen_height);
    let (inner_x, inner_y, inner_width, inner_height) = region.pixels(screen_width, screen_height);
    let (inner_x, inner_y) = (inner_x.saturating_sub(x), inner_y.saturating_sub(y));
    let mut part: RgbaImage = imageops::crop_imm(&screen, x, y, width, height).to_image();
    for (px, py, pixel) in part.enumerate_pixels_mut() {
        let inside = (inner_x..inner_x + inner_width).contains(&px)
            && (inner_y..inner_y + inner_height).contains(&py);
        if !inside {
            for channel in &mut pixel.0[..3] {
                *channel =
                    u8::try_from(u16::from(*channel) * DIMMED_PERCENT / PERCENT).unwrap_or(u8::MAX);
            }
        }
    }
    let scale = MIN_PICTURE_SIDE
        .div_ceil(width.min(height))
        .clamp(1, MAX_UPSCALE);
    if scale > 1 {
        part = imageops::resize(&part, width * scale, height * scale, FilterType::Triangle);
    }
    let mut encoded = Vec::new();
    part.write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
        .map_err(|_| UNREADABLE.to_owned())?;
    let [left, top, across, down] =
        [inner_x, inner_y, inner_width, inner_height].map(|side| side * scale);
    let boxes: Vec<(String, [i64; 4])> = (0..SIDE_CELLS * SIDE_CELLS)
        .map(|index| {
            let (column, row) = (index % SIDE_CELLS, index / SIDE_CELLS);
            let (from_x, from_y) = (across * column / SIDE_CELLS, down * row / SIDE_CELLS);
            let (to_x, to_y) = (
                across * (column + 1) / SIDE_CELLS,
                down * (row + 1) / SIDE_CELLS,
            );
            (
                format!("{ELEMENT_PREFIX}{}", index + 1),
                [left + from_x, top + from_y, to_x - from_x, to_y - from_y].map(i64::from),
            )
        })
        .collect();
    let drawn = marks::draw(&encoded, i64::from(part.width()), &boxes)
        .map_err(|error| error.to_string())?;
    decision_image(GRID_IMAGE, drawn.mime == JPEG, &drawn.data).ok_or_else(|| UNREADABLE.to_owned())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        CLICK_SIDE_PX, GRID_IMAGE, MAX_UPSCALE, MIN_PICTURE_SIDE, Region, named, picture,
        sure_block,
    };
    use crate::computer_run::ask::CELLS;
    use crate::computer_run::tests::screen_png;

    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 800;
    const TOP_LEFT: usize = 0;
    const MIDDLE_LEFT: usize = 3;
    const CENTER: usize = 4;
    const PAST_THE_LAST: usize = 9;
    const SINGLE_CELL_LEVELS: usize = 3;
    const SURE: f64 = 0.9;
    const SPLIT: f64 = 0.4;
    const SCATTERED: f64 = 0.1;

    fn narrowed(cells: &[usize]) -> Region {
        cells
            .iter()
            .fold(Region::SCREEN, |region, index| region.cell(*index).unwrap())
    }

    fn weighted(picks: &[(usize, f64)]) -> [f64; CELLS] {
        let mut weights = [0.0; CELLS];
        for (index, weight) in picks {
            weights[*index] = *weight;
        }
        weights
    }

    #[test_case(&[0], (212, 132) ; "the_top_left_cell")]
    #[test_case(&[4], (638, 399) ; "the_middle_cell")]
    #[test_case(&[8, 8, 8], (1255, 784) ; "the_bottom_right_corner")]
    #[test_case(&[2, 6, 4], (922, 221) ; "three_levels_down")]
    fn cells_narrow_to_a_point_on_the_screenshot(cells: &[usize], point: (u32, u32)) {
        let region = narrowed(cells);

        assert_eq!(region.center(WIDTH, HEIGHT), point);
    }

    #[test]
    fn three_single_cells_down_a_block_is_small_enough_to_click() {
        let two = narrowed(&[CENTER; SINGLE_CELL_LEVELS - 1]);
        let three = narrowed(&[CENTER; SINGLE_CELL_LEVELS]);

        assert!(!two.clickable(WIDTH, HEIGHT));
        assert!(
            three.clickable(WIDTH, HEIGHT),
            "{three:?} past {CLICK_SIDE_PX} px"
        );
    }

    #[test]
    fn a_cell_past_the_ninth_is_none() {
        assert_eq!(Region::SCREEN.cell(PAST_THE_LAST), None);
        assert_eq!(Region::SCREEN.block(&[CENTER, PAST_THE_LAST]), None);
    }

    #[test_case(&[(CENTER, SURE)], Some(vec![CENTER]) ; "one_sure_cell")]
    #[test_case(&[(TOP_LEFT, SPLIT), (MIDDLE_LEFT, SPLIT)], Some(vec![TOP_LEFT, MIDDLE_LEFT]) ; "two_cells_one_target_straddles")]
    #[test_case(&[(0, SPLIT), (8, SPLIT)], None ; "two_cells_apart")]
    #[test_case(&[(0, SCATTERED), (1, SCATTERED), (2, SCATTERED), (4, SCATTERED), (6, SCATTERED), (8, SCATTERED)], None ; "weight_spread_wide")]
    fn a_level_narrows_to_the_smallest_sure_block(
        picks: &[(usize, f64)],
        block: Option<Vec<usize>>,
    ) {
        assert_eq!(sure_block(&weighted(picks)), block);
    }

    #[test]
    fn a_target_that_straddles_two_cells_is_clicked_between_them() {
        let weights = weighted(&[(TOP_LEFT, SPLIT), (MIDDLE_LEFT, SPLIT)]);
        let block = Region::SCREEN.block(&[TOP_LEFT, MIDDLE_LEFT]).unwrap();

        let (x, y) = Region::SCREEN.aim(&weights, block, WIDTH, HEIGHT);

        assert_eq!((x, y), (213, 266));
    }

    #[test]
    fn weight_that_centers_outside_the_block_clicks_its_center() {
        let weights = weighted(&[(TOP_LEFT, SURE), (PAST_THE_LAST - 1, SURE)]);
        let block = Region::SCREEN.block(&[TOP_LEFT]).unwrap();

        let point = Region::SCREEN.aim(&weights, block, WIDTH, HEIGHT);

        assert_eq!(point, block.center(WIDTH, HEIGHT));
    }

    #[test_case(1, &[CENTER], "box 5 of level 1" ; "one_box")]
    #[test_case(2, &[3, 4], "boxes 4 and 5 of level 2" ; "two_boxes")]
    #[test_case(2, &[0, 1, 3, 4], "boxes 1, 2, 4 and 5 of level 2" ; "four_boxes")]
    fn a_note_names_the_boxes_a_level_narrowed_to(level: usize, cells: &[usize], note: &str) {
        assert_eq!(named(level, cells), note);
    }

    #[test]
    fn a_small_region_is_shown_with_its_surroundings_and_enlarged_at_most_four_times() {
        let region = narrowed(&[TOP_LEFT; SINGLE_CELL_LEVELS]);
        let (_, _, width, height) = region.widened().pixels(WIDTH, HEIGHT);

        let picture = picture(&screen_png(WIDTH, HEIGHT), region).unwrap();

        let decoded = image::load_from_memory(&picture.bytes).unwrap();
        assert!(decoded.width() <= width * MAX_UPSCALE);
        assert!(decoded.height() <= height * MAX_UPSCALE);
        assert!(decoded.width() > width);
        assert_eq!(picture.id, GRID_IMAGE);
    }

    #[test]
    fn the_whole_screen_is_shown_as_it_is() {
        let picture = picture(&screen_png(WIDTH, HEIGHT), Region::SCREEN).unwrap();

        let decoded = image::load_from_memory(&picture.bytes).unwrap();
        assert!(decoded.width().min(decoded.height()) >= MIN_PICTURE_SIDE);
        assert_eq!((decoded.width(), decoded.height()), (WIDTH, HEIGHT));
    }
}
