//! The desktop's picture as the guest last drew it, kept in memory, with every rectangle the guest
//! sends checked against it before it lands.

use std::io::Cursor as Written;
use std::sync::Arc;

use image::{ImageFormat, RgbaImage};

use super::DesktopError;

/// The widest and tallest screen a desktop may have.
pub const MAX_DIMENSION: u16 = 8192;
/// The most pixels a desktop may have, a 4K screen's worth.
pub const MAX_PIXELS: usize = 3840 * 2160;
/// Red, green, blue and one unused byte.
pub const BYTES_PER_PIXEL: usize = 4;
/// The shortest side a desktop may be asked to take.
pub const MIN_REQUESTED_EDGE: u16 = 320;
/// The widest and tallest pointer image viewers are shown, the most browsers draw as a cursor.
pub const MAX_CURSOR_EDGE: u16 = 128;
const ALPHA: usize = 3;

/// The screen's size, how many times it changed in this session, and which session drew it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Geometry {
    pub width: u16,
    pub height: u16,
    pub generation: u64,
    /// Counts the connections to the desktop, so a reconnect at the same size is a new screen.
    pub epoch: u64,
}

impl Geometry {
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// The screen at one moment, its pixels in RGBX order.
#[derive(Debug, Clone)]
pub struct Frame {
    pub geometry: Geometry,
    pub pixels: Arc<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// The pointer's image as the guest gives it, which viewers show over the screen and screenshots
/// leave out, as a PNG with the pixel of it that points.
#[derive(Debug, PartialEq, Eq)]
pub struct Cursor {
    pub png: Vec<u8>,
    pub hotspot: (u16, u16),
    pub width: u16,
    pub height: u16,
}

impl Cursor {
    /// The guest's RGBA `image` of `rect`'s size, pointing at its `x` and `y`. None for an empty or
    /// hidden one, one larger than [`MAX_CURSOR_EDGE`] on an edge, or one that does not encode.
    pub fn from_rgba(rect: &Rect, image: Vec<u8>) -> Option<Self> {
        if rect.width > MAX_CURSOR_EDGE || rect.height > MAX_CURSOR_EDGE {
            return None;
        }
        let image = RgbaImage::from_raw(u32::from(rect.width), u32::from(rect.height), image)?;
        if image.pixels().all(|pixel| pixel[ALPHA] == 0) {
            return None;
        }
        let mut png = Written::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).ok()?;
        Some(Self {
            png: png.into_inner(),
            hotspot: (rect.x, rect.y),
            width: rect.width,
            height: rect.height,
        })
    }
}

/// The pixels are shared with the frames taken of them, and copied once on the next change.
pub struct Screen {
    geometry: Geometry,
    pixels: Arc<Vec<u8>>,
}

impl Screen {
    pub fn new(width: u16, height: u16, epoch: u64) -> Result<Self, DesktopError> {
        dimensions(width, height)?;
        Ok(Self {
            geometry: Geometry {
                width,
                height,
                generation: 0,
                epoch,
            },
            pixels: Arc::new(vec![0; pixel_bytes(width, height)]),
        })
    }

    /// Takes a new size, which starts a new geometry generation unless the size stayed. True when
    /// the size changed.
    pub fn resize(&mut self, width: u16, height: u16) -> Result<bool, DesktopError> {
        dimensions(width, height)?;
        if (width, height) == (self.geometry.width, self.geometry.height) {
            return Ok(false);
        }
        self.geometry = Geometry {
            width,
            height,
            generation: self.geometry.generation + 1,
            epoch: self.geometry.epoch,
        };
        self.pixels = Arc::new(vec![0; pixel_bytes(width, height)]);
        Ok(true)
    }

    /// Draws `pixels`, row after row of `rect`.
    pub fn paint(&mut self, rect: &Rect, pixels: &[u8]) -> Result<(), DesktopError> {
        self.inside(rect)?;
        let row = usize::from(rect.width) * BYTES_PER_PIXEL;
        if pixels.len() != row * usize::from(rect.height) {
            return Err(DesktopError::Malformed(format!(
                "a {}x{} rectangle came with {} bytes",
                rect.width,
                rect.height,
                pixels.len()
            )));
        }
        let width = self.geometry.width;
        let screen = Arc::make_mut(&mut self.pixels);
        for (line, source) in pixels.chunks_exact(row).enumerate() {
            let start = offset(width, rect.x, rect.y + line as u16);
            screen[start..start + row].copy_from_slice(source);
        }
        Ok(())
    }

    /// Copies the `to`-sized rectangle at `from` onto `to` in place, which may overlap it: rows
    /// moving down go bottom first, so none is overwritten before it moved.
    pub fn copy(&mut self, to: &Rect, from: &Rect) -> Result<(), DesktopError> {
        let source = Rect {
            width: to.width,
            height: to.height,
            ..from.clone()
        };
        self.inside(to)?;
        self.inside(&source)?;
        let row = usize::from(to.width) * BYTES_PER_PIXEL;
        let width = self.geometry.width;
        let screen = Arc::make_mut(&mut self.pixels);
        let mut move_row = |line: u16| {
            let start = offset(width, source.x, source.y + line);
            screen.copy_within(start..start + row, offset(width, to.x, to.y + line));
        };
        match to.y > source.y {
            true => (0..to.height).rev().for_each(&mut move_row),
            false => (0..to.height).for_each(&mut move_row),
        }
        Ok(())
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry.clone()
    }

    pub fn frame(&self) -> Frame {
        Frame {
            geometry: self.geometry(),
            pixels: Arc::clone(&self.pixels),
        }
    }

    fn inside(&self, rect: &Rect) -> Result<(), DesktopError> {
        let fits = |start: u16, length: u16, limit: u16| {
            length > 0 && u32::from(start) + u32::from(length) <= u32::from(limit)
        };
        match fits(rect.x, rect.width, self.geometry.width)
            && fits(rect.y, rect.height, self.geometry.height)
        {
            true => Ok(()),
            false => Err(DesktopError::Malformed(format!(
                "a {}x{} rectangle at ({}, {}) is empty or falls outside the {}x{} screen",
                rect.width, rect.height, rect.x, rect.y, self.geometry.width, self.geometry.height
            ))),
        }
    }
}

fn offset(width: u16, x: u16, y: u16) -> usize {
    (usize::from(y) * usize::from(width) + usize::from(x)) * BYTES_PER_PIXEL
}

fn dimensions(width: u16, height: u16) -> Result<(), DesktopError> {
    match (1..=MAX_DIMENSION).contains(&width)
        && (1..=MAX_DIMENSION).contains(&height)
        && usize::from(width) * usize::from(height) <= MAX_PIXELS
    {
        true => Ok(()),
        false => Err(DesktopError::Malformed(format!(
            "a {width}x{height} screen is past the {MAX_DIMENSION} pixels an edge and {MAX_PIXELS} \
             pixels in all a desktop may have"
        ))),
    }
}

/// Whether a desktop may be asked for a `width` by `height` screen: even sides, as a video
/// encoder needs, from [`MIN_REQUESTED_EDGE`] to [`MAX_DIMENSION`], and at most [`MAX_PIXELS`].
pub fn requestable(width: u16, height: u16) -> Result<(), DesktopError> {
    let edge =
        |side: u16| (MIN_REQUESTED_EDGE..=MAX_DIMENSION).contains(&side) && side.is_multiple_of(2);
    match edge(width) && edge(height) && usize::from(width) * usize::from(height) <= MAX_PIXELS {
        true => Ok(()),
        false => Err(DesktopError::Size(width, height)),
    }
}

fn pixel_bytes(width: u16, height: u16) -> usize {
    usize::from(width) * usize::from(height) * BYTES_PER_PIXEL
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{BYTES_PER_PIXEL, MAX_DIMENSION, Rect, Screen, requestable};
    use crate::desktop::DesktopError;

    const WIDTH: u16 = 4;
    const HEIGHT: u16 = 3;
    const EPOCH: u64 = 1;
    const RED: [u8; BYTES_PER_PIXEL] = [255, 0, 0, 0];

    fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn screen() -> Screen {
        Screen::new(WIDTH, HEIGHT, EPOCH).unwrap()
    }

    fn pixel(screen: &Screen, x: usize, y: usize) -> [u8; BYTES_PER_PIXEL] {
        let frame = screen.frame();
        let start = (y * usize::from(WIDTH) + x) * BYTES_PER_PIXEL;
        frame.pixels[start..start + BYTES_PER_PIXEL]
            .try_into()
            .unwrap()
    }

    /// Each pixel's first byte is its index on the screen.
    fn numbered() -> Screen {
        let mut screen = screen();
        let pixels: Vec<u8> = (0..WIDTH * HEIGHT)
            .flat_map(|index| [index as u8, 0, 0, 0])
            .collect();
        screen.paint(&rect(0, 0, WIDTH, HEIGHT), &pixels).unwrap();
        screen
    }

    fn firsts(screen: &Screen) -> Vec<u8> {
        screen
            .frame()
            .pixels
            .iter()
            .step_by(BYTES_PER_PIXEL)
            .copied()
            .collect()
    }

    #[test_case(0, HEIGHT ; "no_width")]
    #[test_case(WIDTH, 0 ; "no_height")]
    #[test_case(MAX_DIMENSION + 1, HEIGHT ; "wider_than_the_bound")]
    #[test_case(WIDTH, MAX_DIMENSION + 1 ; "taller_than_the_bound")]
    #[test_case(MAX_DIMENSION, MAX_DIMENSION ; "more_pixels_than_the_bound")]
    fn a_screen_out_of_bounds_is_refused(width: u16, height: u16) {
        assert!(matches!(
            Screen::new(width, height, EPOCH),
            Err(DesktopError::Malformed(_))
        ));
    }

    #[test_case(rect(3, 0, 2, 1), 8 ; "past_the_right_edge")]
    #[test_case(rect(0, 2, 1, 2), 8 ; "past_the_bottom")]
    #[test_case(rect(u16::MAX, 0, 2, 1), 8 ; "wrapping_around")]
    #[test_case(rect(0, 0, 2, 1), 7 ; "short_of_pixels")]
    #[test_case(rect(0, 0, 0, 1), 0 ; "no_width")]
    #[test_case(rect(0, 0, 1, 0), 0 ; "no_height")]
    fn a_rectangle_that_does_not_fit_is_refused(rect: Rect, bytes: usize) {
        let painted = screen().paint(&rect, &vec![0; bytes]);

        assert!(matches!(painted, Err(DesktopError::Malformed(_))));
    }

    #[test]
    fn a_copy_lands_where_it_was_sent() {
        let mut screen = screen();
        screen.paint(&rect(0, 0, 1, 1), &RED).unwrap();

        screen.copy(&rect(3, 1, 1, 1), &rect(0, 0, 1, 1)).unwrap();

        assert_eq!(pixel(&screen, 3, 1), RED);
    }

    #[test_case(rect(0, 1, 2, 2), rect(0, 0, 2, 2), &[0, 1, 2, 3, 0, 1, 6, 7, 4, 5, 10, 11] ; "down")]
    #[test_case(rect(0, 0, 2, 2), rect(0, 1, 2, 2), &[4, 5, 2, 3, 8, 9, 6, 7, 8, 9, 10, 11] ; "up")]
    #[test_case(rect(1, 0, 3, 1), rect(0, 0, 3, 1), &[0, 0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11] ; "right")]
    #[test_case(rect(0, 0, 3, 1), rect(1, 0, 3, 1), &[1, 2, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11] ; "left")]
    fn an_overlapping_copy_moves_every_row_whole(to: Rect, from: Rect, expected: &[u8]) {
        let mut screen = numbered();

        screen.copy(&to, &from).unwrap();

        assert_eq!(firsts(&screen), expected);
    }

    #[test_case(rect(0, 0, 2, 2), rect(3, 0, 2, 2) ; "from_outside_the_screen")]
    #[test_case(rect(0, 0, 0, 1), rect(1, 0, 0, 1) ; "an_empty_rectangle")]
    fn a_copy_that_does_not_fit_is_refused(to: Rect, from: Rect) {
        let copied = screen().copy(&to, &from);

        assert!(matches!(copied, Err(DesktopError::Malformed(_))));
    }

    #[test]
    fn a_frame_keeps_its_pixels_while_the_screen_changes() {
        let mut screen = screen();
        let before = screen.frame();

        screen.paint(&rect(0, 0, 1, 1), &RED).unwrap();

        assert_eq!(before.pixels[..BYTES_PER_PIXEL], [0; BYTES_PER_PIXEL]);
        assert_eq!(pixel(&screen, 0, 0), RED);
    }

    #[test_case(WIDTH, HEIGHT, 0 ; "the_same_size_keeps_the_generation")]
    #[test_case(WIDTH * 2, HEIGHT, 1 ; "a_new_size_starts_a_generation")]
    fn resizing_counts_geometry_changes(width: u16, height: u16, generation: u64) {
        let mut screen = screen();

        let changed = screen.resize(width, height).unwrap();

        assert_eq!(screen.geometry().generation, generation);
        assert_eq!(changed, generation > 0);
    }

    #[test_case(1280, 800, true ; "the_default")]
    #[test_case(3840, 2160, true ; "a_4k_screen")]
    #[test_case(320, 8192 / 4, true ; "the_narrowest")]
    #[test_case(1281, 800, false ; "an_odd_width")]
    #[test_case(1280, 801, false ; "an_odd_height")]
    #[test_case(318, 800, false ; "too_narrow")]
    #[test_case(8194, 320, false ; "past_the_widest")]
    #[test_case(4096, 2160, false ; "more_pixels_than_4k")]
    fn a_requested_size_is_bounded(width: u16, height: u16, allowed: bool) {
        let checked = requestable(width, height);

        assert_eq!(checked.is_ok(), allowed);
        assert!(
            checked.is_ok()
                || matches!(checked, Err(DesktopError::Size(w, h)) if (w, h) == (width, height))
        );
    }
}
