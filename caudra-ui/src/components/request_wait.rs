use std::time::{Duration, Instant};

use caudra_agent::RequestWait;

use crate::components::format_elapsed;

/// Most answers start sooner, and words that come and go read as a flicker.
const SHOWN_AFTER: Duration = Duration::from_secs(2);

/// A request its provider has sent no output for, counted from when it was sent.
#[derive(Debug, Clone)]
pub(crate) struct RequestWaiting {
    wait: RequestWait,
    sent_at: Instant,
}

impl RequestWaiting {
    pub(crate) fn new(wait: RequestWait, now: Instant) -> Self {
        let elapsed = Duration::from_millis(wait.elapsed_ms);
        Self {
            wait,
            sent_at: now.checked_sub(elapsed).unwrap_or(now),
        }
    }

    pub(crate) fn model(&self) -> &str {
        &self.wait.model
    }

    pub(crate) fn is_slow(&self, now: Instant) -> bool {
        self.elapsed(now) >= Duration::from_millis(self.wait.slow_after_ms)
    }

    /// Where the request stands, once the wait is long enough to need words.
    pub(crate) fn words(&self, now: Instant) -> Option<String> {
        let provider = &self.wait.provider;
        (self.elapsed(now) >= SHOWN_AFTER).then(|| {
            if self.is_slow(now) {
                format!("{provider} is slow to respond")
            } else if self.wait.accepted {
                format!("{provider} accepted the request")
            } else {
                format!("Waiting for {provider}")
            }
        })
    }

    pub(crate) fn clock(&self, now: Instant) -> String {
        format!(" · {}", format_elapsed(self.elapsed(now).as_secs()))
    }

    pub(crate) fn line(&self, now: Instant) -> Option<String> {
        self.words(now)
            .map(|words| format!("{words}{}", self.clock(now)))
    }

    fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.sent_at)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{Duration, Instant};

    use caudra_agent::RequestWait;
    use test_case::test_case;

    use super::RequestWaiting;

    pub(crate) const PROVIDER: &str = "Anthropic";
    pub(crate) const MODEL: &str = "claude-opus-5-6";
    pub(crate) const WAITING: &str = "Waiting for Anthropic · 6s";
    pub(crate) const SLOW_WAITED: Duration = Duration::from_secs(48);
    pub(crate) const SLOW_WAITING: &str = "Anthropic is slow to respond · 48s";
    const SLOW_AFTER_MS: u64 = 30_000;

    pub(crate) fn wait(elapsed: Duration, accepted: bool) -> RequestWait {
        RequestWait {
            provider: PROVIDER.into(),
            model: MODEL.into(),
            accepted,
            elapsed_ms: elapsed.as_millis() as u64,
            slow_after_ms: SLOW_AFTER_MS,
        }
    }

    #[test_case(0, 1, false => None ; "a_short_wait_needs_no_words")]
    #[test_case(0, 6, false => Some(WAITING.to_owned()) ; "sent")]
    #[test_case(4, 2, false => Some(WAITING.to_owned()) ; "joined_later")]
    #[test_case(0, 14, true => Some("Anthropic accepted the request · 14s".to_owned()) ; "accepted")]
    #[test_case(0, 48, true => Some(SLOW_WAITING.to_owned()) ; "slow_after_accepting")]
    #[test_case(0, 74, false => Some("Anthropic is slow to respond · 1m14s".to_owned()) ; "slow_to_accept")]
    fn a_wait_says_where_the_request_stands(
        already: u64,
        later: u64,
        accepted: bool,
    ) -> Option<String> {
        let now = Instant::now();
        RequestWaiting::new(wait(Duration::from_secs(already), accepted), now)
            .line(now + Duration::from_secs(later))
    }
}
