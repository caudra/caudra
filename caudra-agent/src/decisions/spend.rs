use std::collections::BTreeMap;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_io::Timer;
use caudra_config::decisions::{DECISION_PRESETS, DecisionEndpoint};
use caudra_decision::{
    Billed, Deadlines, DecisionEngine, DecisionError, DecisionRequest, DecisionResponse, Meter,
};
use caudra_providers::TokenUsage;
use caudra_storage::speed_samples::{
    EndpointKind, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample,
};
use caudra_storage::usage_ledger::LedgerPurpose;
use futures_lite::future;
use jiff::Timestamp;
use smol::Task;
use url::{Origin, Url};

use super::admission::Hold;
use super::{Decisions, token_usage};
use crate::speed::{SpeedModels, micros, now_ms};

/// How long a call whose caller stopped waiting may still read its reply, so
/// what the endpoint billed for it is booked.
pub(super) const DECISION_LINGER: Duration = Duration::from_secs(30);
/// Abandoned calls one engine lets read on at once. Past it an abandoned call
/// is cancelled and books only what already arrived.
pub(super) const MAX_LINGERING_CALLS: usize = 16;
/// The purpose a decision reply's speed sample is filed under.
const DECISION_PURPOSE: &str = "decision";

/// What a session's decision calls spent since the agent last booked it
/// against the session, its goal and autopilot, per model.
#[derive(Default)]
pub struct DecisionSpend(Mutex<BTreeMap<(String, String), Spent>>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spent {
    pub usage: TokenUsage,
    pub cost: Option<f64>,
}

impl DecisionSpend {
    pub(super) fn add(&self, provider: &str, model: &str, usage: TokenUsage, cost: Option<f64>) {
        let mut pending = lock(&self.0);
        let spent = pending
            .entry((provider.to_owned(), model.to_owned()))
            .or_default();
        spent.usage += usage;
        spent.cost = match (spent.cost, cost) {
            (Some(booked), Some(cost)) => Some(booked + cost),
            (booked, cost) => booked.or(cost),
        };
    }

    pub fn take(&self) -> BTreeMap<(String, String), Spent> {
        mem::take(&mut *lock(&self.0))
    }

    pub(super) fn absorb(&self, other: &Self) {
        for ((provider, model), spent) in other.take() {
            self.add(&provider, &model, spent.usage, spent.cost);
        }
    }
}

/// What a call's replies billed and when each arrived, each timed into
/// `speed` as it arrives.
struct Collected {
    billed: Mutex<Vec<(Billed, Timestamp)>>,
    speed: Option<(&'static SpeedModels, SpeedTarget)>,
}

impl Meter for Collected {
    fn billed(&self, billed: Billed) {
        let arrived = Timestamp::now();
        if let Some((models, target)) = &self.speed {
            models.record(target.sample(&billed));
        }
        lock(&self.billed).push((billed, arrived));
    }
}

impl Collected {
    fn take(&self) -> Vec<(Billed, Timestamp)> {
        mem::take(&mut *lock(&self.billed))
    }
}

/// The decision endpoint a call's replies are timed for, by its name, which
/// the `decision` kind keeps apart from any provider's.
struct SpeedTarget {
    provider: String,
    origin: String,
}

impl SpeedTarget {
    fn of(endpoint: &DecisionEndpoint) -> Self {
        Self {
            provider: endpoint.name.clone(),
            origin: speed_origin(endpoint),
        }
    }

    /// A reply read whole: its total is its first content, and its
    /// prompt tokens are split as the usage ledger splits them.
    fn sample(&self, billed: &Billed) -> SpeedSample {
        let usage = token_usage(&billed.usage);
        let done = micros(billed.latency.done);
        SpeedSample {
            endpoint: SpeedEndpoint {
                kind: EndpointKind::Decision,
                provider: self.provider.clone(),
                origin: self.origin.clone(),
                tier: String::new(),
                model: billed.model.clone(),
                fast: false,
            },
            recorded_at_ms: now_ms(),
            purpose: Some(DECISION_PURPOSE.into()),
            effort: None,
            outcome: SampleOutcome::Completed,
            flags: SAMPLE_UNSTREAMED,
            in_flight: billed.latency.in_flight,
            head_us: Some(micros(billed.latency.head)),
            first_event_us: None,
            first_content_us: Some(done),
            first_visible_us: Some(done),
            last_content_us: Some(done),
            done_us: done,
            content_events: 1,
            thinking_bytes: 0,
            input: usage.input,
            cache_read: usage.cache_read,
            cache_write: usage.cache_creation,
            output: usage.output,
            reasoning: 0,
            predicted_ttft_us: None,
            predicted_total_us: None,
            visible_bytes: None,
            responses: 1,
        }
    }
}

/// `scheme://host[:port]` of an endpoint the user or the hub pointed Caudra
/// at, empty for a preset's hosted API.
fn speed_origin(endpoint: &DecisionEndpoint) -> String {
    let origin = endpoint.base_url.origin();
    let hosted = DECISION_PRESETS.iter().any(|preset| {
        Url::parse(preset.base_url)
            .as_ref()
            .is_ok_and(|url| url.origin() == origin)
    });
    match origin {
        Origin::Tuple(..) if !hosted => origin.ascii_serialization(),
        _ => String::new(),
    }
}

/// One request on its own task. Dropped before its reply arrives, it reads
/// on until `DECISION_LINGER` and books whatever the endpoint billed.
pub(super) struct MeteredCall {
    service: Decisions,
    model: String,
    cwd: String,
    purpose: LedgerPurpose,
    meter: Arc<Collected>,
    deadlines: Deadlines,
    task: Option<Task<Result<DecisionResponse, DecisionError>>>,
}

impl MeteredCall {
    /// `hold` rides on the request's task and drops with it. Its spend is filed under the
    /// project directory and purpose of `filed`.
    pub(super) fn start(
        service: &Decisions,
        engine: Arc<dyn DecisionEngine>,
        request: DecisionRequest,
        deadlines: Deadlines,
        (cwd, purpose): (String, LedgerPurpose),
        hold: Hold,
    ) -> Self {
        let meter = Arc::new(Collected {
            billed: Mutex::default(),
            speed: SpeedModels::installed().zip(service.endpoint().map(SpeedTarget::of)),
        });
        let model = request.model.clone();
        let task = smol::spawn({
            let meter = Arc::clone(&meter);
            let deadlines = deadlines.clone();
            async move {
                let _hold = hold;
                let linger = deadlines.linger;
                future::race(
                    engine.decide_metered(&request, deadlines, meter.as_ref()),
                    async {
                        Timer::at(linger).await;
                        Err(DecisionError::Timeout)
                    },
                )
                .await
            }
        });
        Self {
            service: service.clone(),
            model,
            cwd,
            purpose,
            meter,
            deadlines,
            task: Some(task),
        }
    }

    /// The reply, or `None` when `deadline` comes first.
    pub(super) async fn reply(
        &mut self,
        deadline: Instant,
    ) -> Option<Result<DecisionResponse, DecisionError>> {
        let task = self.task.as_mut()?;
        let reply = future::race(async { Some(task.await) }, async {
            Timer::at(deadline).await;
            None
        })
        .await;
        if reply.is_some() {
            self.task = None;
        }
        reply
    }

    pub(super) async fn book(&self) {
        self.service
            .book(&self.model, &self.cwd, self.purpose, self.meter.take())
            .await;
    }
}

impl Drop for MeteredCall {
    fn drop(&mut self) {
        let service = self.service.clone();
        let model = mem::take(&mut self.model);
        let cwd = mem::take(&mut self.cwd);
        let purpose = self.purpose;
        let meter = Arc::clone(&self.meter);
        if self.task.is_some() {
            self.deadlines.abandon();
        }
        let lingering = self.task.take().and_then(|task| {
            LingerSlot::claim(&service.0.limits.lingering).map(|slot| (task, slot))
        });
        if lingering.is_none() && lock(&meter.billed).is_empty() {
            return;
        }
        smol::spawn(async move {
            if let Some((task, _slot)) = lingering {
                let _ = task.await;
            }
            service.book(&model, &cwd, purpose, meter.take()).await;
        })
        .detach();
    }
}

/// One of an engine's `MAX_LINGERING_CALLS`, held while an abandoned call reads on.
struct LingerSlot(Arc<AtomicUsize>);

impl LingerSlot {
    fn claim(lingering: &Arc<AtomicUsize>) -> Option<Self> {
        lingering
            .try_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                (held < MAX_LINGERING_CALLS).then_some(held + 1)
            })
            .ok()?;
        Some(Self(Arc::clone(lingering)))
    }
}

impl Drop for LingerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use std::time::Duration;

    use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol};
    use caudra_decision::{Billed, Meter, ReplyLatency, Usage};
    use caudra_providers::TokenUsage;
    use caudra_storage::speed_samples::{EndpointKind, SAMPLE_UNSTREAMED};
    use jiff::Timestamp;
    use test_case::test_case;

    use super::{Collected, DecisionSpend, LingerSlot, MAX_LINGERING_CALLS, SpeedTarget, Spent};

    const MODEL: &str = "jev-1.14.0";
    const OTHER_MODEL: &str = "decision-1";
    const PROVIDER: &str = "typesafe";
    const OTHER_PROVIDER: &str = "custom";
    const LOCAL_URL: &str = "http://127.0.0.1:8080/api";
    const LOCAL_ORIGIN: &str = "http://127.0.0.1:8080";

    fn usage(input: u64) -> TokenUsage {
        TokenUsage {
            input,
            ..TokenUsage::default()
        }
    }

    #[test_case(Some(1.0), Some(2.0), Some(3.0); "priced")]
    #[test_case(None, None, None; "unpriced")]
    #[test_case(None, Some(2.0), Some(2.0); "priced_after_unpriced")]
    fn spend_coalesces_by_provider_and_model(
        first: Option<f64>,
        second: Option<f64>,
        total: Option<f64>,
    ) {
        let spend = DecisionSpend::default();
        spend.add(PROVIDER, MODEL, usage(1), first);
        spend.add(PROVIDER, MODEL, usage(2), second);
        spend.add(PROVIDER, OTHER_MODEL, usage(4), None);
        spend.add(OTHER_PROVIDER, MODEL, usage(8), first);
        let taken = spend.take();
        assert_eq!(taken.len(), 3);
        assert_eq!(
            taken[&(PROVIDER.into(), MODEL.into())],
            Spent {
                usage: usage(3),
                cost: total
            }
        );
        assert_eq!(
            taken[&(PROVIDER.into(), OTHER_MODEL.into())].usage,
            usage(4)
        );
        assert_eq!(
            taken[&(OTHER_PROVIDER.into(), MODEL.into())],
            Spent {
                usage: usage(8),
                cost: first
            }
        );
        assert!(spend.take().is_empty());
    }

    #[test_case("https://api.typesafe.ai", ""; "typesafe_preset")]
    #[test_case("https://api.openai.com/v1", ""; "openai_preset")]
    #[test_case(LOCAL_URL, LOCAL_ORIGIN; "local_server")]
    #[test_case("https://decide.example.test/v2", "https://decide.example.test"; "custom_host")]
    fn speed_origins_name_only_servers_set_by_hand(base_url: &str, origin: &str) {
        let endpoint = DecisionEndpoint::new(
            OTHER_PROVIDER,
            DecisionProtocol::TypeSafe,
            base_url.parse().unwrap(),
        );
        assert_eq!(SpeedTarget::of(&endpoint).origin, origin);
    }

    #[test]
    fn a_decision_sample_times_its_reply_whole_with_uncached_input_alone() {
        let endpoint = DecisionEndpoint::new(
            PROVIDER,
            DecisionProtocol::TypeSafe,
            LOCAL_URL.parse().unwrap(),
        );
        let billed = Billed {
            model: MODEL.into(),
            usage: Usage {
                input_tokens: 100,
                output_tokens: 3,
                cache_read_tokens: 60,
                cache_write_tokens: 10,
            },
            latency: ReplyLatency {
                head: Duration::from_millis(40),
                done: Duration::from_millis(50),
                in_flight: 2,
            },
        };

        let sample = SpeedTarget::of(&endpoint).sample(&billed);
        assert_eq!(sample.endpoint.kind, EndpointKind::Decision);
        assert_eq!(
            (
                sample.endpoint.provider.as_str(),
                sample.endpoint.origin.as_str()
            ),
            (PROVIDER, LOCAL_ORIGIN)
        );
        assert_eq!(sample.endpoint.model, MODEL);
        assert_eq!(
            (
                sample.input,
                sample.cache_read,
                sample.cache_write,
                sample.output
            ),
            (30, 60, 10, 3)
        );
        assert_eq!(sample.flags, SAMPLE_UNSTREAMED);
        assert_eq!(sample.in_flight, 2);
        assert_eq!(sample.head_us, Some(40_000));
        assert_eq!(
            (sample.first_content_us, sample.done_us),
            (Some(50_000), 50_000)
        );
    }

    #[test]
    fn a_reply_keeps_the_time_it_arrived_until_it_is_booked() {
        let meter = Collected {
            billed: Mutex::default(),
            speed: None,
        };
        let before = Timestamp::now();
        meter.billed(Billed {
            model: MODEL.into(),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            latency: ReplyLatency {
                head: Duration::ZERO,
                done: Duration::ZERO,
                in_flight: 1,
            },
        });
        let after = Timestamp::now();
        thread::sleep(Duration::from_millis(5));

        let taken = meter.take();
        assert_eq!(taken.len(), 1);
        assert!((before..=after).contains(&taken[0].1));
    }

    #[test]
    fn linger_slots_are_bounded_and_returned() {
        let lingering = Arc::new(AtomicUsize::new(0));
        let slots: Vec<_> = (0..MAX_LINGERING_CALLS)
            .map(|_| LingerSlot::claim(&lingering).unwrap())
            .collect();
        assert!(LingerSlot::claim(&lingering).is_none());
        drop(slots);
        assert!(LingerSlot::claim(&lingering).is_some());
    }
}
