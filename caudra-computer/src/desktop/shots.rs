//! Screenshots the agent took, so the pixels it points at in one are turned into the desktop's
//! own once, and refused when the screen changed size since.

use std::collections::VecDeque;
use std::io::Cursor;
use std::time::{Duration, Instant};

use caudra_storage::id::ComputerId;
use image::imageops::{self, FilterType};
use image::{ImageFormat, RgbImage};
use thiserror::Error;

use super::screen::{BYTES_PER_PIXEL, Frame, Geometry};

/// The longest edge of a screenshot unless the call asks for another.
pub const DEFAULT_MAX_DIMENSION: u32 = 1280;
pub const MIN_MAX_DIMENSION: u32 = 64;
pub const MAX_MAX_DIMENSION: u32 = 8192;
/// How long a screenshot's coordinates may be used.
pub const SHOT_LIFETIME: Duration = Duration::from_secs(10 * 60);
const SHOT_LIFETIME_MINUTES: u64 = SHOT_LIFETIME.as_secs() / 60;
/// The screenshots kept for one computer, oldest forgotten first.
const MAX_SHOTS_PER_COMPUTER: usize = 32;
const RGB_BYTES: usize = 3;
const SHOT_PREFIX: &str = "shot-";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ShotError {
    #[error("no screenshot `{0}` of this computer is known; take one with screenshot")]
    Unknown(String),
    #[error("screenshot `{0}` is older than {SHOT_LIFETIME_MINUTES} minutes; take a new one")]
    Expired(String),
    #[error(
        "the screen changed size since screenshot `{0}`, so its coordinates no longer hold; take a new one"
    )]
    Stale(String),
    #[error("({x}, {y}) is outside screenshot `{id}`, which is {width}x{height}")]
    Outside {
        id: String,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    #[error("max_dimension must be from {MIN_MAX_DIMENSION} to {MAX_MAX_DIMENSION}, not {0}")]
    MaxDimension(u32),
    #[error("the screenshot could not be encoded: {0}")]
    Encode(String),
}

/// A screenshot as a PNG, the size it was scaled to.
pub struct Encoded {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

struct Shot {
    id: String,
    computer: ComputerId,
    geometry: Geometry,
    width: u32,
    height: u32,
    taken: Instant,
}

#[derive(Default)]
pub struct Shots {
    taken: VecDeque<Shot>,
    next: u64,
}

impl Shots {
    /// Remembers a screenshot of `geometry` scaled to `width` by `height`, and names it.
    pub fn record(
        &mut self,
        computer: ComputerId,
        geometry: Geometry,
        width: u32,
        height: u32,
        now: Instant,
    ) -> String {
        self.taken
            .retain(|shot| now.duration_since(shot.taken) < SHOT_LIFETIME);
        let mut of_computer = self.taken.iter().filter(|shot| shot.computer == computer);
        if of_computer.clone().count() >= MAX_SHOTS_PER_COMPUTER
            && let Some(oldest) = of_computer.next().map(|shot| shot.id.clone())
        {
            self.taken.retain(|shot| shot.id != oldest);
        }
        self.next += 1;
        let id = format!("{SHOT_PREFIX}{}", self.next);
        self.taken.push_back(Shot {
            id: id.clone(),
            computer,
            geometry,
            width,
            height,
            taken: now,
        });
        id
    }

    /// The desktop pixel under (`x`, `y`) of screenshot `id`, refused when the screen, now
    /// `current`, changed size since it was taken.
    pub fn point(
        &self,
        computer: ComputerId,
        id: &str,
        x: u32,
        y: u32,
        current: &Geometry,
        now: Instant,
    ) -> Result<(u16, u16), ShotError> {
        let shot = self
            .taken
            .iter()
            .find(|shot| shot.id == id && shot.computer == computer)
            .ok_or_else(|| ShotError::Unknown(id.to_owned()))?;
        if now.duration_since(shot.taken) >= SHOT_LIFETIME {
            return Err(ShotError::Expired(id.to_owned()));
        }
        if shot.geometry != *current {
            return Err(ShotError::Stale(id.to_owned()));
        }
        if x >= shot.width || y >= shot.height {
            return Err(ShotError::Outside {
                id: id.to_owned(),
                x,
                y,
                width: shot.width,
                height: shot.height,
            });
        }
        Ok((
            scale_coordinate(x, shot.width, current.width),
            scale_coordinate(y, shot.height, current.height),
        ))
    }

    pub fn forget(&mut self, computer: ComputerId) {
        self.taken.retain(|shot| shot.computer != computer);
    }
}

/// The desktop pixel whose centre the screenshot pixel `at`, of `shot` pixels, covers.
fn scale_coordinate(at: u32, shot: u32, desktop: u16) -> u16 {
    let desktop = u64::from(desktop);
    let scaled = (2 * u64::from(at) + 1) * desktop / (2 * u64::from(shot));
    u16::try_from(scaled.min(desktop - 1)).unwrap_or(u16::MAX)
}

/// The size a `width` by `height` screen scales to so its longer edge is at most `max`.
pub fn scaled(width: u16, height: u16, max: u32) -> (u32, u32) {
    let (width, height) = (u32::from(width), u32::from(height));
    let long = width.max(height);
    if long <= max {
        return (width, height);
    }
    let shrink = |edge: u32| {
        ((u64::from(edge) * u64::from(max) + u64::from(long) / 2) / u64::from(long)).max(1) as u32
    };
    (shrink(width), shrink(height))
}

pub fn max_dimension(asked: Option<u32>) -> Result<u32, ShotError> {
    match asked.unwrap_or(DEFAULT_MAX_DIMENSION) {
        max @ MIN_MAX_DIMENSION..=MAX_MAX_DIMENSION => Ok(max),
        max => Err(ShotError::MaxDimension(max)),
    }
}

/// `frame` as a PNG whose longer edge is at most `max`.
pub fn encode(frame: &Frame, max: u32) -> Result<Encoded, ShotError> {
    let Geometry { width, height, .. } = frame.geometry;
    let rgb: Vec<u8> = frame
        .pixels
        .as_chunks::<BYTES_PER_PIXEL>()
        .0
        .iter()
        .flat_map(|pixel| pixel[..RGB_BYTES].iter().copied())
        .collect();
    let image = RgbImage::from_raw(u32::from(width), u32::from(height), rgb)
        .ok_or_else(|| ShotError::Encode("the frame's pixels do not fill its size".to_owned()))?;
    let (shot_width, shot_height) = scaled(width, height, max);
    let image = match (shot_width, shot_height) == (u32::from(width), u32::from(height)) {
        true => image,
        false => imageops::resize(&image, shot_width, shot_height, FilterType::Triangle),
    };
    let mut png = Cursor::new(Vec::new());
    image
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|error| ShotError::Encode(error.to_string()))?;
    Ok(Encoded {
        png: png.into_inner(),
        width: shot_width,
        height: shot_height,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use caudra_storage::id::ComputerId;
    use test_case::test_case;

    use super::{
        DEFAULT_MAX_DIMENSION, SHOT_LIFETIME, ShotError, Shots, encode, max_dimension, scaled,
    };
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry};

    const DESKTOP_WIDTH: u16 = 2560;
    const DESKTOP_HEIGHT: u16 = 1600;
    const SHOT_WIDTH: u32 = 1280;
    const SHOT_HEIGHT: u32 = 800;
    const SMALL_WIDTH: u16 = 4;
    const SMALL_HEIGHT: u16 = 2;
    const PNG_MAGIC: &[u8] = b"\x89PNG";

    fn geometry(width: u16, height: u16, generation: u64) -> Geometry {
        Geometry {
            width,
            height,
            generation,
        }
    }

    fn desktop() -> Geometry {
        geometry(DESKTOP_WIDTH, DESKTOP_HEIGHT, 0)
    }

    fn taken(computer: ComputerId, now: Instant) -> (Shots, String) {
        let mut shots = Shots::default();
        let id = shots.record(computer, desktop(), SHOT_WIDTH, SHOT_HEIGHT, now);
        (shots, id)
    }

    #[test_case(0, 0, (1, 1) ; "the_first_pixel_lands_in_the_middle_of_the_two_it_covers")]
    #[test_case(640, 400, (1281, 801) ; "the_middle")]
    #[test_case(SHOT_WIDTH - 1, SHOT_HEIGHT - 1, (DESKTOP_WIDTH - 1, DESKTOP_HEIGHT - 1) ; "the_last_pixel")]
    fn a_screenshot_pixel_becomes_the_desktop_pixel_it_shows(x: u32, y: u32, expected: (u16, u16)) {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        assert_eq!(
            shots.point(computer, &id, x, y, &desktop(), now),
            Ok(expected)
        );
    }

    #[test_case(geometry(DESKTOP_WIDTH, DESKTOP_HEIGHT, 1), Duration::ZERO, ShotError::Stale ; "the_screen_changed_size")]
    #[test_case(desktop(), SHOT_LIFETIME, ShotError::Expired ; "too_old")]
    fn a_screenshot_that_no_longer_holds_is_refused(
        current: Geometry,
        later: Duration,
        refusal: fn(String) -> ShotError,
    ) {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let pointed = shots.point(computer, &id, 0, 0, &current, now + later);

        assert_eq!(pointed, Err(refusal(id)));
    }

    #[test]
    fn a_screenshot_of_another_computer_is_unknown() {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let pointed = shots.point(ComputerId::generate(), &id, 0, 0, &desktop(), now);

        assert_eq!(pointed, Err(ShotError::Unknown(id)));
    }

    #[test_case(SHOT_WIDTH, 0 ; "right_of_it")]
    #[test_case(0, SHOT_HEIGHT ; "below_it")]
    fn a_point_outside_the_screenshot_is_refused(x: u32, y: u32) {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let pointed = shots.point(computer, &id, x, y, &desktop(), now);

        assert!(matches!(pointed, Err(ShotError::Outside { .. })));
    }

    #[test_case(1280, 800, 1280, (1280, 800) ; "within_the_bound")]
    #[test_case(2560, 1600, 1280, (1280, 800) ; "a_landscape_screen")]
    #[test_case(1000, 3000, 1280, (427, 1280) ; "a_portrait_screen")]
    #[test_case(8192, 1, 64, (64, 1) ; "a_sliver_keeps_a_pixel")]
    fn the_longer_edge_scales_to_the_bound(
        width: u16,
        height: u16,
        max: u32,
        expected: (u32, u32),
    ) {
        assert_eq!(scaled(width, height, max), expected);
    }

    #[test_case(None, Ok(DEFAULT_MAX_DIMENSION) ; "the_default")]
    #[test_case(Some(63), Err(ShotError::MaxDimension(63)) ; "too_small")]
    #[test_case(Some(8193), Err(ShotError::MaxDimension(8193)) ; "too_large")]
    fn max_dimension_is_bounded(asked: Option<u32>, expected: Result<u32, ShotError>) {
        assert_eq!(max_dimension(asked), expected);
    }

    #[test]
    fn a_frame_encodes_to_a_png_of_the_scaled_size() {
        let pixels =
            vec![0; usize::from(SMALL_WIDTH) * usize::from(SMALL_HEIGHT) * BYTES_PER_PIXEL];
        let frame = Frame {
            geometry: geometry(SMALL_WIDTH, SMALL_HEIGHT, 0),
            pixels: Arc::new(pixels),
        };

        let encoded = encode(&frame, 64).unwrap();
        let halved = encode(&frame, 2).unwrap();

        assert!(encoded.png.starts_with(PNG_MAGIC));
        assert_eq!((encoded.width, encoded.height), (4, 2));
        assert_eq!((halved.width, halved.height), (2, 1));
    }
}
