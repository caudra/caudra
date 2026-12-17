//! Screenshots the agent took, so the pixels it points at in one are turned into the desktop's
//! own once, and refused when the screen changed size or the desktop reconnected since.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::io::Cursor;
use std::time::{Duration, Instant};

use caudra_config::computers::{MAX_SCREENSHOT_PNG_BYTES, SCREENSHOT_ID_PREFIX, screenshot_id};
use caudra_storage::id::ComputerId;
use image::imageops::{self, FilterType};
use image::{ImageFormat, RgbImage};
use thiserror::Error;

use super::input::{self, Input, Point};
use super::screen::{BYTES_PER_PIXEL, Frame, Geometry, Rect};

/// The longest edge of a screenshot unless the call asks for another.
pub const DEFAULT_MAX_DIMENSION: u32 = 1280;
pub const MIN_MAX_DIMENSION: u32 = 64;
pub const MAX_MAX_DIMENSION: u32 = 2560;
/// Each try at fitting [`MAX_SCREENSHOT_PNG_BYTES`] scales the longer edge to this share of the last.
const SHRINK_NUMERATOR: u32 = 3;
const SHRINK_DENOMINATOR: u32 = 4;
/// How long a screenshot's coordinates may be used.
pub const SHOT_LIFETIME: Duration = Duration::from_secs(10 * 60);
const SHOT_LIFETIME_MINUTES: u64 = SHOT_LIFETIME.as_secs() / 60;
/// The screenshots kept for one computer, oldest forgotten first.
const MAX_SHOTS_PER_COMPUTER: usize = 32;
/// The newest screenshots of one computer that keep the screen they show, which the pointer
/// calls aimed into them compare the screen around their target with.
pub const KEPT_FRAMES: usize = 3;
const RGB_BYTES: usize = 3;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ShotError {
    #[error("no screenshot `{0}` of this computer is known. Take one with screenshot.")]
    Unknown(String),
    #[error("screenshot `{0}` is older than {SHOT_LIFETIME_MINUTES} minutes. Take a new one.")]
    Expired(String),
    #[error(
        "the screen changed size or the desktop reconnected since screenshot `{0}`, so its coordinates no longer hold. Take a new one."
    )]
    Stale(String),
    #[error(
        "screenshot `{0}` is older than the last {KEPT_FRAMES} of this computer, so the screen around its target is no longer known. Take a new one."
    )]
    Superseded(String),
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
    #[error("the screen is too busy for a screenshot of at most {MAX_SCREENSHOT_PNG_BYTES} bytes")]
    TooLarge,
}

/// A screenshot as a PNG, the size it was scaled to.
pub struct Encoded {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone)]
struct Shot {
    id: String,
    /// The screenshot whose PNG the agent saw this screen in: this one, or an earlier one it
    /// looked the same as.
    shown: String,
    computer: ComputerId,
    geometry: Geometry,
    /// The screen it shows, kept for the newest [`KEPT_FRAMES`] of the computer.
    frame: Option<Frame>,
    /// The longest edge the agent asked for.
    max: u32,
    width: u32,
    height: u32,
    /// The desktop's control generation when it was taken.
    control: u64,
    taken: Instant,
}

/// A screenshot as it was taken.
pub struct Taken {
    pub frame: Frame,
    /// The longest edge the agent asked for.
    pub max: u32,
    /// The size it was scaled to.
    pub size: (u32, u32),
    /// The desktop's control generation when it was taken.
    pub control: u64,
    /// The earlier screenshot whose PNG the agent got instead of this one's, which looked the
    /// same.
    pub shown: Option<String>,
}

/// The newest screenshot of a computer, which a new one that looks the same refers to.
pub struct Newest {
    /// The screenshot whose PNG the agent saw the screen in.
    pub shown: String,
    pub frame: Frame,
    pub width: u32,
    pub height: u32,
}

/// A pointer call that changed nothing on the screen, which the same call again would not either.
pub struct Unfelt {
    pub inputs: Vec<Input>,
    pub after: Frame,
}

/// A screenshot the agent points into, still matching the screen shown, and the screen it shows.
pub struct Aim(Shot, Frame);

impl Aim {
    /// The screen the aimed-at screenshot shows, which input sent through it must still match.
    pub fn geometry(&self) -> &Geometry {
        &self.0.geometry
    }

    pub fn id(&self) -> &str {
        &self.0.id
    }

    pub fn frame(&self) -> &Frame {
        &self.1
    }

    pub fn control(&self) -> u64 {
        self.0.control
    }

    /// The desktop pixel under (`x`, `y`) of the screenshot.
    pub fn point(&self, x: u32, y: u32) -> Result<Point, ShotError> {
        let Shot {
            id,
            geometry,
            width,
            height,
            ..
        } = &self.0;
        if x >= *width || y >= *height {
            return Err(ShotError::Outside {
                id: id.clone(),
                x,
                y,
                width: *width,
                height: *height,
            });
        }
        Ok((
            scale_coordinate(x, *width, geometry.width),
            scale_coordinate(y, *height, geometry.height),
        ))
    }
}

/// The screenshots taken since the server started, named with a nonce of this start so no name
/// repeats one an earlier server gave.
pub struct Shots {
    taken: VecDeque<Shot>,
    /// Each computer's last pointer call that changed nothing, until its next screenshot.
    unfelt: HashMap<ComputerId, Unfelt>,
    nonce: u64,
    next: u64,
}

impl Default for Shots {
    fn default() -> Self {
        Self {
            taken: VecDeque::new(),
            unfelt: HashMap::new(),
            nonce: RandomState::new().hash_one(SCREENSHOT_ID_PREFIX),
            next: 0,
        }
    }
}

impl Shots {
    /// Remembers screenshot `taken` of `computer` and names it.
    pub fn record(&mut self, computer: ComputerId, taken: Taken, now: Instant) -> String {
        let Taken {
            frame,
            max,
            size: (width, height),
            control,
            shown,
        } = taken;
        self.taken
            .retain(|shot| now.duration_since(shot.taken) < SHOT_LIFETIME);
        let mut of_computer = self.taken.iter().filter(|shot| shot.computer == computer);
        if of_computer.clone().count() >= MAX_SHOTS_PER_COMPUTER
            && let Some(oldest) = of_computer.next().map(|shot| shot.id.clone())
        {
            self.taken.retain(|shot| shot.id != oldest);
        }
        for older in self
            .taken
            .iter_mut()
            .rev()
            .filter(|shot| shot.computer == computer)
            .skip(KEPT_FRAMES - 1)
        {
            older.frame = None;
        }
        self.unfelt.remove(&computer);
        self.next += 1;
        let id = screenshot_id(self.nonce, self.next);
        self.taken.push_back(Shot {
            shown: shown.unwrap_or_else(|| id.clone()),
            id: id.clone(),
            computer,
            geometry: frame.geometry.clone(),
            frame: Some(frame),
            max,
            width,
            height,
            control,
            taken: now,
        });
        id
    }

    /// The newest screenshot of `computer`, when it was taken for a longer edge of at most `max`.
    pub fn newest(&self, computer: ComputerId, max: u32) -> Option<Newest> {
        let shot = self
            .taken
            .iter()
            .rfind(|shot| shot.computer == computer)
            .filter(|shot| shot.max == max)?;
        Some(Newest {
            shown: shot.shown.clone(),
            frame: shot.frame.clone()?,
            width: shot.width,
            height: shot.height,
        })
    }

    /// Screenshot `id` to point into, refused when the screen, now `current`, changed size or the
    /// desktop reconnected since it was taken, and once newer ones made it drop its frame.
    pub fn aim(
        &self,
        computer: ComputerId,
        id: &str,
        current: Option<&Geometry>,
        now: Instant,
    ) -> Result<Aim, ShotError> {
        let shot = self
            .taken
            .iter()
            .find(|shot| shot.id == id && shot.computer == computer)
            .ok_or_else(|| ShotError::Unknown(id.to_owned()))?;
        if now.duration_since(shot.taken) >= SHOT_LIFETIME {
            return Err(ShotError::Expired(id.to_owned()));
        }
        if current != Some(&shot.geometry) {
            return Err(ShotError::Stale(id.to_owned()));
        }
        let frame = shot
            .frame
            .clone()
            .ok_or_else(|| ShotError::Superseded(id.to_owned()))?;
        Ok(Aim(shot.clone(), frame))
    }

    /// Remembers `computer`'s pointer call that changed nothing, or forgets it with `None`.
    pub fn felt(&mut self, computer: ComputerId, unfelt: Option<Unfelt>) {
        match unfelt {
            Some(unfelt) => self.unfelt.insert(computer, unfelt),
            None => self.unfelt.remove(&computer),
        };
    }

    /// The screen after `computer`'s last pointer call that changed nothing, when `inputs`
    /// repeats it.
    pub fn repeated(&self, computer: ComputerId, inputs: &[Input]) -> Option<Frame> {
        self.unfelt
            .get(&computer)
            .filter(|unfelt| input::repeats(&unfelt.inputs, inputs))
            .map(|unfelt| unfelt.after.clone())
    }

    pub fn forget(&mut self, computer: ComputerId) {
        self.taken.retain(|shot| shot.computer != computer);
        self.unfelt.remove(&computer);
    }
}

/// The desktop pixel whose centre the screenshot pixel `at`, of `shot` pixels, covers.
fn scale_coordinate(at: u32, shot: u32, desktop: u16) -> u16 {
    let desktop = u64::from(desktop);
    let scaled = (2 * u64::from(at) + 1) * desktop / (2 * u64::from(shot));
    u16::try_from(scaled.min(desktop - 1)).unwrap_or(u16::MAX)
}

/// The size a `width` by `height` screen scales to so its longer edge is at most `max`.
pub fn scaled(width: u32, height: u32, max: u32) -> (u32, u32) {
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

/// `frame` as a PNG whose longer edge is at most `max`, scaled down further until it holds at most
/// `max_bytes`.
pub fn encode(frame: &Frame, max: u32, max_bytes: usize) -> Result<Encoded, ShotError> {
    let Geometry { width, height, .. } = frame.geometry;
    let whole = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    encode_image(&rgb(frame, &whole)?, max, max_bytes)
}

/// The `region` of `frame` as an RGB image.
pub fn rgb(frame: &Frame, region: &Rect) -> Result<RgbImage, ShotError> {
    let stride = usize::from(frame.geometry.width) * BYTES_PER_PIXEL;
    let mut rgb = Vec::with_capacity(region.pixels() as usize * RGB_BYTES);
    for row in region.y..region.y.saturating_add(region.height) {
        let start = usize::from(row) * stride + usize::from(region.x) * BYTES_PER_PIXEL;
        let end = start + usize::from(region.width) * BYTES_PER_PIXEL;
        let pixels = frame.pixels.get(start..end).ok_or_else(unfilled)?;
        rgb.extend(
            pixels
                .as_chunks::<BYTES_PER_PIXEL>()
                .0
                .iter()
                .flat_map(|pixel| pixel[..RGB_BYTES].iter().copied()),
        );
    }
    RgbImage::from_raw(u32::from(region.width), u32::from(region.height), rgb).ok_or_else(unfilled)
}

fn unfilled() -> ShotError {
    ShotError::Encode("the frame's pixels do not fill its size".to_owned())
}

/// `image` as a PNG whose longer edge is at most `max`, scaled down further until it holds at
/// most `max_bytes`.
pub fn encode_image(image: &RgbImage, max: u32, max_bytes: usize) -> Result<Encoded, ShotError> {
    let mut edge = max.min(image.width().max(image.height()));
    loop {
        let encoded = encode_at(image, edge)?;
        if encoded.png.len() <= max_bytes {
            return Ok(encoded);
        }
        edge = edge * SHRINK_NUMERATOR / SHRINK_DENOMINATOR;
        if edge < MIN_MAX_DIMENSION {
            return Err(ShotError::TooLarge);
        }
    }
}

/// `image` as a PNG whose longer edge is at most `max`.
fn encode_at(image: &RgbImage, max: u32) -> Result<Encoded, ShotError> {
    let (width, height) = image.dimensions();
    let (shot_width, shot_height) = scaled(width, height, max);
    let resized;
    let image = match (shot_width, shot_height) == (width, height) {
        true => image,
        false => {
            resized = imageops::resize(image, shot_width, shot_height, FilterType::Triangle);
            &resized
        }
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
        DEFAULT_MAX_DIMENSION, KEPT_FRAMES, MAX_MAX_DIMENSION, SHOT_LIFETIME, ShotError, Shots,
        Taken, encode, max_dimension, scaled,
    };
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry};

    const DESKTOP_WIDTH: u16 = 2560;
    const DESKTOP_HEIGHT: u16 = 1600;
    const SHOT_WIDTH: u32 = 1280;
    const SHOT_HEIGHT: u32 = 800;
    const SMALL_WIDTH: u16 = 4;
    const SMALL_HEIGHT: u16 = 2;
    const PNG_MAGIC: &[u8] = b"\x89PNG";
    const NOISE_EDGE: u16 = 512;
    const NOISE_BYTES: usize = 64 * 1024;
    /// The shifts of Marsaglia's 32-bit xorshift.
    const XORSHIFT_LEFT: u32 = 13;
    const XORSHIFT_RIGHT: u32 = 17;
    const XORSHIFT_LEFT_AGAIN: u32 = 5;

    fn geometry(width: u16, height: u16, generation: u64, epoch: u64) -> Geometry {
        Geometry {
            width,
            height,
            generation,
            epoch,
        }
    }

    fn desktop() -> Geometry {
        geometry(DESKTOP_WIDTH, DESKTOP_HEIGHT, 0, 1)
    }

    fn frame(width: u16, height: u16, pixels: Vec<u8>) -> Frame {
        Frame {
            geometry: geometry(width, height, 0, 1),
            pixels: Arc::new(pixels),
        }
    }

    /// A screenshot of the desktop, whose pixels recording it never reads.
    fn taken_as(shown: Option<String>) -> Taken {
        Taken {
            frame: Frame {
                geometry: desktop(),
                pixels: Arc::default(),
            },
            max: SHOT_WIDTH,
            size: (SHOT_WIDTH, SHOT_HEIGHT),
            control: 0,
            shown,
        }
    }

    fn taken(computer: ComputerId, now: Instant) -> (Shots, String) {
        let mut shots = Shots::default();
        let id = shots.record(computer, taken_as(None), now);
        (shots, id)
    }

    #[test]
    fn a_screenshot_older_than_the_kept_frames_is_refused_as_superseded() {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (mut shots, first) = taken(computer, now);
        let newer: Vec<String> = (0..KEPT_FRAMES)
            .map(|_| shots.record(computer, taken_as(None), now))
            .collect();

        let aimed = |id: &str| shots.aim(computer, id, Some(&desktop()), now).err();

        assert_eq!(aimed(&first), Some(ShotError::Superseded(first.clone())));
        assert!(newer.iter().all(|id| aimed(id).is_none()));
    }

    #[test]
    fn a_screenshot_that_looked_the_same_names_the_one_the_agent_saw() {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (mut shots, first) = taken(computer, now);
        shots.record(computer, taken_as(Some(first.clone())), now);

        let newest = shots
            .newest(computer, SHOT_WIDTH)
            .map(|newest| newest.shown);
        let smaller = shots.newest(computer, SHOT_WIDTH / 2);

        assert_eq!(newest, Some(first));
        assert!(smaller.is_none());
    }

    #[test_case(0, 0, (1, 1) ; "the_first_pixel_lands_in_the_middle_of_the_two_it_covers")]
    #[test_case(640, 400, (1281, 801) ; "the_middle")]
    #[test_case(SHOT_WIDTH - 1, SHOT_HEIGHT - 1, (DESKTOP_WIDTH - 1, DESKTOP_HEIGHT - 1) ; "the_last_pixel")]
    fn a_screenshot_pixel_becomes_the_desktop_pixel_it_shows(x: u32, y: u32, expected: (u16, u16)) {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let aim = shots.aim(computer, &id, Some(&desktop()), now).unwrap();

        assert_eq!(aim.point(x, y), Ok(expected));
    }

    #[test_case(Some(geometry(DESKTOP_WIDTH, DESKTOP_HEIGHT, 1, 1)), Duration::ZERO, ShotError::Stale ; "the_screen_changed_size")]
    #[test_case(Some(geometry(DESKTOP_WIDTH, DESKTOP_HEIGHT, 0, 2)), Duration::ZERO, ShotError::Stale ; "the_desktop_reconnected")]
    #[test_case(None, Duration::ZERO, ShotError::Stale ; "nothing_is_shown")]
    #[test_case(Some(desktop()), SHOT_LIFETIME, ShotError::Expired ; "too_old")]
    fn a_screenshot_that_no_longer_holds_is_refused(
        current: Option<Geometry>,
        later: Duration,
        refusal: fn(String) -> ShotError,
    ) {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let aimed = shots.aim(computer, &id, current.as_ref(), now + later);

        assert_eq!(aimed.err(), Some(refusal(id)));
    }

    #[test]
    fn a_screenshot_of_another_computer_is_unknown() {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let aimed = shots.aim(ComputerId::generate(), &id, Some(&desktop()), now);

        assert_eq!(aimed.err(), Some(ShotError::Unknown(id)));
    }

    #[test_case(SHOT_WIDTH, 0 ; "right_of_it")]
    #[test_case(0, SHOT_HEIGHT ; "below_it")]
    fn a_point_outside_the_screenshot_is_refused(x: u32, y: u32) {
        let computer = ComputerId::generate();
        let now = Instant::now();
        let (shots, id) = taken(computer, now);

        let aim = shots.aim(computer, &id, Some(&desktop()), now).unwrap();

        assert!(matches!(aim.point(x, y), Err(ShotError::Outside { .. })));
    }

    #[test_case(1280, 800, 1280, (1280, 800) ; "within_the_bound")]
    #[test_case(2560, 1600, 1280, (1280, 800) ; "a_landscape_screen")]
    #[test_case(1000, 3000, 1280, (427, 1280) ; "a_portrait_screen")]
    #[test_case(8192, 1, 64, (64, 1) ; "a_sliver_keeps_a_pixel")]
    fn the_longer_edge_scales_to_the_bound(
        width: u32,
        height: u32,
        max: u32,
        expected: (u32, u32),
    ) {
        assert_eq!(scaled(width, height, max), expected);
    }

    #[test_case(None, Ok(DEFAULT_MAX_DIMENSION) ; "the_default")]
    #[test_case(Some(63), Err(ShotError::MaxDimension(63)) ; "too_small")]
    #[test_case(Some(MAX_MAX_DIMENSION), Ok(MAX_MAX_DIMENSION) ; "the_largest")]
    #[test_case(Some(MAX_MAX_DIMENSION + 1), Err(ShotError::MaxDimension(MAX_MAX_DIMENSION + 1)) ; "too_large")]
    fn max_dimension_is_bounded(asked: Option<u32>, expected: Result<u32, ShotError>) {
        assert_eq!(max_dimension(asked), expected);
    }

    #[test]
    fn a_frame_encodes_to_a_png_of_the_scaled_size() {
        let pixels =
            vec![0; usize::from(SMALL_WIDTH) * usize::from(SMALL_HEIGHT) * BYTES_PER_PIXEL];
        let frame = frame(SMALL_WIDTH, SMALL_HEIGHT, pixels);

        let encoded = encode(&frame, 64, usize::MAX).unwrap();
        let halved = encode(&frame, 2, usize::MAX).unwrap();

        assert!(encoded.png.starts_with(PNG_MAGIC));
        assert_eq!((encoded.width, encoded.height), (4, 2));
        assert_eq!((halved.width, halved.height), (2, 1));
    }

    #[test]
    fn a_busy_screen_scales_down_until_its_png_fits() {
        let edge = usize::from(NOISE_EDGE);
        let mut state: u32 = 1;
        let pixels = (0..edge * edge * BYTES_PER_PIXEL)
            .map(|_| {
                state ^= state << XORSHIFT_LEFT;
                state ^= state >> XORSHIFT_RIGHT;
                state ^= state << XORSHIFT_LEFT_AGAIN;
                state as u8
            })
            .collect();
        let frame = frame(NOISE_EDGE, NOISE_EDGE, pixels);

        let encoded = encode(&frame, u32::from(NOISE_EDGE), NOISE_BYTES).unwrap();

        assert!(encoded.png.len() <= NOISE_BYTES);
        assert!(encoded.width < u32::from(NOISE_EDGE));
    }

    #[test]
    fn a_screen_too_busy_for_any_size_is_refused() {
        let pixels =
            vec![0; usize::from(SMALL_WIDTH) * usize::from(SMALL_HEIGHT) * BYTES_PER_PIXEL];
        let frame = frame(SMALL_WIDTH, SMALL_HEIGHT, pixels);

        assert_eq!(encode(&frame, 64, 0).err(), Some(ShotError::TooLarge));
    }
}
