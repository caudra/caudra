//! When a schedule trigger fires: five-field cron expressions read in an IANA time zone. Times are
//! unix seconds, and the caller supplies the clock. A local time the clocks skip resolves forward
//! and a time they repeat resolves to its first instant, so each matching minute of a day fires
//! once.

use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;

/// Eight years of days hold the next 29 February, even across a century that skips one.
const MAX_SEARCH_DAYS: usize = 8 * 366 + 2;
const MINUTES: (u8, u8) = (0, 59);
const HOURS: (u8, u8) = (0, 23);
const DAYS: (u8, u8) = (1, 31);
const MONTHS: (u8, u8) = (1, 12);
/// Sunday is 0, and 7 too.
const WEEKDAYS: (u8, u8) = (0, 7);
const SUNDAY_AGAIN: u8 = 7;
const MONTH_NAMES: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAY_NAMES: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
/// The most days each month has, February in a leap year.
const MONTH_DAYS: [u8; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
const ANY: &str = "*";
pub(crate) const MS_PER_SECOND: u64 = 1_000;
const MACROS: [(&str, &str); 7] = [
    ("@hourly", "0 * * * *"),
    ("@daily", "0 0 * * *"),
    ("@midnight", "0 0 * * *"),
    ("@weekly", "0 0 * * 0"),
    ("@monthly", "0 0 1 * *"),
    ("@yearly", "0 0 1 1 *"),
    ("@annually", "0 0 1 1 *"),
];

pub const FIELD_COUNT: &str = "needs five fields: minute, hour, day of month, month, day of week";
pub const OUT_OF_RANGE: &str = "holds a value out of its range";
pub const BAD_STEP: &str = "holds a step that is not a positive number";
pub const BAD_VALUE: &str =
    "holds something that is neither a number, a name, `*`, a range nor a step";
pub const NEVER: &str = "names no day that exists, so it never fires";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleError {
    #[error("unknown time zone {name:?}: {reason}")]
    UnknownZone { name: String, reason: String },
    #[error("cron {expression:?} {reason}")]
    Cron { expression: String, reason: String },
}

/// A cron expression: the minutes, hours, days of the month, months and days of the week it
/// fires on, each as a set of bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// The day of the month starts with `*`. As in cron, a day then has to fit both day fields
    /// rather than either.
    any_day: bool,
    any_weekday: bool,
}

/// The named IANA zone, or the system zone for `None`.
pub fn resolve_timezone(name: Option<&str>) -> Result<TimeZone, ScheduleError> {
    name.map_or_else(
        || Ok(TimeZone::system()),
        |name| {
            TimeZone::get(name).map_err(|error| ScheduleError::UnknownZone {
                name: name.to_owned(),
                reason: error.to_string(),
            })
        },
    )
}

impl FromStr for Cron {
    type Err = ScheduleError;

    fn from_str(expression: &str) -> Result<Self, Self::Err> {
        let refuse = |reason: &str| ScheduleError::Cron {
            expression: expression.to_owned(),
            reason: reason.to_owned(),
        };
        let trimmed = expression.trim();
        let expanded = MACROS
            .iter()
            .find(|(name, _)| trimmed.eq_ignore_ascii_case(name))
            .map_or(trimmed, |(_, expanded)| expanded);
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return Err(refuse(FIELD_COUNT));
        };
        let mut weekdays = parse_field(weekday, WEEKDAYS, &WEEKDAY_NAMES, 0).map_err(refuse)?;
        if weekdays & (1 << SUNDAY_AGAIN) != 0 {
            weekdays = (weekdays & !(1 << SUNDAY_AGAIN)) | 1;
        }
        let cron = Self {
            minutes: parse_field(minute, MINUTES, &[], 0).map_err(refuse)?,
            hours: parse_field(hour, HOURS, &[], 0).map_err(refuse)?,
            days: parse_field(day, DAYS, &[], 0).map_err(refuse)?,
            months: parse_field(month, MONTHS, &MONTH_NAMES, 1).map_err(refuse)?,
            weekdays,
            any_day: day.starts_with(ANY),
            any_weekday: weekday.starts_with(ANY),
        };
        if !cron.has_a_day() {
            return Err(refuse(NEVER));
        }
        Ok(cron)
    }
}

impl Cron {
    /// The first occurrence after `after`, `None` when none comes within eight years.
    pub fn next_after(&self, tz: &TimeZone, after: i64) -> Option<i64> {
        let mut date = local_date(tz, after)?.yesterday().ok()?;
        for _ in 0..MAX_SEARCH_DAYS {
            if let Some(found) = self.on(tz, date).filter(|instant| *instant > after).min() {
                return Some(found);
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    /// The latest occurrence at or before `at`, `None` when none came within eight years.
    pub fn latest_at_or_before(&self, tz: &TimeZone, at: i64) -> Option<i64> {
        let mut date = local_date(tz, at)?.tomorrow().ok()?;
        for _ in 0..MAX_SEARCH_DAYS {
            if let Some(found) = self.on(tz, date).filter(|instant| *instant <= at).max() {
                return Some(found);
            }
            date = date.yesterday().ok()?;
        }
        None
    }

    /// Every instant the expression fires on `date`, as the zone resolves its local times.
    fn on<'a>(&'a self, tz: &'a TimeZone, date: Date) -> impl Iterator<Item = i64> + 'a {
        let matches = self.matches(date);
        bits(self.hours)
            .filter(move |_| matches)
            .flat_map(move |hour| bits(self.minutes).map(move |minute| (hour, minute)))
            .filter_map(move |(hour, minute)| {
                let time =
                    Time::new(i8::try_from(hour).ok()?, i8::try_from(minute).ok()?, 0, 0).ok()?;
                tz.to_ambiguous_timestamp(date.to_datetime(time))
                    .compatible()
                    .ok()
                    .map(Timestamp::as_second)
            })
    }

    fn matches(&self, date: Date) -> bool {
        let day = self.days & (1 << date.day()) != 0;
        let weekday = self.weekdays & (1 << date.weekday().to_sunday_zero_offset()) != 0;
        let day_fits = match self.any_day || self.any_weekday {
            true => day && weekday,
            false => day || weekday,
        };
        self.months & (1 << date.month()) != 0 && day_fits
    }

    /// Whether some month of the expression has one of its days, when the day of the month
    /// alone decides.
    fn has_a_day(&self) -> bool {
        if !self.any_weekday {
            return true;
        }
        MONTH_DAYS.iter().zip(1_u8..).any(|(&last, month)| {
            self.months & (1 << month) != 0 && bits(self.days).any(|day| day <= u64::from(last))
        })
    }
}

/// The set bits of `set`, lowest first.
fn bits(set: u64) -> impl Iterator<Item = u64> {
    (0..u64::BITS)
        .filter(move |bit| set & (1 << bit) != 0)
        .map(u64::from)
}

fn local_date(tz: &TimeZone, seconds: i64) -> Option<Date> {
    Some(tz.to_datetime(Timestamp::from_second(seconds).ok()?).date())
}

/// One field: a list of `*`, values, ranges and steps, values as numbers or as `names`, the
/// first of which is `first`.
fn parse_field(
    text: &str,
    (min, max): (u8, u8),
    names: &[&str],
    first: u8,
) -> Result<u64, &'static str> {
    let value = |part: &str| -> Result<u8, &'static str> {
        let parsed = match part.parse::<u8>() {
            Ok(number) => number,
            Err(_) => names
                .iter()
                .zip(first..)
                .find(|(name, _)| part.eq_ignore_ascii_case(name))
                .map(|(_, number)| number)
                .ok_or(BAD_VALUE)?,
        };
        (min..=max)
            .contains(&parsed)
            .then_some(parsed)
            .ok_or(OUT_OF_RANGE)
    };
    let mut set = 0_u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (
                range,
                step.parse::<u8>()
                    .ok()
                    .filter(|step| *step > 0)
                    .ok_or(BAD_STEP)?,
            ),
            None => (part, 1),
        };
        let (low, high) = match range {
            ANY => (min, max),
            _ => match range.split_once('-') {
                Some((low, high)) => (value(low)?, value(high)?),
                None if step > 1 => (value(range)?, max),
                None => {
                    let single = value(range)?;
                    (single, single)
                }
            },
        };
        if low > high {
            return Err(OUT_OF_RANGE);
        }
        for bit in (low..=high).step_by(usize::from(step)) {
            set |= 1 << bit;
        }
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use jiff::tz::TimeZone;
    use test_case::test_case;

    use super::{
        BAD_STEP, BAD_VALUE, Cron, FIELD_COUNT, NEVER, OUT_OF_RANGE, ScheduleError,
        resolve_timezone,
    };

    const BERLIN: &str = "Europe/Berlin";
    const NEW_YORK: &str = "America/New_York";
    const UTC: &str = "UTC";
    const UNKNOWN_ZONE: &str = "Mars/Olympus_Mons";
    const VALID_TIME: &str = "test instants are valid RFC 3339";
    const KNOWN_ZONE: &str = "the test zones exist in the system database";
    const WORKDAY_MORNINGS: &str = "0 9 * * mon-fri";
    /// A Friday.
    const FRIDAY_MORNING: &str = "2026-10-02T09:00:00Z";
    const FRIDAY_NOON: &str = "2026-10-02T12:00:00Z";
    const SATURDAY_NOON: &str = "2026-10-03T12:00:00Z";
    const MONDAY_MORNING: &str = "2026-10-05T09:00:00Z";
    const BERLIN_SPRING_EVE: &str = "2026-03-28T12:00:00Z";
    const BERLIN_SKIPPED_HALF_PAST_TWO: &str = "2026-03-29T01:30:00Z";
    const BERLIN_REPEATED_HALF_PAST_TWO: &str = "2026-10-25T00:30:00Z";
    const BERLIN_AUTUMN_EVE: &str = "2026-10-24T12:00:00Z";
    const BERLIN_AUTUMN_NEXT: &str = "2026-10-26T01:30:00Z";
    const NEW_YORK_SPRING_EVE: &str = "2026-03-07T12:00:00Z";
    const NEW_YORK_SKIPPED_QUARTER_PAST_TWO: &str = "2026-03-08T07:15:00Z";
    const LEAP_DAY: &str = "2028-02-29T00:00:00Z";
    const NEW_YEAR: &str = "2026-01-01T00:00:00Z";
    const MINUTE_S: i64 = 60;
    /// The odd days of the month.
    const EVERY_OTHER_DAY: &str = "0 0 */2 * *";
    /// Sunday, Tuesday, Thursday and Saturday.
    const EVERY_OTHER_WEEKDAY: &str = "0 0 * * */2";

    fn unix(instant: &str) -> i64 {
        instant.parse::<Timestamp>().expect(VALID_TIME).as_second()
    }

    fn zone(name: &str) -> TimeZone {
        resolve_timezone(Some(name)).expect(KNOWN_ZONE)
    }

    fn cron(expression: &str) -> Cron {
        expression.parse().unwrap()
    }

    fn reason(expression: &str) -> String {
        match expression.parse::<Cron>() {
            Err(ScheduleError::Cron { reason, .. }) => reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test_case("0 9 * *" , FIELD_COUNT ; "four_fields")]
    #[test_case("60 * * * *", OUT_OF_RANGE ; "minute_past_59")]
    #[test_case("* 9-7 * * *", OUT_OF_RANGE ; "backwards_range")]
    #[test_case("*/0 * * * *", BAD_STEP ; "zero_step")]
    #[test_case("* * * smarch *", BAD_VALUE ; "unknown_month")]
    #[test_case("0 0 30 feb *", NEVER ; "thirtieth_of_february")]
    fn an_invalid_expression_says_why(expression: &str, expected: &str) {
        assert_eq!(reason(expression), expected);
    }

    #[test_case(WORKDAY_MORNINGS, FRIDAY_MORNING, MONDAY_MORNING ; "over_the_weekend")]
    #[test_case("*/15 * * * *", FRIDAY_MORNING, "2026-10-02T09:15:00Z" ; "a_step")]
    #[test_case("@daily", SATURDAY_NOON, "2026-10-04T00:00:00Z" ; "a_macro")]
    #[test_case("0 0 29 2 *", NEW_YEAR, LEAP_DAY ; "a_leap_day")]
    #[test_case("0 9 13 * fri", FRIDAY_MORNING, "2026-10-09T09:00:00Z" ; "day_or_weekday")]
    #[test_case("0 9 * * 7", FRIDAY_MORNING, "2026-10-04T09:00:00Z" ; "sunday_as_seven")]
    #[test_case(EVERY_OTHER_DAY, "2026-10-01T00:00:00Z", "2026-10-03T00:00:00Z" ; "a_day_of_month_step")]
    #[test_case(EVERY_OTHER_WEEKDAY, FRIDAY_MORNING, "2026-10-03T00:00:00Z" ; "a_weekday_step")]
    fn the_next_occurrence_follows_the_expression(expression: &str, after: &str, next: &str) {
        assert_eq!(
            cron(expression).next_after(&zone(UTC), unix(after)),
            Some(unix(next))
        );
    }

    #[test_case(EVERY_OTHER_DAY, FRIDAY_NOON, "2026-10-01T00:00:00Z" ; "a_day_of_month_step")]
    #[test_case(EVERY_OTHER_WEEKDAY, FRIDAY_NOON, "2026-10-01T00:00:00Z" ; "a_weekday_step")]
    fn the_latest_occurrence_follows_a_step(expression: &str, at: &str, latest: &str) {
        assert_eq!(
            cron(expression).latest_at_or_before(&zone(UTC), unix(at)),
            Some(unix(latest))
        );
    }

    #[test]
    fn the_latest_occurrence_looks_back_over_the_weekend() {
        let cron = cron(WORKDAY_MORNINGS);
        let tz = zone(UTC);
        assert_eq!(
            cron.latest_at_or_before(&tz, unix(MONDAY_MORNING) - MINUTE_S),
            Some(unix(FRIDAY_MORNING))
        );
        assert_eq!(
            cron.latest_at_or_before(&tz, unix(MONDAY_MORNING)),
            Some(unix(MONDAY_MORNING))
        );
    }

    #[test_case(BERLIN, "30 2 * * *", BERLIN_SPRING_EVE, BERLIN_SKIPPED_HALF_PAST_TWO ; "berlin")]
    #[test_case(NEW_YORK, "15 2 * * *", NEW_YORK_SPRING_EVE, NEW_YORK_SKIPPED_QUARTER_PAST_TWO ; "new_york")]
    fn a_skipped_local_time_resolves_forward(
        name: &str,
        expression: &str,
        eve: &str,
        resolved: &str,
    ) {
        assert_eq!(
            cron(expression).next_after(&zone(name), unix(eve)),
            Some(unix(resolved))
        );
    }

    #[test]
    fn a_repeated_local_time_fires_once_at_its_first_instant() {
        let cron = cron("30 2 * * *");
        let tz = zone(BERLIN);
        let first = cron.next_after(&tz, unix(BERLIN_AUTUMN_EVE));
        assert_eq!(first, Some(unix(BERLIN_REPEATED_HALF_PAST_TWO)));
        assert_eq!(
            cron.next_after(&tz, unix(BERLIN_REPEATED_HALF_PAST_TWO)),
            Some(unix(BERLIN_AUTUMN_NEXT))
        );
    }

    #[test]
    fn an_unknown_zone_is_refused_by_name() {
        assert!(matches!(
            resolve_timezone(Some(UNKNOWN_ZONE)),
            Err(ScheduleError::UnknownZone { name, .. }) if name == UNKNOWN_ZONE
        ));
    }
}
