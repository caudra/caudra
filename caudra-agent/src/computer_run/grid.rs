//! How a step finds a point on a screen no element list covers: a picture of a region of the
//! screenshot split into nine numbered cells, the engine naming the cell that holds the target,
//! level after level, each cell the next level's region. Regions count in thousandths of the
//! screenshot, which the point leaves in its pixels.

use std::io::Cursor;

use caudra_browser::marks::{self, JPEG};
use caudra_decision::DecisionImage;
use image::imageops::{self, FilterType};
use image::{ImageFormat, RgbaImage};

use crate::engine_run::decision_image;

/// Levels a pointer target narrows through: a third of the screen's side, then a ninth, then a
/// twenty-seventh, under 50 px of a 1280 px screenshot.
pub(super) const LEVELS: usize = 3;
pub(super) const GRID_IMAGE: &str = "grid";
const SIDE_CELLS: u32 = 3;
const WHOLE: u32 = 1_000;
/// The shorter side a picture is enlarged to, so a small region's cells read as clearly as the
/// whole screen's.
const MIN_PICTURE_SIDE: u32 = 600;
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

    /// Cell `index` of nine, left to right, then top to bottom.
    pub(super) fn cell(self, index: usize) -> Self {
        let index = u32::try_from(index).unwrap_or_default();
        let (column, row) = (index % SIDE_CELLS, index / SIDE_CELLS);
        let across = |from: u32, to: u32, at: u32| from + (to - from) * at / SIDE_CELLS;
        Self {
            left: across(self.left, self.right, column),
            right: across(self.left, self.right, column + 1),
            top: across(self.top, self.bottom, row),
            bottom: across(self.top, self.bottom, row + 1),
        }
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

    /// Whether `point`, in the pixels of a `width` by `height` screenshot, lies in the region.
    #[cfg(test)]
    pub(super) fn holds(self, (px, py): (u32, u32), width: u32, height: u32) -> bool {
        let (x, y, w, h) = self.pixels(width, height);
        (x..x + w).contains(&px) && (y..y + h).contains(&py)
    }
}

/// Screenshot `png`'s `region`, enlarged when small, with its nine cells boxed and numbered 1 to
/// 9, as the image a grid level asks about.
pub(super) fn picture(png: &[u8], region: Region) -> Result<DecisionImage, String> {
    let screen = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|_| UNREADABLE.to_owned())?
        .to_rgba8();
    if screen.width() == 0 || screen.height() == 0 {
        return Err(UNREADABLE.to_owned());
    }
    let (x, y, width, height) = region.pixels(screen.width(), screen.height());
    let mut part: RgbaImage = imageops::crop_imm(&screen, x, y, width, height).to_image();
    let shorter = width.min(height);
    if shorter < MIN_PICTURE_SIDE {
        let scale = MIN_PICTURE_SIDE.div_ceil(shorter);
        part = imageops::resize(&part, width * scale, height * scale, FilterType::Triangle);
    }
    let (width, height) = (part.width(), part.height());
    let mut encoded = Vec::new();
    part.write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
        .map_err(|_| UNREADABLE.to_owned())?;
    let boxes: Vec<(String, [i64; 4])> = (0..SIDE_CELLS * SIDE_CELLS)
        .map(|index| {
            let (column, row) = (index % SIDE_CELLS, index / SIDE_CELLS);
            let (left, top) = (width * column / SIDE_CELLS, height * row / SIDE_CELLS);
            let (right, bottom) = (
                width * (column + 1) / SIDE_CELLS,
                height * (row + 1) / SIDE_CELLS,
            );
            (
                format!("{ELEMENT_PREFIX}{}", index + 1),
                [left, top, right - left, bottom - top].map(i64::from),
            )
        })
        .collect();
    let drawn =
        marks::draw(&encoded, i64::from(width), &boxes).map_err(|error| error.to_string())?;
    decision_image(GRID_IMAGE, drawn.mime == JPEG, &drawn.data).ok_or_else(|| UNREADABLE.to_owned())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::computer_run::tests::screen_png;

    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 800;

    #[test_case(&[0], (212, 132) ; "the_top_left_cell")]
    #[test_case(&[4], (638, 399) ; "the_middle_cell")]
    #[test_case(&[8, 8, 8], (1255, 784) ; "the_bottom_right_corner")]
    #[test_case(&[2, 6, 4], (922, 221) ; "three_levels_down")]
    fn cells_narrow_to_a_point_on_the_screenshot(cells: &[usize], point: (u32, u32)) {
        let region = cells
            .iter()
            .fold(Region::SCREEN, |region, index| region.cell(*index));

        assert_eq!(region.center(WIDTH, HEIGHT), point);
    }

    #[test]
    fn the_last_level_lands_within_fifty_pixels() {
        let region = (0..LEVELS).fold(Region::SCREEN, |region, _| region.cell(4));

        let (x, y, width, height) = region.pixels(WIDTH, HEIGHT);

        assert!(width < 50 && height < 50, "{x},{y} {width}x{height}");
    }

    #[test]
    fn a_small_region_is_enlarged_into_a_picture() {
        let region = (0..LEVELS).fold(Region::SCREEN, |region, _| region.cell(0));

        let picture = picture(&screen_png(WIDTH, HEIGHT), region).unwrap();

        let decoded = image::load_from_memory(&picture.bytes).unwrap();
        assert!(decoded.width().min(decoded.height()) >= MIN_PICTURE_SIDE);
        assert_eq!(picture.id, GRID_IMAGE);
    }
}
