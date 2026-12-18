//! How much a desktop may ask of the server: a budget of pixels painted, copied or resized a
//! second, and a budget of bytes read from its connection, each refilling over time and holding a
//! short burst. A guest drawing several whole 4K screens a second for longer than a moment runs
//! out of pixels, and its session ends. A guest sending more bytes than that drawing takes waits
//! until the byte budget refills, before any of them is decoded.

use std::time::{Duration, Instant};

use super::DesktopError;
use super::screen::{BYTES_PER_PIXEL, MAX_PIXELS};

/// Four whole 4K screens a second.
pub const PIXELS_PER_SECOND: u64 = 4 * MAX_PIXELS as u64;
/// The bytes a second the pixel budget takes at most sent raw, 132,710,400.
pub const BYTES_PER_SECOND: u64 = PIXELS_PER_SECOND * BYTES_PER_PIXEL as u64;
/// How long a budget holds a burst for: a full budget is this many seconds of its rate.
pub const BURST: Duration = Duration::from_secs(2);
/// What each rectangle or other event costs at least, a ZRLE tile's area, so tiny ones run out
/// too.
pub const MIN_CHARGE: u64 = 64 * 64;
/// The fewest bytes a read that ran out of budget waits for, so it wakes once per chunk rather
/// than once per byte.
const REFILL_CHUNK: u64 = 64 * 1024;
const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// A rate that refills over time and holds [`BURST`] of it.
struct Bucket {
    per_second: u64,
    capacity: u64,
    left: u64,
    refilled: Instant,
}

impl Bucket {
    fn new(per_second: u64, now: Instant) -> Self {
        let capacity = earned(per_second, BURST).max(1);
        Self {
            per_second,
            capacity,
            left: capacity,
            refilled: now,
        }
    }

    /// What is left once refilled up to `now`.
    fn refill(&mut self, now: Instant) -> u64 {
        let refill = earned(
            self.per_second,
            now.saturating_duration_since(self.refilled),
        );
        if refill > 0 {
            self.left = self.left.saturating_add(refill).min(self.capacity);
            self.refilled = now;
        }
        self.left
    }
}

pub struct PixelBudget(Bucket);

impl PixelBudget {
    pub fn new(per_second: u64, now: Instant) -> Self {
        Self(Bucket::new(per_second, now))
    }

    /// Spends `pixels`, refused once the guest drew past the budget.
    pub fn charge(&mut self, pixels: u64, now: Instant) -> Result<(), DesktopError> {
        let bucket = &mut self.0;
        bucket.left = bucket
            .refill(now)
            .checked_sub(pixels.max(MIN_CHARGE))
            .ok_or(DesktopError::Flooded(bucket.per_second))?;
        Ok(())
    }
}

/// The bytes a connection may still read, which a read waits on instead of failing.
pub struct ByteBudget(Bucket);

impl ByteBudget {
    pub fn new(per_second: u64, now: Instant) -> Self {
        Self(Bucket::new(per_second, now))
    }

    /// The bytes that may be read now.
    pub fn available(&mut self, now: Instant) -> u64 {
        self.0.refill(now)
    }

    pub fn spend(&mut self, bytes: u64) {
        self.0.left = self.0.left.saturating_sub(bytes);
    }

    /// How long until a chunk of bytes is available again.
    pub fn refill_wait(&self) -> Duration {
        let Bucket {
            per_second,
            capacity,
            left,
            ..
        } = self.0;
        let chunk = REFILL_CHUNK.min(capacity).saturating_sub(left);
        let nanos = (u128::from(chunk) * NANOS_PER_SECOND).div_ceil(u128::from(per_second));
        Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
    }
}

fn earned(per_second: u64, elapsed: Duration) -> u64 {
    let pixels = u128::from(per_second) * elapsed.as_nanos() / NANOS_PER_SECOND;
    u64::try_from(pixels).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::time::{Duration, Instant};

    use super::{
        BURST, BYTES_PER_SECOND, ByteBudget, PIXELS_PER_SECOND, PixelBudget, REFILL_CHUNK,
    };
    use crate::desktop::DesktopError;

    const TILE: u16 = 64;
    const UHD: (u16, u16) = (3840, 2160);
    const LAPTOP: (u16, u16) = (1280, 800);
    const VIDEO_FRAME: Duration = Duration::from_millis(100);
    const VIDEO_FRAMES: u32 = 600;

    /// The areas of the ZRLE tiles a whole screen of `width` by `height` arrives in.
    fn tiles((width, height): (u16, u16)) -> impl Iterator<Item = u64> {
        (0..height).step_by(TILE.into()).flat_map(move |y| {
            (0..width)
                .step_by(TILE.into())
                .map(move |x| u64::from(TILE.min(width - x)) * u64::from(TILE.min(height - y)))
        })
    }

    fn screen((width, height): (u16, u16)) -> u64 {
        u64::from(width) * u64::from(height)
    }

    #[test]
    fn a_whole_4k_screen_in_tiles_fits_after_its_resize() {
        let now = Instant::now();
        let mut budget = PixelBudget::new(PIXELS_PER_SECOND, now);

        let drawn = iter::once(screen(UHD))
            .chain(tiles(UHD))
            .try_for_each(|pixels| budget.charge(pixels, now));

        assert!(drawn.is_ok());
    }

    #[test]
    fn a_minute_of_video_at_ten_frames_a_second_fits() {
        let start = Instant::now();
        let mut budget = PixelBudget::new(PIXELS_PER_SECOND, start);

        let drawn = (0..VIDEO_FRAMES).try_for_each(|frame| {
            let now = start + VIDEO_FRAME * frame;
            tiles(LAPTOP).try_for_each(|pixels| budget.charge(pixels, now))
        });

        assert!(drawn.is_ok());
    }

    #[test]
    fn whole_4k_screens_drawn_at_once_run_out() {
        let now = Instant::now();
        let mut budget = PixelBudget::new(PIXELS_PER_SECOND, now);

        let screens = usize::try_from(PIXELS_PER_SECOND / screen(UHD)).unwrap() * 3;
        let flooded =
            iter::repeat_n(screen(UHD), screens).try_for_each(|pixels| budget.charge(pixels, now));

        assert!(matches!(
            flooded,
            Err(DesktopError::Flooded(PIXELS_PER_SECOND))
        ));
    }

    #[test]
    fn a_spent_budget_refills_with_time() {
        let now = Instant::now();
        let mut budget = PixelBudget::new(PIXELS_PER_SECOND, now);
        while budget.charge(screen(UHD), now).is_ok() {}

        assert!(budget.charge(screen(UHD), now + BURST).is_ok());
    }

    #[test]
    fn spent_bytes_come_back_a_chunk_after_the_wait() {
        let now = Instant::now();
        let mut budget = ByteBudget::new(BYTES_PER_SECOND, now);
        let burst = budget.available(now);

        budget.spend(burst);
        let wait = budget.refill_wait();

        assert_eq!(burst, BYTES_PER_SECOND * BURST.as_secs());
        assert_eq!(budget.available(now), 0);
        assert!(budget.available(now + wait) >= REFILL_CHUNK);
    }
}
