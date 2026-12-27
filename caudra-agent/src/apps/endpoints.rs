//! What `ctx.decisions` and `ctx.embeddings` share in an agent process: how a call gives up, and
//! which endpoints refused their key.
//!
//! The process remembers, per state directory and class, the endpoint and key last refused (HTTP
//! 401), for [`REFUSAL_MEMORY`]: a call through the same endpoint and key that answers forgets it
//! sooner, and one through another endpoint or key does not count it. Apps' health reads it, and
//! [`generation`] moves whenever it changes. An endpoint that took the key and refused access to
//! the model (HTTP 403) fails that call alone.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use caudra_apps::health::{EndpointProblem, EndpointReadiness};
use caudra_apps::{EndpointCause, EndpointFailure, FailureKind, HostFailure};
use caudra_config::named_endpoint::ApiKey;
use caudra_storage::StateDir;
use caudra_storage::endpoint_usage::UsageClass;
use futures_lite::future;
use serde_json::Value;
use sha2::{Digest, Sha256};
use smol::Timer;
use url::Url;

use crate::cancel::CancelToken;

/// How long the process counts an endpoint as refusing a key it refused once.
pub const REFUSAL_MEMORY: Duration = Duration::from_secs(10 * 60);
pub const TIMED_OUT: &str = "the call ran past the time its run had left";
pub const CANCELLED: &str = "the call was cancelled";
const NOT_CONFIGURED_TARGET: &str = "(not configured)";

static REFUSED: LazyLock<Mutex<Refusals>> = LazyLock::new(Mutex::default);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// An endpoint and the key it is asked with, digested so no key stays in memory twice.
pub(super) type KeyPrint = [u8; 32];
/// The state directory and class an active endpoint belongs to.
type Slot = (PathBuf, UsageClass);

/// What each slot's endpoint last refused: the [`KeyPrint`] it was asked with, and when.
#[derive(Default)]
struct Refusals(BTreeMap<Slot, (KeyPrint, Instant)>);

impl Refusals {
    /// Whether the endpoint of `slot` refused `key` within [`REFUSAL_MEMORY`] before `now`.
    fn refuses(&self, slot: &Slot, key: &KeyPrint, now: Instant) -> bool {
        self.0.get(slot).is_some_and(|(refused, at)| {
            refused == key && now.saturating_duration_since(*at) < REFUSAL_MEMORY
        })
    }

    /// Records that a call through `key` at `now` was refused, or answered. Whether what
    /// [`Self::refuses`] says changed.
    fn record(&mut self, slot: &Slot, key: KeyPrint, refused: bool, now: Instant) -> bool {
        let before = self.refuses(slot, &key, now);
        match refused {
            true => {
                self.0.insert(slot.clone(), (key, now));
            }
            false if self.0.get(slot).is_some_and(|(refused, _)| *refused == key) => {
                self.0.remove(slot);
            }
            false => {}
        }
        before != self.refuses(slot, &key, now)
    }
}

/// Moves whenever the process learns an endpoint refused a key, or that it takes one again.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Remembers whether the endpoint of `class` active in `state` refused `key`, as `answer` tells.
pub(super) fn remember(
    state: &StateDir,
    class: UsageClass,
    key: KeyPrint,
    answer: &Result<Value, EndpointFailure>,
) {
    let refused = match answer {
        Ok(_) => false,
        Err(failure) if failure.cause == Some(EndpointCause::Refused) => true,
        Err(_) => return,
    };
    let slot = (state.path().to_path_buf(), class);
    let changed = REFUSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .record(&slot, key, refused, Instant::now());
    if changed {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the endpoint of `class` in `state` that `resolved` to a key could answer now, as far
/// as this process knows without asking it.
pub(super) fn readiness(
    state: &StateDir,
    class: UsageClass,
    resolved: Result<KeyPrint, EndpointFailure>,
) -> EndpointReadiness {
    match resolved {
        Ok(key) => {
            let slot = (state.path().to_path_buf(), class);
            let refused = REFUSED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refuses(&slot, &key, Instant::now());
            match refused {
                true => EndpointReadiness::Unavailable(EndpointProblem::Refused),
                false => EndpointReadiness::Ready,
            }
        }
        Err(failure) => EndpointReadiness::Unavailable(match failure.cause {
            Some(EndpointCause::Credential) => EndpointProblem::Credential,
            _ => EndpointProblem::NotConfigured,
        }),
    }
}

pub(super) fn key_print(name: &str, base_url: &Url, key: Option<&ApiKey>) -> KeyPrint {
    let mut digest = Sha256::new();
    for part in [
        name,
        base_url.as_str(),
        key.map_or("", |key| key.value.as_str()),
    ] {
        digest.update(part.as_bytes());
        digest.update([0]);
    }
    digest.finalize().into()
}

/// Where a publish says an app's calls go: `-> <host>`, or `(not configured)`.
pub(super) fn target(endpoint: Option<(&str, &Url)>) -> String {
    endpoint.map_or_else(
        || NOT_CONFIGURED_TARGET.to_owned(),
        |(name, base_url)| format!("-> {}", base_url.host_str().unwrap_or(name)),
    )
}

/// What `asking` answers, giving up when `timeout` runs out or `cancel` fires. Blocks.
pub(super) fn answer_within(
    timeout: Duration,
    cancel: &CancelToken,
    asking: impl Future<Output = Result<Value, EndpointFailure>>,
) -> Result<Value, EndpointFailure> {
    let timed_out = async {
        Timer::after(timeout).await;
        Err(HostFailure::new(FailureKind::Timeout, TIMED_OUT).into())
    };
    let cancelled = async {
        cancel.cancelled().await;
        Err(HostFailure::new(FailureKind::Unavailable, CANCELLED).into())
    };
    smol::block_on(future::or(cancelled, future::or(timed_out, asking)))
}

/// A call no endpoint could take.
pub(super) fn unavailable(message: impl Into<String>, cause: EndpointCause) -> EndpointFailure {
    EndpointFailure {
        failure: HostFailure::new(FailureKind::Unavailable, message),
        cause: Some(cause),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Duration, Instant, KeyPrint, REFUSAL_MEMORY, Refusals, Slot, UsageClass};

    const STATE: &str = "/state";
    const KEY: KeyPrint = [1; 32];
    const OTHER_KEY: KeyPrint = [2; 32];
    const MOMENT: Duration = Duration::from_secs(1);

    fn slot(class: UsageClass) -> Slot {
        (STATE.into(), class)
    }

    #[test]
    fn a_refused_key_counts_as_refused_until_its_memory_runs_out() {
        let decisions = slot(UsageClass::Decisions);
        let at = Instant::now();
        let mut refusals = Refusals::default();

        assert!(refusals.record(&decisions, KEY, true, at));

        assert!(refusals.refuses(&decisions, &KEY, at + REFUSAL_MEMORY - MOMENT));
        assert!(!refusals.refuses(&decisions, &KEY, at + REFUSAL_MEMORY));
        assert!(!refusals.refuses(&decisions, &OTHER_KEY, at));
        assert!(!refusals.refuses(&slot(UsageClass::Embeddings), &KEY, at));
    }

    #[test_case(KEY, false ; "an_answer_through_the_same_key_forgets_it")]
    #[test_case(OTHER_KEY, true ; "an_answer_through_another_key_keeps_it")]
    fn only_an_answer_through_the_refused_key_forgets_its_refusal(answered: KeyPrint, kept: bool) {
        let decisions = slot(UsageClass::Decisions);
        let at = Instant::now();
        let mut refusals = Refusals::default();
        refusals.record(&decisions, KEY, true, at);

        refusals.record(&decisions, answered, false, at + MOMENT);

        assert_eq!(refusals.refuses(&decisions, &KEY, at + MOMENT), kept);
    }
}
