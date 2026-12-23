//! How fast each model endpoint answers, learned from every response this
//! machine streams.
//!
//! [`SpeedModels::install`] names the providers' timing sink once per
//! process, and [`SpeedModels::record`] takes the samples of decision replies.
//! One thread stores each sample, beside what the fit expected of it, and
//! refits that endpoint in memory: a stream or a decision call only sends on a
//! channel. An endpoint's samples are read from the state
//! database the first time this process meets it, so a restart predicts what
//! the previous process would have.
//!
//! A reset from `caudra models speed reset` or the web UI may come from
//! another process. Before answering or refitting, the models read the resets
//! newer than the last they saw, at most every [`RESET_POLL_MS`], and forget
//! what each one removed: a reset is rare, and one indexed read every few
//! seconds of use costs nothing next to a model response.

mod fit;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_providers::{ResponseTiming, TimedEndpoint, TimingOutcome, install_timing_sink};
use caudra_storage::StateDir;
use caudra_storage::deferred::{self, DeferredRow};
use caudra_storage::sessions::SessionError;
use caudra_storage::speed_samples::{
    EndpointKind, SAMPLE_PROMPT_PROGRESS, SAMPLE_RESENT, SampleOutcome, Shaped, SpeedEndpoint,
    SpeedReset, SpeedSample, SpeedSamples, StoredEndpoint, THINNED_SAMPLES_PER_ENDPOINT, Thin,
    thinning,
};
use flume::{Selector, Sender};

pub use fit::{
    Bands, Covariance, DEFAULT_BYTES_PER_TOKEN, EndpointSpeed, Interval, MAX_FIT_SAMPLES,
    Prediction, Request, SamplePoint, SpeedEstimate, SpeedStatus, Spread, Theta, hidden_tokens,
    prior_for, summarize,
};

const THREAD_NAME: &str = "speed-models";
/// Timings, and apart from them decision samples, waiting for the thread; a
/// sender finding its queue full drops its sample rather than wait.
const TIMING_QUEUE: usize = 1_024;
/// A fit older than this is refitted before it answers, so its samples' ages
/// stay current.
const REFIT_AFTER_MS: u64 = 60 * 60 * 1_000;
/// How long a process may go on answering from samples another process
/// reset.
const RESET_POLL_MS: u64 = 10_000;

/// No wait shorter than this counts as unusually slow, however fast the endpoint usually is.
const SLOW_FLOOR: Duration = Duration::from_secs(20);
/// When a wait counts as unusually slow at an endpoint nothing was measured of.
pub const SLOW_WITHOUT_HISTORY: Duration = Duration::from_secs(30);

static INSTALLED: OnceLock<SpeedModels> = OnceLock::new();

/// The endpoints of one state dir, each refitted as its responses arrive.
#[derive(Clone)]
pub struct SpeedModels(Arc<Inner>);

struct Inner {
    state_dir: StateDir,
    half_life: Duration,
    enabled: bool,
    endpoints: Mutex<HashMap<SpeedEndpoint, Arc<Mutex<Tracked>>>>,
    resets: Mutex<Resets>,
    samples: OnceLock<Sender<SpeedSample>>,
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
        if self.samples.len() > MAX_FIT_SAMPLES {
            self.thin();
        }
        self.refit(now_ms, half_life);
    }

    /// Thins the samples as the state database thins its own.
    fn thin(&mut self) {
        let shapes: Vec<Shaped> = self.samples.iter().map(Shaped::of).collect();
        let mut kept = vec![true; shapes.len()];
        for step in thinning(&shapes, THINNED_SAMPLES_PER_ENDPOINT) {
            let gone = match step {
                Thin::Merge { from, into } => {
                    let responses = self.samples[from].responses;
                    let survivor = &mut self.samples[into];
                    survivor.responses = survivor.responses.saturating_add(responses);
                    from
                }
                Thin::Drop(index) => index,
            };
            kept[gone] = false;
        }
        let mut kept = kept.into_iter();
        self.samples.retain(|_| kept.next().unwrap_or(true));
    }

    /// Drops the samples recorded until `cutoff_ms`.
    fn forget_until(&mut self, cutoff_ms: u64, now_ms: u64, half_life: Duration) {
        let before = self.samples.len();
        self.samples
            .retain(|sample| sample.recorded_at_ms > cutoff_ms);
        if self.samples.len() != before {
            self.refit(now_ms, half_life);
        }
    }
}

/// The resets this process has read.
#[derive(Default)]
struct Resets {
    polled_at_ms: Option<u64>,
    generation: i64,
    every: Option<u64>,
    endpoints: HashMap<SpeedEndpoint, u64>,
}

impl Resets {
    /// When `key`'s samples were last reset.
    fn cutoff(&self, key: &SpeedEndpoint) -> Option<u64> {
        self.every.max(self.endpoints.get(key).copied())
    }

    fn apply(&mut self, reset: SpeedReset) {
        self.generation = reset.generation;
        let cutoff = match reset.endpoint {
            Some(key) => self.endpoints.entry(key).or_default(),
            None => self.every.get_or_insert_default(),
        };
        *cutoff = (*cutoff).max(reset.reset_at_ms);
    }
}

impl SpeedModels {
    pub fn new(state_dir: StateDir, half_life: Duration, enabled: bool) -> Self {
        Self(Arc::new(Inner {
            state_dir,
            half_life,
            enabled,
            endpoints: Mutex::default(),
            resets: Mutex::default(),
            samples: OnceLock::new(),
        }))
    }

    /// Starts timing every response of this process. Only the first enabled
    /// call in a process takes effect, and only once its thread runs.
    pub fn install(&self) -> io::Result<()> {
        if !self.0.enabled || INSTALLED.get().is_some() {
            return Ok(());
        }
        let (timing_sender, timings) = flume::bounded(TIMING_QUEUE);
        let (sample_sender, samples) = flume::bounded(TIMING_QUEUE);
        let models = self.clone();
        thread::Builder::new()
            .name(THREAD_NAME.into())
            .spawn(move || {
                while let Ok(sample) = Selector::new()
                    .recv(&timings, |timing| {
                        timing.map(|timing| sample_of(&timing, now_ms()))
                    })
                    .recv(&samples, |sample| sample)
                    .wait()
                {
                    models.observe(sample, now_ms());
                }
            })?;
        if INSTALLED.set(self.clone()).is_ok() {
            let _ = self.0.samples.set(sample_sender);
            install_timing_sink(timing_sender);
        }
        Ok(())
    }

    /// Queues a sample measured outside the providers' streams, such as a
    /// decision reply; it is dropped while the queue is full.
    pub fn record(&self, sample: SpeedSample) {
        if let Some(sender) = self.0.samples.get() {
            let _ = sender.try_send(sample);
        }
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

    /// Bytes per visible output token of `model` at `provider`, from the
    /// endpoint of theirs this process timed the most responses of.
    pub fn bytes_per_token(&self, provider: &str, model: &str) -> f64 {
        let tracked: Vec<Arc<Mutex<Tracked>>> = lock(&self.0.endpoints)
            .iter()
            .filter(|(key, _)| {
                key.kind == EndpointKind::Chat && key.provider == provider && key.model == model
            })
            .map(|(_, tracked)| Arc::clone(tracked))
            .collect();
        tracked
            .iter()
            .map(|tracked| {
                let tracked = lock(tracked);
                (tracked.samples.len(), tracked.speed.bytes_per_token)
            })
            .max_by_key(|(samples, _)| *samples)
            .map_or(DEFAULT_BYTES_PER_TOKEN, |(_, bytes_per_token)| {
                bytes_per_token
            })
    }

    /// How long after a request to `model` at `provider` was sent it is unusually slow to start
    /// answering. Reads the state database for an endpoint this process has not used.
    pub fn slow_after(&self, provider: &str, model: &str) -> Duration {
        self.slow_after_at(provider, model, now_ms())
    }

    fn slow_after_at(&self, provider: &str, model: &str, now_ms: u64) -> Duration {
        self.chat_endpoint(provider, model)
            .and_then(|endpoint| self.speed_at(&endpoint, now_ms).slow_ttft())
            .map_or(SLOW_WITHOUT_HISTORY, |slow| slow.max(SLOW_FLOOR))
    }

    /// The endpoint of `model` at `provider` that timed the most responses.
    fn chat_endpoint(&self, provider: &str, model: &str) -> Option<SpeedEndpoint> {
        let serves = |key: &SpeedEndpoint| {
            key.kind == EndpointKind::Chat && key.provider == provider && key.model == model
        };
        let tracked: Vec<(SpeedEndpoint, Arc<Mutex<Tracked>>)> = lock(&self.0.endpoints)
            .iter()
            .filter(|(key, _)| serves(key))
            .map(|(key, tracked)| (key.clone(), Arc::clone(tracked)))
            .collect();
        tracked
            .into_iter()
            .max_by_key(|(_, tracked)| lock(tracked).samples.len())
            .map(|(key, _)| key)
            .or_else(|| {
                let store = SpeedSamples::open_read_only(&self.0.state_dir).ok()??;
                store
                    .endpoints()
                    .ok()?
                    .into_iter()
                    .filter(|stored| serves(&stored.endpoint))
                    .max_by_key(|stored| stored.samples)
                    .map(|stored| stored.endpoint)
            })
    }

    fn speed_at(&self, key: &SpeedEndpoint, now_ms: u64) -> EndpointSpeed {
        self.sync_resets(now_ms);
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
            Some(prior) => borrowed(key, &prior, now_ms, self.0.half_life),
            None => speed,
        }
    }

    /// Stores `sample` with what the newest fit expected of a completed one,
    /// then refits. A failure before any response head says nothing of the
    /// endpoint's speed, and a sample from before a reset stays forgotten.
    fn observe(&self, mut sample: SpeedSample, now_ms: u64) {
        if sample.outcome != SampleOutcome::Completed && sample.head_us.is_none() {
            return;
        }
        self.sync_resets(now_ms);
        if lock(&self.0.resets)
            .cutoff(&sample.endpoint)
            .is_some_and(|cutoff| sample.recorded_at_ms <= cutoff)
        {
            return;
        }
        let tracked = self.tracked(&sample.endpoint, now_ms);
        let mut tracked = lock(&tracked);
        if sample.outcome == SampleOutcome::Completed
            && let Some(prediction) = tracked.speed.predict(&tracked.speed.request_of(&sample))
        {
            sample.predicted_ttft_us = Some(micros(prediction.ttft));
            sample.predicted_total_us = Some(micros(prediction.total));
        }
        deferred::hold(&self.0.state_dir, DeferredRow::SpeedSample(sample.clone()));
        tracked.push(sample, now_ms, self.0.half_life);
    }

    /// Reads the resets made since the last read, at most every
    /// [`RESET_POLL_MS`], and forgets the samples they removed.
    fn sync_resets(&self, now_ms: u64) {
        let mut resets = lock(&self.0.resets);
        if resets
            .polled_at_ms
            .is_some_and(|polled| now_ms.saturating_sub(polled) < RESET_POLL_MS)
        {
            return;
        }
        resets.polled_at_ms = Some(now_ms);
        let read = || -> Result<Vec<SpeedReset>, SessionError> {
            match SpeedSamples::open_read_only(&self.0.state_dir)? {
                Some(store) => store.resets_after(resets.generation),
                None => Ok(Vec::new()),
            }
        };
        let fresh = match read() {
            Ok(fresh) if fresh.is_empty() => return,
            Ok(fresh) => fresh,
            Err(error) => {
                tracing::debug!(%error, "speed resets unreadable; checking again later");
                return;
            }
        };
        for reset in fresh {
            resets.apply(reset);
        }
        let tracked: Vec<(SpeedEndpoint, Arc<Mutex<Tracked>>)> = lock(&self.0.endpoints)
            .iter()
            .map(|(endpoint, tracked)| (endpoint.clone(), Arc::clone(tracked)))
            .collect();
        for (key, tracked) in tracked {
            if let Some(cutoff) = resets.cutoff(&key) {
                lock(&tracked).forget_until(cutoff, now_ms, self.0.half_life);
            }
        }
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

/// A stored endpoint and its fit.
pub struct StoredSpeed {
    pub stored: StoredEndpoint,
    pub speed: EndpointSpeed,
}

/// Every stored endpoint as `fit` fits it from its own samples, then as a
/// process would answer it now: one without responses of its own borrows a
/// prior from the others.
pub fn stored_speeds(
    store: &SpeedSamples,
    now_ms: u64,
    half_life: Duration,
    mut fit: impl FnMut(&StoredEndpoint) -> Result<EndpointSpeed, SessionError>,
) -> Result<Vec<StoredSpeed>, SessionError> {
    let mut fitted = store
        .endpoints()?
        .into_iter()
        .map(|stored| {
            Ok(StoredSpeed {
                speed: fit(&stored)?,
                stored,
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
            fit.speed = borrowed(&fit.stored.endpoint, &prior, now_ms, half_life);
        }
    }
    Ok(fitted)
}

/// `stored` fitted from its own newest samples alone.
pub fn fit_stored(
    store: &SpeedSamples,
    stored: &StoredEndpoint,
    now_ms: u64,
    half_life: Duration,
) -> Result<EndpointSpeed, SessionError> {
    Ok(summarize(
        &store.newest(stored.id, MAX_FIT_SAMPLES)?,
        now_ms,
        half_life,
        None,
    ))
}

/// `prior` standing in for `key`'s own samples. Only a chat endpoint
/// decodes: a decision reply arrives whole.
fn borrowed(key: &SpeedEndpoint, prior: &Theta, now_ms: u64, half_life: Duration) -> EndpointSpeed {
    EndpointSpeed {
        decodes: key.kind == EndpointKind::Chat,
        ..summarize(&[], now_ms, half_life, Some(prior))
    }
}

/// The stored form of a timed endpoint. The tier stays empty: a
/// provider account's quota health changes with time and says nothing of speed.
pub fn endpoint_key(endpoint: &TimedEndpoint) -> SpeedEndpoint {
    SpeedEndpoint {
        kind: EndpointKind::Chat,
        provider: endpoint.provider.clone(),
        origin: endpoint.origin.clone().unwrap_or_default(),
        tier: String::new(),
        model: endpoint.model.clone(),
        fast: endpoint.fast,
    }
}

fn sample_of(timing: &ResponseTiming, now_ms: u64) -> SpeedSample {
    let usage = timing.usage.unwrap_or_default();
    let mut flags = 0;
    if timing.heads > 1 {
        flags |= SAMPLE_RESENT;
    }
    if timing.prompt_progress {
        flags |= SAMPLE_PROMPT_PROGRESS;
    }
    SpeedSample {
        endpoint: endpoint_key(&timing.endpoint),
        recorded_at_ms: now_ms,
        purpose: timing.purpose.map(str::to_owned),
        effort: timing.effort.clone(),
        outcome: match timing.outcome {
            TimingOutcome::Completed => SampleOutcome::Completed,
            TimingOutcome::Errored => SampleOutcome::Errored,
            TimingOutcome::Cancelled => SampleOutcome::Cancelled,
        },
        flags,
        in_flight: timing.in_flight.max(1),
        head_us: timing.head.map(micros),
        first_event_us: timing.first_event.map(micros),
        first_content_us: timing.first_content.map(micros),
        first_visible_us: timing.first_visible.map(micros),
        last_content_us: timing.last_content.map(micros),
        done_us: micros(timing.done),
        content_events: timing.content_events,
        thinking_bytes: timing.thinking_bytes,
        input: usage.input,
        cache_read: usage.cache_read,
        cache_write: usage.cache_creation,
        output: usage.output,
        reasoning: usage.reasoning,
        predicted_ttft_us: None,
        predicted_total_us: None,
        visible_bytes: Some(timing.visible_bytes),
        responses: 1,
    }
}

pub(crate) fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

pub fn now_ms() -> u64 {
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

    use caudra_providers::{ResponseTiming, TimedEndpoint, TimingOutcome, TokenUsage};
    use caudra_storage::StateDir;
    use caudra_storage::deferred;
    use caudra_storage::speed_samples::{
        EndpointKind, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample, SpeedSamples,
    };
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        MAX_FIT_SAMPLES, RESET_POLL_MS, Request, SLOW_FLOOR, SLOW_WITHOUT_HISTORY, SpeedModels,
        SpeedStatus, StoredSpeed, THINNED_SAMPLES_PER_ENDPOINT, Tracked, endpoint_key, fit_stored,
        sample_of, stored_speeds,
    };

    const HALF_LIFE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
    const START_MS: u64 = 1_700_000_000_000;
    const SPACING_MS: u64 = 60_000;
    const RESPONSES: u64 = 40;
    const PROVIDER: &str = "provider";
    const MODEL: &str = "model";
    const OTHER_MODEL: &str = "other-model";
    const LONG_WAIT: Duration = Duration::from_secs(60);
    const PURPOSE: &str = "agent";
    const OVERHEAD_MS: u64 = 300;
    const PREFILL_US_PER_TOKEN: u64 = 250;
    const DECODE_MS_PER_TOKEN: u64 = 20;
    const REQUEST: Request = Request {
        uncached: 2_000,
        cached: 10_000,
        expected_output: 300,
        expected_reasoning: 0,
        concurrent: 0,
    };
    const VISIBLE_BYTES_PER_TOKEN: u64 = 4;

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        (temp, dir)
    }

    fn endpoint() -> TimedEndpoint {
        TimedEndpoint {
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
            first_visible: Some(first),
            last_content: Some(last),
            done: last,
            content_events: u32::try_from(output).unwrap(),
            thinking_bytes: 0,
            visible_bytes: output * VISIBLE_BYTES_PER_TOKEN,
            heads: 1,
            prompt_progress: false,
            in_flight: 1,
            usage: Some(TokenUsage {
                input,
                output,
                ..TokenUsage::default()
            }),
        }
    }

    /// `timing` as a provider that starts `delay` later answers.
    fn delayed(mut timing: ResponseTiming, delay: Duration) -> ResponseTiming {
        for mark in [
            &mut timing.first_event,
            &mut timing.first_content,
            &mut timing.first_visible,
            &mut timing.last_content,
        ] {
            *mark = mark.map(|at| at + delay);
        }
        timing.done += delay;
        timing
    }

    /// The decision reply that answered `timing`'s prompt whole.
    fn decision(timing: &ResponseTiming, now_ms: u64) -> SpeedSample {
        let mut sample = sample_of(timing, now_ms);
        let first = sample.first_content_us;
        sample.endpoint.kind = EndpointKind::Decision;
        sample.flags = SAMPLE_UNSTREAMED;
        sample.last_content_us = first;
        sample.done_us = first.unwrap();
        sample.content_events = 1;
        sample
    }

    /// `models` after timing [`RESPONSES`] responses, the newest at the
    /// returned time.
    fn observed(models: &SpeedModels) -> u64 {
        let mut now_ms = START_MS;
        for index in 0..RESPONSES {
            now_ms = START_MS + index * SPACING_MS;
            models.observe(sample_of(&timing(index), now_ms), now_ms);
        }
        now_ms
    }

    fn fitted(store: &SpeedSamples, now_ms: u64) -> Vec<StoredSpeed> {
        stored_speeds(store, now_ms, HALF_LIFE, |stored| {
            fit_stored(store, stored, now_ms, HALF_LIFE)
        })
        .unwrap()
    }

    #[test]
    fn chat_and_decision_replies_of_one_model_are_fitted_apart() {
        let (_temp, dir) = state();
        let models = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let mut now_ms = START_MS;
        for index in 0..RESPONSES {
            now_ms = START_MS + index * SPACING_MS;
            let timing = timing(index);
            models.observe(sample_of(&timing, now_ms), now_ms);
            models.observe(decision(&timing, now_ms), now_ms);
        }
        deferred::flush(&dir).unwrap();

        let store = SpeedSamples::open_read_only(&dir).unwrap().unwrap();
        let fitted = fitted(&store, now_ms);
        assert_eq!(fitted.len(), 2);
        let of = |kind: EndpointKind| {
            fitted
                .iter()
                .find(|fit| fit.stored.endpoint.kind == kind)
                .unwrap()
        };
        let (chat, decided) = (of(EndpointKind::Chat), of(EndpointKind::Decision));
        assert_eq!(chat.stored.endpoint.model, decided.stored.endpoint.model);
        assert_eq!(chat.stored.samples, RESPONSES);
        assert_eq!(decided.stored.samples, RESPONSES);
        assert!(chat.speed.decodes);
        assert!(chat.speed.reference_rates().unwrap().decode_tps.is_some());
        assert!(!decided.speed.decodes);
        assert_eq!(decided.speed.reference_rates().unwrap().decode_tps, None);
        let newest = &store.newest(decided.stored.id, 1).unwrap()[0];
        assert_eq!(newest.predicted_ttft_us, newest.predicted_total_us);
        assert!(newest.predicted_total_us.is_some());
    }

    #[test]
    fn a_restart_predicts_what_the_running_process_did() {
        let (_temp, dir) = state();
        let key = endpoint_key(&endpoint());
        let running = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let now_ms = observed(&running);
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

    #[test_case(Duration::ZERO, MODEL, SLOW_FLOOR, SLOW_FLOOR ; "a_fast_model_never_goes_below_the_floor")]
    #[test_case(LONG_WAIT, MODEL, LONG_WAIT, LONG_WAIT * 4 ; "a_model_that_usually_takes_long_gets_longer")]
    #[test_case(LONG_WAIT, OTHER_MODEL, SLOW_WITHOUT_HISTORY, SLOW_WITHOUT_HISTORY ; "a_model_never_timed")]
    fn a_wait_is_slow_by_what_its_model_usually_takes(
        delay: Duration,
        model: &str,
        least: Duration,
        most: Duration,
    ) {
        let (_temp, dir) = state();
        let running = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let mut now_ms = START_MS;
        for index in 0..RESPONSES {
            now_ms = START_MS + index * SPACING_MS;
            running.observe(sample_of(&delayed(timing(index), delay), now_ms), now_ms);
        }
        deferred::flush(&dir).unwrap();

        let slow_after = running.slow_after_at(PROVIDER, model, now_ms);
        assert!((least..=most).contains(&slow_after), "{slow_after:?}");
        let restarted = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        assert_eq!(restarted.slow_after_at(PROVIDER, model, now_ms), slow_after);
    }

    #[test_case(false ; "one_endpoint")]
    #[test_case(true ; "every_endpoint")]
    fn a_reset_elsewhere_reaches_a_running_process_and_its_held_samples(all: bool) {
        let (_temp, dir) = state();
        let key = endpoint_key(&endpoint());
        let running = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let mut now_ms = observed(&running);
        deferred::flush(&dir).unwrap();
        now_ms += SPACING_MS;
        running.observe(sample_of(&timing(RESPONSES), now_ms), now_ms);
        assert_eq!(running.speed_at(&key, now_ms).status, SpeedStatus::Measured);

        let store = SpeedSamples::open(&dir).unwrap();
        if all {
            store.reset_all(now_ms).unwrap();
        } else {
            store
                .reset(store.endpoints().unwrap()[0].id, now_ms)
                .unwrap();
        }
        deferred::flush(&dir).unwrap();
        assert!(store.endpoints().unwrap().is_empty());
        now_ms += RESET_POLL_MS;
        assert_eq!(running.speed_at(&key, now_ms).status, SpeedStatus::Unknown);
        assert_eq!(running.predict(&key, &REQUEST), None);

        running.observe(sample_of(&timing(0), now_ms), now_ms);
        deferred::flush(&dir).unwrap();
        let stored = store.endpoints().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].samples, 1);
        assert_eq!(tracked_samples(&running, &key), 1);
    }

    fn tracked_samples(models: &SpeedModels, key: &SpeedEndpoint) -> usize {
        super::lock(&models.tracked(key, START_MS)).samples.len()
    }

    #[test_case(None, false ; "a_failure_before_any_head")]
    #[test_case(Some(Duration::from_millis(OVERHEAD_MS)), true ; "a_failure_after_its_head")]
    fn a_failure_is_kept_only_once_the_server_answered(head: Option<Duration>, kept: bool) {
        let (_temp, dir) = state();
        let models = SpeedModels::new(dir.clone(), HALF_LIFE, true);
        let failed = ResponseTiming {
            outcome: TimingOutcome::Errored,
            head,
            first_event: None,
            first_content: None,
            first_visible: None,
            last_content: None,
            heads: u32::from(head.is_some()),
            usage: None,
            ..timing(0)
        };
        let sample = sample_of(&failed, START_MS);
        assert_eq!(sample.outcome, SampleOutcome::Errored);
        models.observe(sample, START_MS);
        deferred::flush(&dir).unwrap();

        let stored = SpeedSamples::open_read_only(&dir)
            .unwrap()
            .map(|store| store.endpoints().unwrap().len())
            .unwrap_or_default();
        assert_eq!(stored, usize::from(kept));
    }

    #[test]
    fn a_full_endpoint_merges_alike_samples_and_keeps_their_responses() {
        let sample = sample_of(&timing(0), START_MS);
        let full: Vec<SpeedSample> = (0..MAX_FIT_SAMPLES as u64)
            .map(|offset| SpeedSample {
                recorded_at_ms: START_MS + offset,
                ..sample.clone()
            })
            .collect();
        let now_ms = START_MS + MAX_FIT_SAMPLES as u64;
        let mut tracked = Tracked::loaded(full, now_ms, HALF_LIFE);

        tracked.push(
            SpeedSample {
                recorded_at_ms: now_ms,
                ..sample
            },
            now_ms,
            HALF_LIFE,
        );
        assert_eq!(tracked.samples.len(), THINNED_SAMPLES_PER_ENDPOINT);
        let responses: u64 = tracked
            .samples
            .iter()
            .map(|sample| u64::from(sample.responses))
            .sum();
        assert_eq!(responses, MAX_FIT_SAMPLES as u64 + 1);
        assert_eq!(tracked.samples.back().unwrap().recorded_at_ms, now_ms);
    }

    #[test]
    fn a_sample_keeps_how_many_requests_were_in_flight() {
        let sample = sample_of(
            &ResponseTiming {
                in_flight: 3,
                ..timing(0)
            },
            START_MS,
        );
        assert_eq!(sample.in_flight, 3);
    }
}
