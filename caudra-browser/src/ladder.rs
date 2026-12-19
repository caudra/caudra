//! The quality ladder a viewer streams JPEG frames on, shared by the browser's screencast and a
//! computer's desktop: a window of frames not yet acknowledged, and a step down in quality and
//! scale while acks come back slower than the link's best, back up after a few good intervals.
//! A [`Picture`] other than auto pins the step frames go at, while the ladder keeps adapting
//! beneath it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::wire::{Codec, Picture, ServerMessage};

/// JPEG quality and scale, best first.
pub const LADDER: &[(u8, f64)] = &[(80, 1.0), (70, 1.0), (55, 0.85), (45, 0.7), (35, 0.55)];
/// The step [`Picture::Sharp`] pins.
const SHARP_LEVEL: usize = 0;
/// The step [`Picture::DataSaver`] pins.
pub const DATA_SAVER_LEVEL: usize = 3;
/// Frames sent but not yet acknowledged.
pub const WINDOW: usize = 2;
/// How long the picture must stay still before a lowered level sends one full-quality frame.
pub const SETTLE: Duration = Duration::from_millis(400);
pub const SETTLE_CHECK: Duration = Duration::from_millis(100);
pub const STATS_INTERVAL: Duration = Duration::from_secs(1);
pub const STILL_QUALITY: u8 = 85;
/// Acks needed in one interval before the ladder moves.
const MIN_ACKS_TO_ADAPT: u64 = 5;
/// How many times the link's best round trip an interval's must be for the ladder to step down
/// on fewer acks than [`MIN_ACKS_TO_ADAPT`], as on a link too slow to ack that many.
const SATURATED_RTT_FACTOR: f64 = 4.0;
/// Good intervals in a row before the ladder climbs a step.
const GOOD_TICKS_TO_CLIMB: u32 = 3;
const RTT_FLOOR_DECAY: f64 = 1.02;
const SLOW_RTT_FACTOR: f64 = 2.0;
const SLOW_RTT_MARGIN_MS: f64 = 40.0;
const GOOD_RTT_FACTOR: f64 = 1.5;
const GOOD_RTT_MARGIN_MS: f64 = 20.0;
const MILLIS_PER_SECOND: f64 = 1000.0;

struct InFlight<T> {
    seq: u64,
    sent_at: Instant,
    tag: T,
}

#[derive(Default)]
struct Stats {
    produced: u64,
    sent: u64,
    acked: u64,
    bytes: u64,
    rtt_total: f64,
    rtt_min: Option<f64>,
    changed_pixels: u64,
    refused: u64,
    encoding: Duration,
    codec: Codec,
}

/// What one stats interval of a viewer's stream did.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Interval {
    pub produced: u64,
    pub sent: u64,
    pub acked: u64,
    pub bytes: u64,
    pub rtt_ms: f64,
    pub level: usize,
    pub quality: u8,
    pub scale: f64,
    /// The pixels of what changed that frames carried.
    pub changed_pixels: u64,
    /// Frames the outgoing budget held back.
    pub refused: u64,
    /// How long the frames sent took to encode, waiting for their turn included.
    pub encode_ms: f64,
    /// How the last frame sent was encoded.
    pub codec: Codec,
}

impl Interval {
    /// The interval as the browser's screencast tells it.
    pub fn stats(&self) -> ServerMessage {
        ServerMessage::Stats {
            produced: self.produced,
            sent: self.sent,
            acked: self.acked,
            bytes: self.bytes,
            rtt_ms: self.rtt_ms,
            level: self.level,
            quality: self.quality,
            scale: self.scale,
        }
    }
}

/// One viewer's frames in flight and the ladder step they are encoded at. Each frame sent
/// carries a `T` it hands back once acknowledged.
pub struct Ladder<T> {
    /// The step the ladder adapted to, whichever step `picture` pins.
    level: usize,
    picture: Picture,
    good_ticks: u32,
    rtt_floor: f64,
    seq: u64,
    in_flight: VecDeque<InFlight<T>>,
    stats: Stats,
}

impl<T> Default for Ladder<T> {
    fn default() -> Self {
        Self {
            level: 0,
            picture: Picture::Auto,
            good_ticks: 0,
            rtt_floor: f64::MAX,
            seq: 0,
            in_flight: VecDeque::new(),
            stats: Stats::default(),
        }
    }
}

impl<T> Ladder<T> {
    /// The step frames go at: the one `picture` pins, else the one the ladder adapted to.
    pub fn level(&self) -> usize {
        match self.picture {
            Picture::Auto => self.level,
            Picture::Sharp => SHARP_LEVEL,
            Picture::DataSaver => DATA_SAVER_LEVEL,
        }
    }

    pub fn picture(&self) -> Picture {
        self.picture
    }

    pub fn set_picture(&mut self, picture: Picture) {
        self.picture = picture;
    }

    /// The JPEG quality and scale of the step frames go at.
    pub fn step(&self) -> (u8, f64) {
        LADDER[self.level()]
    }

    /// Whether another frame may go before an ack comes back.
    pub fn open(&self) -> bool {
        self.in_flight.len() < WINDOW
    }

    /// How many more frames may go before an ack comes back.
    pub fn room(&self) -> usize {
        WINDOW.saturating_sub(self.in_flight.len())
    }

    /// Whether every frame sent was acknowledged.
    pub fn caught_up(&self) -> bool {
        self.in_flight.is_empty()
    }

    /// Counts a frame the source made, sent or not.
    pub fn produced(&mut self) {
        self.stats.produced += 1;
    }

    /// Counts `pixels` of what changed that a frame carries.
    pub fn changed(&mut self, pixels: u64) {
        self.stats.changed_pixels += pixels;
    }

    /// Counts a frame the outgoing budget held back.
    pub fn refused(&mut self) {
        self.stats.refused += 1;
    }

    /// Counts a frame that took `took` to encode as `codec`.
    pub fn encoded(&mut self, took: Duration, codec: Codec) {
        self.stats.encoding += took;
        self.stats.codec = codec;
    }

    /// The number of the next frame, which [`Self::sent`] then records.
    pub fn next_seq(&self) -> u64 {
        self.seq + 1
    }

    /// Records the frame [`Self::next_seq`] numbered as sent, `bytes` long.
    pub fn sent(&mut self, bytes: usize, tag: T) {
        self.seq += 1;
        self.stats.sent += 1;
        self.stats.bytes += bytes as u64;
        self.in_flight.push_back(InFlight {
            seq: self.seq,
            sent_at: Instant::now(),
            tag,
        });
    }

    /// Takes the ack of every frame up to `seq`, answering their tags.
    pub fn acked(&mut self, seq: u64) -> Vec<T> {
        let mut tags = Vec::new();
        while let Some(front) = self.in_flight.front() {
            if front.seq > seq {
                break;
            }
            let rtt = front.sent_at.elapsed().as_secs_f64() * MILLIS_PER_SECOND;
            self.stats.acked += 1;
            self.stats.rtt_total += rtt;
            self.stats.rtt_min = Some(self.stats.rtt_min.map_or(rtt, |min| min.min(rtt)));
            if let Some(front) = self.in_flight.pop_front() {
                tags.push(front.tag);
            }
        }
        tags
    }

    /// Forgets the frames in flight, as a source that starts over never acks them.
    pub fn forget_in_flight(&mut self) {
        self.in_flight.clear();
    }

    /// Ends an interval: steps down while acks came back slower than the link's best, and back up
    /// after a few good intervals. `None` when the interval made and sent nothing, else what the
    /// viewer hears of it and whether the step frames go at changed.
    pub fn tick(&mut self) -> Option<(Interval, bool)> {
        let stats = std::mem::take(&mut self.stats);
        if stats.produced == 0 && stats.sent == 0 {
            return None;
        }
        let rtt = match stats.acked {
            0 => 0.0,
            acked => stats.rtt_total / acked as f64,
        };
        if let Some(min) = stats.rtt_min {
            self.rtt_floor = (self.rtt_floor * RTT_FLOOR_DECAY).min(min);
        }
        let previous = self.level();
        let slow = rtt > self.rtt_floor * SLOW_RTT_FACTOR + SLOW_RTT_MARGIN_MS;
        let saturated = stats.acked > 0 && rtt > self.rtt_floor * SATURATED_RTT_FACTOR;
        if stats.acked >= MIN_ACKS_TO_ADAPT || (slow && saturated) {
            if slow {
                self.level = (self.level + 1).min(LADDER.len() - 1);
                self.good_ticks = 0;
            } else if rtt < self.rtt_floor * GOOD_RTT_FACTOR + GOOD_RTT_MARGIN_MS {
                self.good_ticks += 1;
                if self.good_ticks >= GOOD_TICKS_TO_CLIMB && self.level > 0 {
                    self.level -= 1;
                    self.good_ticks = 0;
                }
            }
        }
        let (quality, scale) = self.step();
        let interval = Interval {
            produced: stats.produced,
            sent: stats.sent,
            acked: stats.acked,
            bytes: stats.bytes,
            rtt_ms: rtt,
            level: self.level(),
            quality,
            scale,
            changed_pixels: stats.changed_pixels,
            refused: stats.refused,
            encode_ms: stats.encoding.as_secs_f64() * MILLIS_PER_SECOND,
            codec: stats.codec,
        };
        Some((interval, previous != self.level()))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use test_case::test_case;

    use super::{DATA_SAVER_LEVEL, LADDER, Ladder, MIN_ACKS_TO_ADAPT, WINDOW};
    use crate::wire::{Codec, Picture};

    const FRAME_BYTES: usize = 1000;
    const ADAPTED_LEVEL: usize = 2;
    const CHANGED_PIXELS: u64 = 640 * 64;
    const ENCODE: Duration = Duration::from_millis(500);
    const FLOOR_MS: f64 = 20.0;
    const FAST_RTT_MS: u64 = 25;
    /// A round trip of a saturated link at about 3.5 frames a second.
    const SATURATED_RTT_MS: u64 = 280;

    #[test_case(Picture::Auto, ADAPTED_LEVEL ; "auto_goes_where_the_ladder_adapted")]
    #[test_case(Picture::Sharp, 0 ; "sharp_pins_the_best_step")]
    #[test_case(Picture::DataSaver, DATA_SAVER_LEVEL ; "data_saver_pins_a_low_step")]
    fn a_picture_pins_the_step_while_the_ladder_keeps_adapting(picture: Picture, level: usize) {
        let mut ladder = Ladder {
            level: ADAPTED_LEVEL,
            ..Ladder::default()
        };
        ladder.set_picture(picture);
        for _ in 0..MIN_ACKS_TO_ADAPT {
            ladder.sent(FRAME_BYTES, ());
            ladder.acked(ladder.next_seq() - 1);
        }

        let (interval, moved) = ladder.tick().unwrap();

        assert!(!moved);
        assert_eq!(
            (interval.level, interval.quality, interval.scale),
            (level, LADDER[level].0, LADDER[level].1)
        );
        assert_eq!(ladder.level, ADAPTED_LEVEL);
    }

    #[test]
    fn an_interval_tells_what_changed_what_was_held_back_and_the_encoding() {
        let mut ladder = Ladder::default();
        ladder.produced();
        ladder.changed(CHANGED_PIXELS);
        ladder.refused();
        ladder.encoded(ENCODE, Codec::Png);
        ladder.sent(FRAME_BYTES, ());

        let (interval, _) = ladder.tick().unwrap();

        assert_eq!(
            (
                interval.changed_pixels,
                interval.refused,
                interval.encode_ms,
                interval.codec
            ),
            (CHANGED_PIXELS, 1, 500.0, Codec::Png)
        );
    }

    /// A ladder whose best round trip so far was `floor_ms`, after an interval of `acks` acks
    /// that each took `rtt_ms`.
    fn after_acks(floor_ms: f64, acks: u64, rtt_ms: u64) -> Ladder<()> {
        let mut ladder = Ladder {
            rtt_floor: floor_ms,
            ..Ladder::default()
        };
        for _ in 0..acks {
            ladder.sent(FRAME_BYTES, ());
            ladder.in_flight.back_mut().unwrap().sent_at =
                Instant::now() - Duration::from_millis(rtt_ms);
            ladder.acked(ladder.next_seq() - 1);
        }
        ladder
    }

    #[test_case(3, SATURATED_RTT_MS, 1 ; "a_saturated_link_steps_down_on_few_acks")]
    #[test_case(3, FAST_RTT_MS, 0 ; "few_fast_acks_keep_the_step")]
    #[test_case(0, SATURATED_RTT_MS, 0 ; "no_ack_keeps_the_step")]
    fn few_acks_step_down_only_when_the_round_trip_is_far_above_its_floor(
        acks: u64,
        rtt_ms: u64,
        level: usize,
    ) {
        let mut ladder = after_acks(FLOOR_MS, acks, rtt_ms);
        ladder.produced();

        ladder.tick().unwrap();

        assert_eq!(ladder.level(), level);
    }

    #[test]
    fn the_ladder_only_lowers_quality_and_scale() {
        for step in LADDER.windows(2) {
            assert!(step[1].0 < step[0].0);
            assert!(step[1].1 <= step[0].1);
        }
    }

    #[test]
    fn the_window_closes_until_an_ack_hands_back_the_tags_it_covers() {
        let mut ladder = Ladder::default();
        for tag in 0..WINDOW {
            assert!(ladder.open());
            ladder.sent(FRAME_BYTES, tag);
        }
        assert!(!ladder.open());

        assert_eq!(
            ladder.acked(ladder.next_seq() - 1),
            (0..WINDOW).collect::<Vec<_>>()
        );
        assert!(ladder.caught_up());
    }

    #[test]
    fn an_idle_interval_says_nothing_and_a_busy_one_keeps_its_step_on_fast_acks() {
        let mut ladder = Ladder::default();
        assert!(ladder.tick().is_none());

        for _ in 0..MIN_ACKS_TO_ADAPT {
            ladder.sent(FRAME_BYTES, ());
            ladder.acked(ladder.next_seq() - 1);
        }
        let (_, moved) = ladder.tick().unwrap();

        assert!(!moved);
        assert_eq!(ladder.level(), 0);
    }
}
