//! When a model provider that gives no answers counts as stalled.

use std::time::Duration;

use crate::speed::now_ms;

/// How long a provider may give no answers before anyone is told. Most
/// hiccups and rate limits are over sooner.
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(120);

/// Whether quota is back too late, at `until_ms`, for a request to wait.
pub(crate) fn outlasts_a_hiccup(until_ms: u64) -> bool {
    Duration::from_millis(until_ms.saturating_sub(now_ms())) >= STALL_AFTER
}
