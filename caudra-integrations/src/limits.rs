//! Each connection's request budget: a cap on requests in flight at once, and
//! a pause, once the service says its rate limit is spent, until the moment it
//! named. A paused connection refuses without asking the service.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::fmt::rfc2822;
use jiff::{SignedDuration, Timestamp};

use crate::IntegrationError;
use crate::cutoff::{CUT_OFF, Cutoff};
use crate::transport::Response;

pub const MAX_IN_FLIGHT: usize = 8;
pub const SLOT_WAIT: Duration = Duration::from_secs(30);
/// How often a wait for a slot looks whether its cutoff was cut, which wakes no waiter.
const CUTOFF_POLL: Duration = Duration::from_millis(50);
/// How long to pause when the service refuses for its rate limit without
/// saying until when.
const DEFAULT_PAUSE: SignedDuration = SignedDuration::from_secs(60);
/// The longest a service can pause its connection for, whatever it says.
const MAX_PAUSE: SignedDuration = SignedDuration::from_secs(60 * 60);
const TOO_MANY_REQUESTS: u16 = 429;
const FORBIDDEN: u16 = 403;
const RETRY_AFTER: &str = "retry-after";
/// Each budget header as one service spells it, then as another does.
const RATE_LIMIT_REMAINING: [&str; 2] = ["x-ratelimit-remaining", "ratelimit-remaining"];
const RATE_LIMIT_RESET: [&str; 2] = ["x-ratelimit-reset", "ratelimit-reset"];
const NONE_REMAINING: &str = "0";
/// The structured budget header, `"<policy>";r=<remaining>;t=<seconds>`.
const RATE_LIMIT: &str = "ratelimit";
const POLICY_SEPARATOR: char = ',';
const PARAMETER_SEPARATOR: char = ';';
const KEY_SEPARATOR: char = '=';
const REMAINING_KEY: &str = "r";
const RESET_KEY: &str = "t";
const BUSY: &str = "Too many requests to this service are already running, so try again shortly";

/// One policy of a structured budget header: requests left, and seconds
/// until they reset.
struct Budget {
    remaining: u64,
    reset_after: Option<i64>,
}

#[derive(Default)]
struct Gate {
    in_flight: usize,
    paused_until: Option<Timestamp>,
}

pub struct Limits {
    slot_wait: Duration,
    gates: Mutex<HashMap<String, Gate>>,
    freed: Condvar,
}

impl Default for Limits {
    fn default() -> Self {
        Self::new(SLOT_WAIT)
    }
}

/// A request in flight, until dropped.
pub struct Permit<'a> {
    limits: &'a Limits,
    connection: String,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if let Some(gate) = self.limits.gates().get_mut(&self.connection) {
            gate.in_flight = gate.in_flight.saturating_sub(1);
        }
        self.limits.freed.notify_all();
    }
}

impl Limits {
    pub fn new(slot_wait: Duration) -> Self {
        Self {
            slot_wait,
            gates: Mutex::default(),
            freed: Condvar::new(),
        }
    }

    /// Waits up to the slot wait for one of `max_in_flight` slots, and no longer than until
    /// `cutoff` passes.
    pub fn admit(
        &self,
        connection: &str,
        max_in_flight: usize,
        cutoff: Option<&Cutoff>,
    ) -> Result<Permit<'_>, IntegrationError> {
        let slot_deadline = Instant::now() + self.slot_wait;
        let deadline = cutoff.map_or(slot_deadline, |cutoff| cutoff.deadline().min(slot_deadline));
        let mut gates = self.gates();
        loop {
            if cutoff.is_some_and(Cutoff::passed) {
                return Err(IntegrationError::Unreachable(CUT_OFF.to_owned()));
            }
            let gate = gates.entry(connection.to_owned()).or_default();
            if let Some(until) = gate.paused_until {
                if until > Timestamp::now() {
                    return Err(IntegrationError::RateLimited { retry_at: until });
                }
                gate.paused_until = None;
            }
            if gate.in_flight < max_in_flight {
                gate.in_flight += 1;
                return Ok(Permit {
                    limits: self,
                    connection: connection.to_owned(),
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let reason = if slot_deadline <= deadline {
                    BUSY
                } else {
                    CUT_OFF
                };
                return Err(IntegrationError::Unreachable(reason.to_owned()));
            }
            let wait = match cutoff {
                Some(_) => remaining.min(CUTOFF_POLL),
                None => remaining,
            };
            gates = self
                .freed
                .wait_timeout(gates, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Reads the service's rate-limit headers off `response`. A refusal pauses
    /// the connection and comes back as [`IntegrationError::RateLimited`]; an
    /// answer that spent the last request pauses it until the reset.
    pub fn observe(&self, connection: &str, response: &Response) -> Result<(), IntegrationError> {
        let now = Timestamp::now();
        let structured = response.header(RATE_LIMIT).and_then(tightest_budget);
        let exhausted = first_header(response, RATE_LIMIT_REMAINING) == Some(NONE_REMAINING)
            || structured
                .as_ref()
                .is_some_and(|budget| budget.remaining == 0);
        let retry_after = response
            .header(RETRY_AFTER)
            .and_then(|value| retry_after(value, now));
        let refused = response.status == TOO_MANY_REQUESTS
            || (response.status == FORBIDDEN && (exhausted || retry_after.is_some()));
        let reset = first_header(response, RATE_LIMIT_RESET)
            .and_then(|value| value.parse::<i64>().ok())
            .and_then(|seconds| Timestamp::from_second(seconds).ok())
            .or_else(|| {
                let seconds = structured?.reset_after?;
                now.checked_add(SignedDuration::from_secs(seconds)).ok()
            });
        let pause = match (refused, exhausted) {
            (true, _) => Some(retry_after.or(reset).unwrap_or(now + DEFAULT_PAUSE)),
            (false, true) => reset,
            (false, false) => None,
        };
        let Some(until) = pause
            .filter(|until| *until > now)
            .map(|until| until.min(now + MAX_PAUSE))
        else {
            return refusal(refused, now);
        };
        let mut gates = self.gates();
        let gate = gates.entry(connection.to_owned()).or_default();
        gate.paused_until = gate.paused_until.max(Some(until));
        refusal(refused, until)
    }

    pub fn forget(&self, connection: &str) {
        self.gates()
            .retain(|known, gate| known != connection || gate.in_flight > 0);
    }

    fn gates(&self) -> MutexGuard<'_, HashMap<String, Gate>> {
        self.gates.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn refusal(refused: bool, retry_at: Timestamp) -> Result<(), IntegrationError> {
    if refused {
        Err(IntegrationError::RateLimited { retry_at })
    } else {
        Ok(())
    }
}

fn first_header<'a>(response: &'a Response, spellings: [&str; 2]) -> Option<&'a str> {
    spellings
        .into_iter()
        .find_map(|spelling| response.header(spelling))
}

/// The policy with the fewest requests left in a structured header such as
/// `"baseline";r=1950;t=600`.
fn tightest_budget(value: &str) -> Option<Budget> {
    value
        .split(POLICY_SEPARATOR)
        .filter_map(|policy| {
            let mut remaining = None;
            let mut reset_after = None;
            for parameter in policy.split(PARAMETER_SEPARATOR).skip(1) {
                match parameter.split_once(KEY_SEPARATOR) {
                    Some((key, value)) if key.trim() == REMAINING_KEY => {
                        remaining = value.trim().parse().ok();
                    }
                    Some((key, value)) if key.trim() == RESET_KEY => {
                        reset_after = value.trim().parse().ok();
                    }
                    _ => {}
                }
            }
            Some(Budget {
                remaining: remaining?,
                reset_after,
            })
        })
        .min_by_key(|budget| budget.remaining)
}

/// Either a number of seconds or an HTTP date.
fn retry_after(value: &str, now: Timestamp) -> Option<Timestamp> {
    match value.trim().parse::<i64>() {
        Ok(seconds) => now.checked_add(SignedDuration::from_secs(seconds)).ok(),
        Err(_) => rfc2822::parse(value.trim())
            .ok()
            .map(|zoned| zoned.timestamp()),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CONNECTION: &str = "one";
    const OTHER_CONNECTION: &str = "two";
    const RETRY_SECONDS: &str = "60";
    const PAST_DATE: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
    const FAR_RESET: &str = "4102444800";
    const GITLAB_REMAINING: &str = "RateLimit-Remaining";
    const GITLAB_RESET: &str = "RateLimit-Reset";
    const SPARE: &str = "10";
    const STRUCTURED: &str = "RateLimit";
    const SPARE_BUDGET: &str = "\"baseline\";r=1950;t=600";
    const SPENT_BUDGET: &str = "\"baseline\";r=0;t=600";
    const SPENT_RESET_SECONDS: i64 = 600;
    const FAR_RETRY_SECONDS: &str = "99999999";
    const FAR_SPENT_BUDGET: &str = "\"baseline\";r=0;t=99999999";
    const ONE_SLOT: usize = 1;
    const OK: u16 = 200;

    fn response(status: u16, headers: &[(&str, &str)]) -> Response {
        Response {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: Vec::new(),
        }
    }

    #[test_case(TOO_MANY_REQUESTS, &[(RETRY_AFTER, RETRY_SECONDS)]; "too_many_with_retry_after")]
    #[test_case(TOO_MANY_REQUESTS, &[]; "too_many_without_a_time")]
    #[test_case(FORBIDDEN, &[(RATE_LIMIT_REMAINING[0], NONE_REMAINING), (RATE_LIMIT_RESET[0], FAR_RESET)]; "forbidden_with_none_remaining")]
    #[test_case(TOO_MANY_REQUESTS, &[(GITLAB_REMAINING, NONE_REMAINING), (GITLAB_RESET, FAR_RESET)]; "too_many_with_a_gitlab_reset")]
    #[test_case(FORBIDDEN, &[(RETRY_AFTER, RETRY_SECONDS)]; "forbidden_with_retry_after")]
    #[test_case(TOO_MANY_REQUESTS, &[(STRUCTURED, SPARE_BUDGET)]; "too_many_with_only_a_structured_budget")]
    #[test_case(FORBIDDEN, &[(STRUCTURED, SPENT_BUDGET)]; "forbidden_with_a_spent_structured_budget")]
    fn a_refusal_pauses_the_connection(status: u16, headers: &[(&str, &str)]) {
        let limits = Limits::default();

        let refused = limits.observe(CONNECTION, &response(status, headers));

        let Err(IntegrationError::RateLimited { retry_at }) = refused else {
            panic!("{refused:?}");
        };
        assert!(retry_at > Timestamp::now());
        assert_eq!(
            limits.admit(CONNECTION, MAX_IN_FLIGHT, None).err(),
            Some(IntegrationError::RateLimited { retry_at })
        );
        assert!(limits.admit(OTHER_CONNECTION, MAX_IN_FLIGHT, None).is_ok());
    }

    #[test_case(&[(GITLAB_REMAINING, SPARE), (GITLAB_RESET, FAR_RESET)]; "remaining_header")]
    #[test_case(&[(STRUCTURED, SPARE_BUDGET)]; "structured_header")]
    #[test_case(&[(STRUCTURED, SPARE_BUDGET), (GITLAB_REMAINING, SPARE)]; "both_headers")]
    fn a_budget_with_requests_left_does_not_pause(headers: &[(&str, &str)]) {
        let limits = Limits::default();
        let answer = response(OK, headers);

        assert!(limits.observe(CONNECTION, &answer).is_ok());
        assert!(limits.admit(CONNECTION, MAX_IN_FLIGHT, None).is_ok());
    }

    #[test]
    fn a_plain_forbidden_is_no_rate_limit() {
        let limits = Limits::default();

        assert!(
            limits
                .observe(CONNECTION, &response(FORBIDDEN, &[]))
                .is_ok()
        );
        assert!(limits.admit(CONNECTION, MAX_IN_FLIGHT, None).is_ok());
    }

    #[test]
    fn a_retry_date_in_the_past_does_not_pause() {
        let limits = Limits::default();

        let refused = limits.observe(
            CONNECTION,
            &response(TOO_MANY_REQUESTS, &[(RETRY_AFTER, PAST_DATE)]),
        );

        assert!(matches!(refused, Err(IntegrationError::RateLimited { .. })));
        assert!(limits.admit(CONNECTION, MAX_IN_FLIGHT, None).is_ok());
    }

    #[test_case(RATE_LIMIT_REMAINING[0], RATE_LIMIT_RESET[0]; "x_prefixed")]
    #[test_case(GITLAB_REMAINING, GITLAB_RESET; "unprefixed_in_any_case")]
    fn spending_the_last_request_pauses_until_the_reset(remaining: &str, reset: &str) {
        let limits = Limits::default();
        let spent = response(OK, &[(remaining, NONE_REMAINING), (reset, FAR_RESET)]);

        assert!(limits.observe(CONNECTION, &spent).is_ok());
        assert!(matches!(
            limits.admit(CONNECTION, MAX_IN_FLIGHT, None),
            Err(IntegrationError::RateLimited { .. })
        ));
    }

    #[test]
    fn spending_the_last_structured_request_pauses_for_its_reset_seconds() {
        let limits = Limits::default();
        let before = Timestamp::now();

        assert!(
            limits
                .observe(CONNECTION, &response(OK, &[(STRUCTURED, SPENT_BUDGET)]))
                .is_ok()
        );

        let Err(IntegrationError::RateLimited { retry_at }) =
            limits.admit(CONNECTION, MAX_IN_FLIGHT, None)
        else {
            panic!("not paused");
        };
        let reset = SignedDuration::from_secs(SPENT_RESET_SECONDS);
        assert!(retry_at >= before + reset && retry_at <= Timestamp::now() + reset);
    }

    #[test_case(&[(RETRY_AFTER, FAR_RETRY_SECONDS)]; "retry_after")]
    #[test_case(&[(STRUCTURED, FAR_SPENT_BUDGET)]; "structured_reset")]
    #[test_case(&[(GITLAB_REMAINING, NONE_REMAINING), (GITLAB_RESET, FAR_RESET)]; "reset_time")]
    fn a_service_pauses_its_connection_for_an_hour_at_most(headers: &[(&str, &str)]) {
        let limits = Limits::default();

        let refused = limits.observe(CONNECTION, &response(TOO_MANY_REQUESTS, headers));

        let Err(IntegrationError::RateLimited { retry_at }) = refused else {
            panic!("{refused:?}");
        };
        assert!(retry_at <= Timestamp::now() + MAX_PAUSE);
    }

    #[test]
    fn requests_past_the_cap_are_refused_once_the_wait_is_over() {
        let limits = Limits::new(Duration::ZERO);
        let held = limits.admit(CONNECTION, ONE_SLOT, None).unwrap();

        assert!(matches!(
            limits.admit(CONNECTION, ONE_SLOT, None),
            Err(IntegrationError::Unreachable(_))
        ));
        drop(held);
        assert!(limits.admit(CONNECTION, ONE_SLOT, None).is_ok());
    }

    #[test_case(Instant::now(), false; "deadline_passed")]
    #[test_case(Instant::now() + SLOT_WAIT, true; "cut")]
    fn a_wait_for_a_slot_ends_once_its_cutoff_passes(deadline: Instant, cut: bool) {
        let limits = Limits::default();
        let _held = limits.admit(CONNECTION, ONE_SLOT, None).unwrap();
        let cutoff = Cutoff::new(deadline);
        if cut {
            cutoff.cut();
        }

        assert_eq!(
            limits.admit(CONNECTION, ONE_SLOT, Some(&cutoff)).err(),
            Some(IntegrationError::Unreachable(CUT_OFF.to_owned()))
        );
    }
}
