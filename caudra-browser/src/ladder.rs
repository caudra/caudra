//! The quality ladder a viewer streams JPEG frames on, shared by the browser's screencast and a
//! computer's desktop: a window of frames not yet acknowledged, and a step down in quality and
//! scale while acks come back slower than the link's best, back up after a few good intervals.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::wire::ServerMessage;

/// JPEG quality and scale, best first.
pub const LADDER: &[(u8, f64)] = &[(80, 1.0), (70, 1.0), (55, 0.85), (45, 0.7), (35, 0.55)];
/// Frames sent but not yet acknowledged.
pub const WINDOW: usize = 2;
/// How long the picture must stay still before a lowered level sends one full-quality frame.
pub const SETTLE: Duration = Duration::from_millis(400);
pub const SETTLE_CHECK: Duration = Duration::from_millis(100);
pub const STATS_INTERVAL: Duration = Duration::from_secs(1);
pub const STILL_QUALITY: u8 = 85;
/// Acks needed in one interval before the ladder moves.
const MIN_ACKS_TO_ADAPT: u64 = 5;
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
}

/// One viewer's frames in flight and the ladder step they are encoded at. Each frame sent
/// carries a `T` it hands back once acknowledged.
pub struct Ladder<T> {
    level: usize,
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
            good_ticks: 0,
            rtt_floor: f64::MAX,
            seq: 0,
            in_flight: VecDeque::new(),
            stats: Stats::default(),
        }
    }
}

impl<T> Ladder<T> {
    pub fn level(&self) -> usize {
        self.level
    }

    /// The JPEG quality and scale of the step the ladder is on.
    pub fn step(&self) -> (u8, f64) {
        LADDER[self.level]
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
    /// viewer hears of it and whether the step changed.
    pub fn tick(&mut self) -> Option<(ServerMessage, bool)> {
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
        let previous = self.level;
        if stats.acked >= MIN_ACKS_TO_ADAPT {
            if rtt > self.rtt_floor * SLOW_RTT_FACTOR + SLOW_RTT_MARGIN_MS {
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
        let stats = ServerMessage::Stats {
            produced: stats.produced,
            sent: stats.sent,
            acked: stats.acked,
            bytes: stats.bytes,
            rtt_ms: rtt,
            level: self.level,
            quality,
            scale,
        };
        Some((stats, previous != self.level))
    }
}

#[cfg(test)]
mod tests {
    use super::{LADDER, Ladder, MIN_ACKS_TO_ADAPT, WINDOW};

    const FRAME_BYTES: usize = 1000;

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
