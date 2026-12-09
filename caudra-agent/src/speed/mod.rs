//! How fast each model endpoint answers, learned from every response this
//! machine streams.
//!
//! [`SpeedModels::install`] names the providers' timing sink once per
//! process. One thread turns each timing into a stored sample, beside what the
//! fit expected of it, and refits that endpoint in memory: the stream itself
//! only sends on a channel. An endpoint's samples are read from the state
//! database the first time this process meets it, so a restart predicts what
//! the previous process would have.

mod fit;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_providers::{ResponseTiming, TimingOutcome, install_timing_sink};
use caudra_storage::StateDir;
use caudra_storage::deferred::{self, DeferredRow};
use caudra_storage::sessions::SessionError;
use caudra_storage::speed_samples::{
    SAMPLE_PROMPT_PROGRESS, SAMPLE_RESENT, SampleOutcome, SpeedEndpoint, SpeedSample, SpeedSamples,
    StoredEndpoint,
};

pub use fit::{
    EndpointSpeed, MAX_FIT_SAMPLES, Prediction, Request, SamplePoint, SpeedEstimate, SpeedStatus,
    Spread, Theta, prior_for, sample_point, summarize,
};

const THREAD_NAME: &str = "speed-models";
/// Timings waiting for the thread; a stream finding the queue full drops its
/// timing rather than wait.
const TIMING_QUEUE: usize = 1_024;
/// A fit older than this is refitted before it answers, so its samples' ages
/// stay current.
const REFIT_AFTER_MS: u64 = 60 * 60 * 1_000;

static INSTALLED: OnceLock<SpeedModels> = OnceLock::new();

/// The endpoints of one state dir, each refitted as its responses arrive.
#[derive(Clone)]
pub struct SpeedModels(Arc<Inner>);

struct Inner {
    state_dir: StateDir,
    half_life: Duration,
    enabled: bool,
    endpoints: Mutex<HashMap<SpeedEndpoint, Arc<Mutex<Tracked>>>>,
}

/// An endpoint's newest samples, oldest first, and their fit.
struct Tracked {
    samples: VecDeque<SpeedSample>,
    speed: EndpointSpeed,
    fitted_at_ms: u64,
}

impl Tracked {
    fn loaded(samples: Vec<SpeedSample>, now_ms: u64, half_life: Duration) -> Self {
        let mut samples: VecDeque<SpeedSample> = samples.into();
        samples
            .make_contiguous()
            .sort_by_key(|sample| sample.recorded_at_ms);
        let speed = summarize(samples.make_contiguous(), now_ms, half_life, None);
        Self {
            samples,
            speed,
            fitted_at_ms: now_ms,
        }
    }

    /// Fitted without a borrowed prior, so the fit depends on this
    /// endpoint's samples alone and a restart reproduces it.
    fn refit(&mut self, now_ms: u64, half_life: Duration) {
        self.speed = summarize(self.samples.make_contiguous(), now_ms, half_life, None);
        self.fitted_at_ms = now_ms;
    }

    fn current(&mut self, now_ms: u64, half_life: Duration) -> &EndpointSpeed {
        if now_ms.saturating_sub(self.fitted_at_ms) >= REFIT_AFTER_MS {
            self.refit(now_ms, half_life);
        }
        &self.speed
    }

    fn push(&mut self, sample: SpeedSample, now_ms: u64, half_life: Duration) {
        self.samples.push_back(sample);
        while self.samples.len() > MAX_FIT_SAMPLES {
            self.samples.pop_front();
        }
        self.refit(now_ms, half_life);
    }
}

impl SpeedModels {
    pub fn new(state_dir: StateDir, half_life: Duration, enabled: bool) -> Self {
        Self(Arc::new(Inner {
            state_dir,
            half_life,
            enabled,
            endpoints: Mutex::default(),
        }))
    }

    /// Starts timing every response of this process. Only the first enabled
    /// call in a process takes effect.
    pub fn install(&self) -> io::Result<()> {
        if !self.0.enabled || INSTALLED.set(self.clone()).is_err() {
            return Ok(());
        }
        let (sender, receiver) = flume::bounded(TIMING_QUEUE);
        let models = self.clone();
        thread::Builder::new()
            .name(THREAD_NAME.into())
            .spawn(move || {
                for timing in receiver.iter() {
                    models.observe(&timing, now_ms());
                }
            })?;
        install_timing_sink(sender);
        Ok(())
    }

    /// The models this process times responses into, once installed.
    pub fn installed() -> Option<&'static SpeedModels> {
        INSTALLED.get()
    }

    /// The first call for an endpoint reads its samples from the state
    /// database. An endpoint without samples borrows a prior from the
    /// endpoints this process already knows.
    pub fn speed(&self, key: &SpeedEndpoint) -> EndpointSpeed {
        self.speed_at(key, now_ms())
    }

    /// `None` while nothing is known of the endpoint.
    pub fn predict(&self, key: &SpeedEndpoint, request: &Request) -> Option<Prediction> {
        self.speed(key).predict(request)
    }

    fn speed_at(&self, key: &SpeedEndpoint, now_ms: u64) -> EndpointSpeed {
        let speed = lock(&self.tracked(key, now_ms))
            .current(now_ms, self.0.half_life)
            .clone();
        if speed.status != SpeedStatus::Unknown {
            return speed;
        }
        let tracked: Vec<(SpeedEndpoint, Arc<Mutex<Tracked>>)> = lock(&self.0.endpoints)
            .iter()
            .map(|(endpoint, tracked)| (endpoint.clone(), Arc::clone(tracked)))
            .collect();
        let others: Vec<(SpeedEndpoint, EndpointSpeed)> = tracked
            .into_iter()
            .map(|(endpoint, tracked)| (endpoint, lock(&tracked).speed.clone()))
            .collect();
        match prior_for(key, &others) {
            Some(prior) => summarize(&[], now_ms, self.0.half_life, Some(&prior)),
            None => speed,
        }
    }

    /// Stores `timing` with what the fit expected of it, then refits.
    fn observe(&self, timing: &ResponseTiming, now_ms: u64) {
        let key = endpoint_key(&timing.endpoint);
        let tracked = self.tracked(&key, now_ms);
        let mut tracked = lock(&tracked);
        let prediction = timing.usage.as_ref().and_then(|usage| {
            tracked.current(now_ms, self.0.half_life).predict(&Request {
                uncached: usage.input.saturating_add(usage.cache_creation),
                cached: usage.cache_read,
                expected_output: usage.output,
            })
        });
        let sample = sample_of(timing, key, now_ms, prediction.as_ref());
        deferred::hold(&self.0.state_dir, DeferredRow::SpeedSample(sample.clone()));
        tracked.push(sample, now_ms, self.0.half_life);
    }

    fn tracked(&self, key: &SpeedEndpoint, now_ms: u64) -> Arc<Mutex<Tracked>> {
        if let Some(tracked) = lock(&self.0.endpoints).get(key) {
            return Arc::clone(tracked);
        }
        let loaded = Tracked::loaded(self.stored(key), now_ms, self.0.half_life);
        Arc::clone(
            lock(&self.0.endpoints)
                .entry(key.clone())
                .or_insert_with(|| Arc::new(Mutex::new(loaded))),
        )
    }

    fn stored(&self, key: &SpeedEndpoint) -> Vec<SpeedSample> {
        let read = || -> Result<Vec<SpeedSample>, SessionError> {
            let Some(store) = SpeedSamples::open_read_only(&self.0.state_dir)? else {
                return Ok(Vec::new());
            };
            match store
                .endpoints()?
                .into_iter()
                .find(|stored| stored.endpoint == *key)
            {
                Some(stored) => store.newest(stored.id, MAX_FIT_SAMPLES),
                None => Ok(Vec::new()),
            }
        };
        read().unwrap_or_else(|error| {
            tracing::warn!(
                %error,
                provider = %key.provider,
                model = %key.model,
                "speed samples unavailable; measuring this endpoint afresh"
            );
            Vec::new()
        })
    }
}

/// A stored endpoint, its newest samples (newest first) and its fit.
pub struct StoredSpeed {
    pub stored: StoredEndpoint,
    pub samples: Vec<SpeedSample>,
    pub speed: EndpointSpeed,
}

/// Every stored endpoint fitted as a process would answer it now: one without
/// responses of its own borrows a prior from the others.
pub fn stored_speeds(
    store: &SpeedSamples,
    now_ms: u64,
    half_life: Duration,
) -> Result<Vec<StoredSpeed>, SessionError> {
    let mut fitted = store
        .endpoints()?
        .into_iter()
        .map(|stored| {
            let samples = store.newest(stored.id, MAX_FIT_SAMPLES)?;
            Ok(StoredSpeed {
                speed: summarize(&samples, now_ms, half_life, None),
                stored,
                samples,
            })
        })
        .collect::<Result<Vec<_>, SessionError>>()?;
    let others: Vec<(SpeedEndpoint, EndpointSpeed)> = fitted
        .iter()
        .map(|fit| (fit.stored.endpoint.clone(), fit.speed.clone()))
        .collect();
    for fit in &mut fitted {
        if fit.speed.status == SpeedStatus::Unknown
            && let Some(prior) = prior_for(&fit.stored.endpoint, &others)
        {
            fit.speed = summarize(&[], now_ms, half_life, Some(&prior));
        }
    }
    Ok(fitted)
}

/// The stored form of a timed endpoint. The tier stays empty: a
/// credential's quota health changes with time and says nothing of speed.
pub fn endpoint_key(endpoint: &caudra_providers::SpeedEndpoint) -> SpeedEndpoint {
    SpeedEndpoint {
        provider: endpoint.provider.clone(),
        origin: endpoint.origin.clone().unwrap_or_default(),
        tier: String::new(),
        model: endpoint.model.clone(),
        fast: endpoint.fast,
    }
}

fn sample_of(
    timing: &ResponseTiming,
    endpoint: SpeedEndpoint,
    now_ms: u64,
    prediction: Option<&Prediction>,
) -> SpeedSample {
    let usage = timing.usage.unwrap_or_default();
    let mut flags = 0;
    if timing.heads > 1 {
        flags |= SAMPLE_RESENT;
    }
    if timing.prompt_progress {
        flags |= SAMPLE_PROMPT_PROGRESS;
    }
    SpeedSample {
        endpoint,
        recorded_at_ms: now_ms,
        purpose: timing.purpose.map(str::to_owned),
        effort: timing.effort.clone(),
        outcome: match timing.outcome {
            TimingOutcome::Completed => SampleOutcome::Completed,
            TimingOutcome::Errored => SampleOutcome::Errored,
            TimingOutcome::Cancelled => SampleOutcome::Cancelled,
        },
        flags,
        head_us: timing.head.map(micros),
        first_event_us: timing.first_event.map(micros),
        first_content_us: timing.first_content.map(micros),
        last_content_us: timing.last_content.map(micros),
        done_us: micros(timing.done),
        content_events: timing.content_events,
        thinking_bytes: timing.thinking_bytes,
        input: usage.input,
        cache_read: usage.cache_read,
        cache_write: usage.cache_creation,
        output: usage.output,
        reasoning: usage.reasoning,
        predicted_ttft_us: prediction.map(|prediction| micros(prediction.ttft)),
        predicted_total_us: prediction.map(|prediction| micros(prediction.total)),
    }
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_providers::{ResponseTiming, SpeedEndpoint, TimingOutcome, TokenUsage};
    use caudra_storage::StateDir;
    use caudra_storage::deferred;
    use caudra_storage::speed_samples::SpeedSamples;
    use tempfile::TempDir;

    use super::{MAX_FIT_SAMPLES, Request, SpeedModels, SpeedStatus, endpoint_key};

    const HALF_LIFE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
    const START_MS: u64 = 1_700_000_000_000;
    const SPACING_MS: u64 = 60_000;
    const RESPONSES: u64 = 40;
    const PROVIDER: &str = "provider";
    const MODEL: &str = "model";
    const PURPOSE: &str = "agent";
    const OVERHEAD_MS: u64 = 300;
    const PREFILL_US_PER_TOKEN: u64 = 250;
    const DECODE_MS_PER_TOKEN: u64 = 20;
    const REQUEST: Request = Request {
        uncached: 2_000,
        cached: 10_000,
        expected_output: 300,
    };

    fn endpoint() -> SpeedEndpoint {
        SpeedEndpoint {
            provider: PROVIDER.into(),
            origin: None,
            model: MODEL.into(),
            fast: false,
        }
    }

    fn timing(index: u64) -> ResponseTiming {
        let input = 1_000 + 100 * index;
        let output = 100 + 10 * index;
        let first = Duration::from_millis(OVERHEAD_MS)
            + Duration::from_micros(input * PREFILL_US_PER_TOKEN);
        let last = first + Duration::from_millis((output - 1) * DECODE_MS_PER_TOKEN);
        ResponseTiming {
            endpoint: endpoint(),
            effort: None,
            purpose: Some(PURPOSE),
            outcome: TimingOutcome::Completed,
            head: Some(Duration::from_millis(OVERHEAD_MS)),
            first_event: Some(first),
            first_content: Some(first),
            last_content: Some(last),
            done: last,
            content_events: u32::try_from(output).unwrap(),
            thinking_bytes: 0,
            heads: 1,
            prompt_progress: false,
            usage: Some(TokenUsage {
                input,
                output,
                ..TokenUsage::default()
            }),
        }
    }

    #[test]
    fn a_restart_predicts_what_the_running_process_did() {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        let key = endpoint_key(&endpoint());
        let running = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let mut now_ms = START_MS;
        for index in 0..RESPONSES {
            now_ms = START_MS + index * SPACING_MS;
            running.observe(&timing(index), now_ms);
        }
        deferred::flush(&dir).unwrap();

        let restarted = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let before = running.speed_at(&key, now_ms);
        assert_eq!(before.status, SpeedStatus::Measured);
        assert_eq!(restarted.speed_at(&key, now_ms), before);
        assert_eq!(
            before.predict(&REQUEST),
            restarted.speed_at(&key, now_ms).predict(&REQUEST)
        );

        let store = SpeedSamples::open_read_only(&dir).unwrap().unwrap();
        let stored = store.endpoints().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].endpoint, key);
        let samples = store.newest(stored[0].id, MAX_FIT_SAMPLES).unwrap();
        assert_eq!(samples.len(), RESPONSES as usize);
        assert!(samples[0].predicted_total_us.is_some());
        assert!(samples[RESPONSES as usize - 1].predicted_total_us.is_none());
    }
}
