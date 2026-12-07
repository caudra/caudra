//! When a schedule trigger is due. Times are unix seconds, and the caller supplies the clock.
//! `caudra_apps::schedule` reads the cron expression; this module only decides what a hook does
//! about the occurrences it missed.

use jiff::Timestamp;
use jiff::tz::TimeZone;

pub use caudra_apps::schedule::{ScheduleError, resolve_timezone};

use crate::meta::{CatchUp, Schedule};

/// How late an occurrence may be acted on and still count as on time.
pub const ON_TIME_TOLERANCE_S: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Fire for this occurrence.
    Due { scheduled_for: i64, late_by_s: u64 },
    /// Record this missed occurrence as acted on without firing.
    Skip { scheduled_for: i64 },
    /// Nothing is due before `next`.
    Wait { next: i64 },
}

/// Decides on the latest occurrence after the later of `anchor`, when the hook was armed, and
/// `last`, the last occurrence fired or skipped, that is not after `now`. Missed occurrences
/// collapse into that one: on time within [`ON_TIME_TOLERANCE_S`], it is due; later, `catch_up`
/// decides between firing late and skipping it.
pub fn decide(
    schedule: &Schedule,
    tz: &TimeZone,
    anchor: i64,
    last: Option<i64>,
    now: i64,
) -> Decision {
    let after = last.map_or(anchor, |last| last.max(anchor));
    let Some(scheduled_for) = schedule
        .cron
        .latest_at_or_before(tz, now)
        .filter(|occurrence| *occurrence > after)
    else {
        return Decision::Wait {
            next: schedule
                .cron
                .next_after(tz, after)
                .unwrap_or_else(|| Timestamp::MAX.as_second()),
        };
    };
    let late_by_s = now.abs_diff(scheduled_for);
    if late_by_s <= ON_TIME_TOLERANCE_S || schedule.catch_up == CatchUp::Once {
        Decision::Due {
            scheduled_for,
            late_by_s,
        }
    } else {
        Decision::Skip { scheduled_for }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const UTC: &str = "UTC";
    const KNOWN_ZONE: &str = "the test zones exist in the bundled database";
    const VALID_CRON: &str = "the test cron expressions parse";
    const EVERY_TEN_MINUTES: &str = "*/10 * * * *";
    const TEN_MINUTES_S: i64 = 600;
    const DAY_S: i64 = 24 * 60 * 60;

    fn zone() -> TimeZone {
        resolve_timezone(Some(UTC)).expect(KNOWN_ZONE)
    }

    fn every_ten_minutes(catch_up: CatchUp) -> Schedule {
        Schedule {
            expression: EVERY_TEN_MINUTES.to_owned(),
            cron: EVERY_TEN_MINUTES.parse().expect(VALID_CRON),
            catch_up,
        }
    }

    fn due(scheduled_for: i64, late_by_s: u64) -> Decision {
        Decision::Due {
            scheduled_for,
            late_by_s,
        }
    }

    #[test_case(TEN_MINUTES_S / 2 => Decision::Wait { next: TEN_MINUTES_S }; "before_the_first_occurrence")]
    #[test_case(TEN_MINUTES_S => due(TEN_MINUTES_S, 0); "on_time")]
    #[test_case(TEN_MINUTES_S + 59 => due(TEN_MINUTES_S, 59); "inside_the_tolerance")]
    #[test_case(TEN_MINUTES_S + 60 => due(TEN_MINUTES_S, 60); "at_the_tolerance")]
    #[test_case(TEN_MINUTES_S + 61 => Decision::Skip { scheduled_for: TEN_MINUTES_S }; "past_the_tolerance")]
    #[test_case(3 * TEN_MINUTES_S + 300 => Decision::Skip { scheduled_for: 3 * TEN_MINUTES_S }; "missed_occurrences_collapse")]
    fn catch_up_skip_drops_a_late_occurrence(now: i64) -> Decision {
        decide(&every_ten_minutes(CatchUp::Skip), &zone(), 1, None, now)
    }

    #[test]
    fn catch_up_once_fires_the_latest_missed_occurrence_late() {
        assert_eq!(
            decide(
                &every_ten_minutes(CatchUp::Once),
                &zone(),
                1,
                None,
                3 * TEN_MINUTES_S + 300
            ),
            due(3 * TEN_MINUTES_S, 300)
        );
    }

    #[test_case(Some(TEN_MINUTES_S), TEN_MINUTES_S + 300 => Decision::Wait { next: 2 * TEN_MINUTES_S }; "the_occurrence_acted_on")]
    #[test_case(Some(-DAY_S), TEN_MINUTES_S / 2 => Decision::Wait { next: TEN_MINUTES_S }; "a_mark_older_than_the_anchor")]
    #[test_case(None, 0 => Decision::Wait { next: TEN_MINUTES_S }; "the_anchor_itself")]
    fn nothing_is_due_after(last: Option<i64>, now: i64) -> Decision {
        decide(&every_ten_minutes(CatchUp::Once), &zone(), 0, last, now)
    }
}
