//! The desktop's picture as the guest last drew it, kept in memory, with every rectangle the guest
//! sends checked against it before it lands.

use std::sync::Arc;

use super::DesktopError;

/// The widest and tallest screen a desktop may have.
pub const MAX_DIMENSION: u16 = 8192;
/// The most pixels a desktop may have, a 4K screen's worth.
pub const MAX_PIXELS: usize = 3840 * 2160;
/// Red, green, blue and one unused byte.
pub const BYTES_PER_PIXEL: usize = 4;

/// The screen's size, and how many times it changed since the desktop was first seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Geometry {
    pub width: u16,
    pub height: u16,
    pub generation: u64,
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

pub struct Screen {
    geometry: Geometry,
    pixels: Vec<u8>,
}

impl Screen {
    pub fn new(width: u16, height: u16) -> Result<Self, DesktopError> {
        dimensions(width, height)?;
        Ok(Self {
            geometry: Geometry {
                width,
                height,
                generation: 0,
            },
            pixels: vec![0; pixel_bytes(width, height)],
        })
    }

    /// Takes a new size, which starts a new geometry generation unless the size stayed.
    pub fn resize(&mut self, width: u16, height: u16) -> Result<(), DesktopError> {
        dimensions(width, height)?;
        if (width, height) == (self.geometry.width, self.geometry.height) {
            return Ok(());
        }
        self.geometry = Geometry {
            width,
            height,
            generation: self.geometry.generation + 1,
        };
        self.pixels = vec![0; pixel_bytes(width, height)];
        Ok(())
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
        for (line, source) in pixels.chunks_exact(row).enumerate() {
            let start = self.offset(rect.x, rect.y + line as u16);
            self.pixels[start..start + row].copy_from_slice(source);
        }
        Ok(())
    }

    /// Copies the `to`-sized rectangle at `from` onto `to`, which may overlap it.
    pub fn copy(&mut self, to: &Rect, from: &Rect) -> Result<(), DesktopError> {
        self.inside(to)?;
        self.inside(&Rect {
            width: to.width,
            height: to.height,
            ..from.clone()
        })?;
        let row = usize::from(to.width) * BYTES_PER_PIXEL;
        let mut copied = Vec::with_capacity(row * usize::from(to.height));
        for line in 0..to.height {
            let start = self.offset(from.x, from.y + line);
            copied.extend_from_slice(&self.pixels[start..start + row]);
        }
        self.paint(to, &copied)
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry.clone()
    }

    pub fn frame(&self) -> Frame {
        Frame {
            geometry: self.geometry(),
            pixels: Arc::new(self.pixels.clone()),
        }
    }

    fn inside(&self, rect: &Rect) -> Result<(), DesktopError> {
        let fits = |start: u16, length: u16, limit: u16| {
            u32::from(start) + u32::from(length) <= u32::from(limit)
        };
        match fits(rect.x, rect.width, self.geometry.width)
            && fits(rect.y, rect.height, self.geometry.height)
        {
            true => Ok(()),
            false => Err(DesktopError::Malformed(format!(
                "a {}x{} rectangle at ({}, {}) falls outside the {}x{} screen",
                rect.width, rect.height, rect.x, rect.y, self.geometry.width, self.geometry.height
            ))),
        }
    }

    fn offset(&self, x: u16, y: u16) -> usize {
        (usize::from(y) * usize::from(self.geometry.width) + usize::from(x)) * BYTES_PER_PIXEL
    }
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

fn pixel_bytes(width: u16, height: u16) -> usize {
    usize::from(width) * usize::from(height) * BYTES_PER_PIXEL
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{BYTES_PER_PIXEL, MAX_DIMENSION, Rect, Screen};
    use crate::desktop::DesktopError;

    const WIDTH: u16 = 4;
    const HEIGHT: u16 = 2;
    const RED: [u8; BYTES_PER_PIXEL] = [255, 0, 0, 0];

    fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn pixel(screen: &Screen, x: usize, y: usize) -> [u8; BYTES_PER_PIXEL] {
        let frame = screen.frame();
        let start = (y * usize::from(WIDTH) + x) * BYTES_PER_PIXEL;
        frame.pixels[start..start + BYTES_PER_PIXEL]
            .try_into()
            .unwrap()
    }

    #[test_case(0, HEIGHT ; "no_width")]
    #[test_case(WIDTH, 0 ; "no_height")]
    #[test_case(MAX_DIMENSION + 1, HEIGHT ; "wider_than_the_bound")]
    #[test_case(WIDTH, MAX_DIMENSION + 1 ; "taller_than_the_bound")]
    #[test_case(MAX_DIMENSION, MAX_DIMENSION ; "more_pixels_than_the_bound")]
    fn a_screen_out_of_bounds_is_refused(width: u16, height: u16) {
        assert!(matches!(
            Screen::new(width, height),
            Err(DesktopError::Malformed(_))
        ));
    }

    #[test_case(rect(3, 0, 2, 1), 8 ; "past_the_right_edge")]
    #[test_case(rect(0, 1, 1, 2), 8 ; "past_the_bottom")]
    #[test_case(rect(u16::MAX, 0, 2, 1), 8 ; "wrapping_around")]
    #[test_case(rect(0, 0, 2, 1), 7 ; "short_of_pixels")]
    fn a_rectangle_that_does_not_fit_is_refused(rect: Rect, bytes: usize) {
        let mut screen = Screen::new(WIDTH, HEIGHT).unwrap();

        let painted = screen.paint(&rect, &vec![0; bytes]);

        assert!(matches!(painted, Err(DesktopError::Malformed(_))));
    }

    #[test]
    fn a_copy_lands_where_it_was_sent() {
        let mut screen = Screen::new(WIDTH, HEIGHT).unwrap();
        screen.paint(&rect(0, 0, 1, 1), &RED).unwrap();

        screen.copy(&rect(3, 1, 1, 1), &rect(0, 0, 1, 1)).unwrap();

        assert_eq!(pixel(&screen, 3, 1), RED);
    }

    #[test]
    fn a_copy_from_outside_the_screen_is_refused() {
        let mut screen = Screen::new(WIDTH, HEIGHT).unwrap();

        let copied = screen.copy(&rect(0, 0, 2, 2), &rect(3, 0, 2, 2));

        assert!(matches!(copied, Err(DesktopError::Malformed(_))));
    }

    #[test_case(WIDTH, HEIGHT, 0 ; "the_same_size_keeps_the_generation")]
    #[test_case(WIDTH * 2, HEIGHT, 1 ; "a_new_size_starts_a_generation")]
    fn resizing_counts_geometry_changes(width: u16, height: u16, generation: u64) {
        let mut screen = Screen::new(WIDTH, HEIGHT).unwrap();

        screen.resize(width, height).unwrap();

        assert_eq!(screen.geometry().generation, generation);
    }
}
