//! Durations as people write them: `90s`, `1h 30m`, `7d`. A day is 24 hours and a week 7 days;
//! months, years and negative spans have no fixed length and are refused.

use std::time::Duration;

use jiff::{SignedDuration, Span, SpanRelativeTo, SpanRound, Unit};

pub fn parse(text: &str) -> Option<Duration> {
    let span: Span = text.parse().ok()?;
    let duration = span.to_duration(SpanRelativeTo::days_are_24_hours()).ok()?;
    Duration::try_from(duration).ok()
}

/// `duration` in units up to days, such as `1d 1h 1m 1s`.
pub fn format(duration: Duration) -> String {
    let duration = SignedDuration::try_from(duration).unwrap_or(SignedDuration::MAX);
    match Span::try_from(duration)
        .and_then(|span| span.round(SpanRound::new().largest(Unit::Day).days_are_24_hours()))
    {
        Ok(span) => format!("{span:#}"),
        Err(_) => format!("{duration:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    #[test_case("90s", Some(90) ; "seconds")]
    #[test_case("1h 30m", Some(5_400) ; "hours_and_minutes")]
    #[test_case("1h30m", Some(5_400) ; "without_spaces")]
    #[test_case("2 minutes", Some(120) ; "spelled_out")]
    #[test_case("7d", Some(604_800) ; "days")]
    #[test_case("2w", Some(1_209_600) ; "weeks")]
    #[test_case("-5m", None ; "negative")]
    #[test_case("1mo", None ; "months")]
    #[test_case("1y", None ; "years")]
    #[test_case("5", None ; "no_unit")]
    fn parse_reads_units_up_to_weeks(text: &str, seconds: Option<u64>) {
        assert_eq!(parse(text), seconds.map(Duration::from_secs));
    }

    #[test_case(Duration::ZERO, "0s" ; "zero")]
    #[test_case(Duration::from_millis(1_500), "1s 500ms" ; "subsecond")]
    #[test_case(Duration::from_secs(3_661), "1h 1m 1s" ; "hours")]
    #[test_case(Duration::from_secs(90_061), "1d 1h 1m 1s" ; "days")]
    #[test_case(Duration::from_secs(2_592_000), "30d" ; "a_month_of_days")]
    fn format_balances_up_to_days(duration: Duration, expected: &str) {
        assert_eq!(format(duration), expected);
    }

    #[test]
    fn format_reads_back() {
        let duration = Duration::from_secs(90_061);
        assert_eq!(parse(&format(duration)), Some(duration));
    }
}
