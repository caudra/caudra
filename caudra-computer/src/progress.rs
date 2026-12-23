//! How a long computer operation stands: a create that downloads its image and boots, or an
//! image loaded from an archive, with a smoothed rate and the time left.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long a rate sample spans at least, so a burst of events reads as one rate.
const SAMPLE_SPAN: Duration = Duration::from_millis(500);
/// The rate weighs the samples of about this long before now, so it neither jumps nor lags.
const RATE_WINDOW: Duration = Duration::from_secs(5);
/// How long a phase is measured before its time left is told, as the first samples mislead.
const TIME_LEFT_AFTER: Duration = Duration::from_secs(2);

/// Called with each step of an operation. Never blocks.
pub type Report<'a> = &'a (dyn Fn(Progress) + Send + Sync);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Finding the image.
    Preparing,
    Downloading,
    /// Copying an archive's layers into the image store.
    Reading,
    /// Unpacking the image's layers.
    Unpacking,
    /// Booting the computer.
    Starting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub phase: Phase,
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
    /// Smoothed over the bytes this run moved, `None` until a sample spans long enough.
    pub bytes_per_second: Option<u64>,
    /// Only with a total and a rate, once the phase was measured long enough.
    pub seconds_left: Option<u64>,
    /// How many of the image's layers are done, once their number is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<Layers>,
    /// The file name of the archive the image loads from, when it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layers {
    pub done: usize,
    pub count: usize,
}

impl Progress {
    /// A phase that has moved no bytes yet.
    pub fn of(phase: Phase) -> Self {
        Self {
            phase,
            done_bytes: 0,
            total_bytes: None,
            bytes_per_second: None,
            seconds_left: None,
            layers: None,
            archive: None,
        }
    }
}

/// The bytes a phase moved: `done` of `total`, of which `fresh` moved in this run. Only fresh
/// bytes count toward the rate, so a resumed download's kept bytes or a cached layer do not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub phase: Phase,
    pub done: u64,
    pub fresh: u64,
    pub total: Option<u64>,
    pub layers: Option<Layers>,
}

impl Moved {
    pub fn of(phase: Phase) -> Self {
        Self {
            phase,
            done: 0,
            fresh: 0,
            total: None,
            layers: None,
        }
    }
}

/// Turns what an operation moved into [`Progress`], measuring the rate anew in each phase.
#[derive(Debug, Default)]
pub struct Meter {
    phase: Option<Phase>,
    /// When the phase started being measured.
    since: Option<Instant>,
    /// When the last sample was taken, and the fresh bytes then.
    sample: Option<(Instant, u64)>,
    rate: Option<f64>,
}

impl Meter {
    pub fn measure(&mut self, moved: Moved, now: Instant) -> Progress {
        let restarted = self
            .sample
            .is_none_or(|(_, fresh)| moved.fresh < fresh || self.phase != Some(moved.phase));
        if restarted {
            *self = Self {
                phase: Some(moved.phase),
                since: Some(now),
                sample: Some((now, moved.fresh)),
                rate: None,
            };
        }
        if let Some((at, fresh)) = self.sample {
            let span = now.saturating_duration_since(at);
            if span >= SAMPLE_SPAN {
                let rate = (moved.fresh - fresh) as f64 / span.as_secs_f64();
                let weight = 1.0 - (-span.as_secs_f64() / RATE_WINDOW.as_secs_f64()).exp();
                self.rate = Some(self.rate.map_or(rate, |old| old + weight * (rate - old)));
                self.sample = Some((now, moved.fresh));
            }
        }
        let rate = self.rate.filter(|rate| *rate >= 1.0);
        let settled = self
            .since
            .is_some_and(|since| now.saturating_duration_since(since) >= TIME_LEFT_AFTER);
        Progress {
            phase: moved.phase,
            done_bytes: moved.done,
            total_bytes: moved.total,
            bytes_per_second: rate.map(|rate| rate.round() as u64),
            seconds_left: moved
                .total
                .zip(rate)
                .filter(|_| settled)
                .map(|(total, rate)| {
                    (total.saturating_sub(moved.done) as f64 / rate).ceil() as u64
                }),
            layers: moved.layers,
            archive: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use test_case::test_case;

    use super::{Meter, Moved, Phase, Progress, SAMPLE_SPAN};

    const MIB: u64 = 1024 * 1024;
    const SECOND: Duration = Duration::from_secs(1);

    fn moved(phase: Phase, done: u64, fresh: u64, total: Option<u64>) -> Moved {
        Moved {
            phase,
            done,
            fresh,
            total,
            layers: None,
        }
    }

    /// Feeds `steps`, a second apart, and answers the last progress.
    fn measured(steps: &[Moved]) -> Progress {
        let start = Instant::now();
        let mut meter = Meter::default();
        let mut last = None;
        for (second, step) in (0..).zip(steps) {
            last = Some(meter.measure(step.clone(), start + SECOND * second));
        }
        last.unwrap()
    }

    #[test]
    fn a_steady_download_reads_its_rate_and_time_left() {
        let progress = measured(&[
            moved(Phase::Downloading, 0, 0, Some(10 * MIB)),
            moved(Phase::Downloading, MIB, MIB, Some(10 * MIB)),
            moved(Phase::Downloading, 2 * MIB, 2 * MIB, Some(10 * MIB)),
        ]);

        assert_eq!(progress.bytes_per_second, Some(MIB));
        assert_eq!(progress.seconds_left, Some(8));
    }

    #[test_case(None, None; "without_a_total")]
    #[test_case(Some(4 * MIB), Some(2); "with_a_total")]
    fn time_left_shows_only_with_a_total(total: Option<u64>, seconds_left: Option<u64>) {
        let progress = measured(&[
            moved(Phase::Unpacking, 0, 0, total),
            moved(Phase::Unpacking, MIB, MIB, total),
            moved(Phase::Unpacking, 2 * MIB, 2 * MIB, total),
        ]);

        assert_eq!(progress.bytes_per_second, Some(MIB));
        assert_eq!(progress.seconds_left, seconds_left);
    }

    #[test]
    fn time_left_waits_until_the_phase_was_measured_long_enough() {
        let progress = measured(&[
            moved(Phase::Downloading, 0, 0, Some(10 * MIB)),
            moved(Phase::Downloading, MIB, MIB, Some(10 * MIB)),
        ]);

        assert_eq!(progress.bytes_per_second, Some(MIB));
        assert_eq!(progress.seconds_left, None);
    }

    #[test]
    fn bytes_a_resumed_download_kept_do_not_count_toward_the_rate() {
        let progress = measured(&[
            moved(Phase::Downloading, 7 * MIB, 0, Some(10 * MIB)),
            moved(Phase::Downloading, 8 * MIB, MIB, Some(10 * MIB)),
            moved(Phase::Downloading, 9 * MIB, 2 * MIB, Some(10 * MIB)),
        ]);

        assert_eq!(progress.done_bytes, 9 * MIB);
        assert_eq!(progress.bytes_per_second, Some(MIB));
        assert_eq!(progress.seconds_left, Some(1));
    }

    #[test]
    fn a_new_phase_measures_its_rate_anew() {
        let progress = measured(&[
            moved(Phase::Downloading, 0, 0, Some(MIB)),
            moved(Phase::Downloading, MIB, MIB, Some(MIB)),
            moved(Phase::Unpacking, 4 * MIB, 4 * MIB, None),
        ]);

        assert_eq!(progress.phase, Phase::Unpacking);
        assert_eq!(progress.bytes_per_second, None);
    }

    #[test]
    fn a_burst_inside_one_sample_span_keeps_the_rate() {
        let start = Instant::now();
        let mut meter = Meter::default();
        meter.measure(moved(Phase::Downloading, 0, 0, None), start);
        meter.measure(moved(Phase::Downloading, MIB, MIB, None), start + SECOND);

        let burst = meter.measure(
            moved(Phase::Downloading, 5 * MIB, 5 * MIB, None),
            start + SECOND + SAMPLE_SPAN / 2,
        );

        assert_eq!(burst.bytes_per_second, Some(MIB));
    }

    #[test]
    fn a_sudden_change_moves_the_rate_only_partway() {
        let progress = measured(&[
            moved(Phase::Downloading, 0, 0, None),
            moved(Phase::Downloading, MIB, MIB, None),
            moved(Phase::Downloading, 3 * MIB, 3 * MIB, None),
        ]);

        let rate = progress.bytes_per_second.unwrap();
        assert!(rate > MIB && rate < 2 * MIB, "{rate}");
    }
}
