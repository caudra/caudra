//! How fast an endpoint answers, as six rates fitted to its timed responses.
//!
//! A response of `u` uncached prompt tokens (fresh input and cache writes)
//! after `r` cached ones, which decodes `h` hidden reasoning tokens before its
//! first visible token and `n` tokens after it, is expected to take
//!
//! - until its first content: `o + c·u + d·u·(r + u/2)/1000 + e·r + a·h + b·h·(C + h/2)/1000`
//! - from its first to its last content: `(n - 1)·(a + b·(C + h + n/2)/1000)`
//!
//! where `C = u + r`: an overhead `o`, a cost per prefilled token `c` that
//! grows by `d` for every thousand tokens already in context, a cost per
//! cached token `e`, and a cost per decoded token `a` that grows by `b` for
//! every thousand tokens in context. Every rate is in seconds per token.
//!
//! The rates minimise the squared relative error of every observation, so a
//! ten-second answer counts as much as a one-second one, plus a pull toward a
//! prior that keeps a rate the data cannot tell apart near a plausible value.
//! Observations count less as they age, and Huber weights on the relative
//! residuals keep one odd response from moving the fit. Neither the rates at
//! the endpoint's usual context nor their growth go below zero. A stream that
//! delivers its content all at once times only its total, and a reply that
//! was never streamed, such as a decision's, times only its prompt work. A
//! request sent while others to the endpoint were in flight may have queued
//! behind them, so it is kept and shown but never fitted.

use std::cmp::Reverse;
use std::f64::consts::LN_2;
use std::time::Duration;

use caudra_storage::speed_samples::{
    SAMPLE_RESENT, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample,
};
use serde::Serialize;

pub const MAX_FIT_SAMPLES: usize = 2_000;
const PARAMETERS: usize = 6;
const OVERHEAD: usize = 0;
const PREFILL: usize = 1;
const PREFILL_CONTEXT: usize = 2;
const DECODE: usize = 4;
const DECODE_CONTEXT: usize = 5;
/// Each flat rate and the rate it grows by with context.
const CONTEXT_TERMS: [(usize, usize); 2] = [(PREFILL, PREFILL_CONTEXT), (DECODE, DECODE_CONTEXT)];
const BYTES_PER_TOKEN: u64 = 4;
const TOKENS_PER_THOUSAND: f64 = 1_000.0;
const MICROS_PER_SECOND: f64 = 1_000_000.0;
const MILLIS_PER_SECOND: f64 = 1_000.0;
/// Fewest tokens after the first content that time a decode rate.
const MIN_DECODE_TOKENS: u64 = 16;
/// Fewest tokens a response needs before it can tell a buffered stream.
const BUFFERED_MIN_TOKENS: u64 = 64;
const BUFFERED_MAX_EVENTS: u32 = 2;
/// Faster than this per token, the content arrived all at once.
const BUFFERED_MAX_MICROS_PER_TOKEN: f64 = 50.0;
/// Newest responses that decide whether an endpoint buffers.
const BUFFERED_WINDOW: usize = 20;
/// Newest responses whose prompt sizes give the reference context.
const REFERENCE_WINDOW: usize = 50;
/// Decoded tokens at which a decode observation counts half as much as a
/// first-content one.
const DECODE_HALF_TOKENS: f64 = 64.0;
/// A failed response's head times only the overhead, and loosely.
const HEAD_WEIGHT: f64 = 0.1;
/// Shorter observations are clock noise.
const MIN_OBSERVED_SECONDS: f64 = 0.001;
/// A generic hosted model: half a second to answer, 5,000 prefilled and
/// 50,000 cached tokens a second, 60 decoded tokens a second, and no
/// slowdown with context.
const GENERIC: [f64; PARAMETERS] = [0.5, 1.0 / 5_000.0, 0.0, 1.0 / 50_000.0, 1.0 / 60.0, 0.0];
/// How far each rate plausibly strays from the prior. The context terms
/// scale to a rate that doubles at 100,000 tokens of context.
const PRIOR_SCALES: [f64; PARAMETERS] = [
    0.5,
    1.0 / 5_000.0,
    1.0 / 500_000.0,
    1.0 / 50_000.0,
    1.0 / 60.0,
    1.0 / 6_000.0,
];
/// About how many fresh observations the prior is worth for each rate. The
/// context terms need less: the fit centres them on the reference context,
/// so responses of one size leave them at the prior anyway.
const PRIOR_STRENGTH: [f64; PARAMETERS] = [0.25, 0.25, 0.05, 0.25, 0.25, 0.05];
const HUBER_ROUNDS: usize = 3;
const HUBER_K: f64 = 1.345;
const MAD_TO_SIGMA: f64 = 1.4826;
/// Residual scale below which no observation is down-weighted.
const MIN_RESIDUAL_SCALE: f64 = 0.02;
/// An expected time below this share of the observed one counts as this
/// share, so a rate held at zero cannot blow an observation's weight up.
const MIN_EXPECTED_SHARE: f64 = 0.1;
/// Decayed responses below which an endpoint unused for a half-life is stale.
const STALE_EFFECTIVE: f64 = 2.0;
/// Effective responses at which confidence reaches one half.
const CONFIDENCE_HALF: f64 = 5.0;
const PRIOR_CONFIDENCE: f64 = 0.1;
/// Before any response, the total may be half or twice the estimate.
const PRIOR_LOG_SPREAD: f64 = LN_2;
const LOW_QUANTILE: f64 = 0.1;
const MEDIAN: f64 = 0.5;
const HIGH_QUANTILE: f64 = 0.9;
/// Fastest rate an estimate reports, ten million tokens a second.
const MIN_SECONDS_PER_TOKEN: f64 = 1e-7;
const COMPLETED: &str = "completed";
const ERRORED: &str = "errored";
const CANCELLED: &str = "cancelled";

/// Seconds per token, except `overhead` in seconds. The context terms add
/// their rate for every thousand tokens already in context.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Theta {
    pub overhead: f64,
    pub prefill: f64,
    pub prefill_context: f64,
    pub cached: f64,
    pub decode: f64,
    pub decode_context: f64,
}

impl Theta {
    fn to_array(&self) -> [f64; PARAMETERS] {
        [
            self.overhead,
            self.prefill,
            self.prefill_context,
            self.cached,
            self.decode,
            self.decode_context,
        ]
    }
}

impl From<[f64; PARAMETERS]> for Theta {
    fn from(
        [
            overhead,
            prefill,
            prefill_context,
            cached,
            decode,
            decode_context,
        ]: [f64; PARAMETERS],
    ) -> Self {
        Self {
            overhead,
            prefill,
            prefill_context,
            cached,
            decode,
            decode_context,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeedStatus {
    /// Nothing measured here or anywhere comparable.
    Unknown,
    /// Borrowed from the same model elsewhere or the provider's other models.
    Prior,
    /// Measured, but too long ago to trust much.
    Stale,
    Measured,
}

/// Tokens a second at one context size: what routing compares.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpeedEstimate {
    pub prefill_tps: f64,
    /// `None` for an endpoint whose replies never streamed.
    pub decode_tps: Option<f64>,
}

/// Factors on an estimated total between which the 10th and 90th
/// percentile of actual totals fall.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Spread {
    pub p10: f64,
    pub p90: f64,
}

impl Spread {
    fn prior() -> Self {
        Self::shrunk(0.0, 0.0, 0.0)
    }

    /// The residual quantiles, pulled toward the prior's halving and doubling
    /// as if the prior were one more response, so a handful of lucky
    /// responses never claims a tight spread.
    fn shrunk(low: f64, high: f64, effective: f64) -> Self {
        let pull =
            |quantile: f64, prior: f64| ((effective * quantile + prior) / (effective + 1.0)).exp();
        Self {
            p10: pull(low, -PRIOR_LOG_SPREAD),
            p90: pull(high, PRIOR_LOG_SPREAD),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EndpointSpeed {
    pub status: SpeedStatus,
    pub theta: Option<Theta>,
    /// From 0 to 1, rising with the effective responses.
    pub confidence: f64,
    /// Responses that timed a rate, each counted by its decay.
    pub effective_samples: f64,
    /// Most recent responses arrived all at once rather than streamed.
    pub buffered: bool,
    /// Some response streamed, so the decode rates are measured rather than
    /// the prior's.
    pub decodes: bool,
    pub spread: Option<Spread>,
    #[serde(skip)]
    pub newest_age: Option<Duration>,
    /// Median prompt tokens of the recent responses.
    pub reference_context: u64,
}

/// A request to estimate, in tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub uncached: u64,
    pub cached: u64,
    pub expected_output: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    pub ttft: Duration,
    pub total: Duration,
    pub p10_total: Duration,
    pub p90_total: Duration,
    pub confidence: f64,
    pub status: SpeedStatus,
}

/// What one stored response measured, read the way the fit reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplePoint {
    pub at_ms: u64,
    pub outcome: &'static str,
    pub purpose: Option<String>,
    pub effort: Option<String>,
    pub buffered: bool,
    /// Sent while others were in flight, so left out of the fit.
    pub in_flight: u32,
    pub uncached: u64,
    pub cached: u64,
    pub output: u64,
    /// Prompt tokens, uncached and cached.
    pub context: u64,
    pub ttft_s: Option<f64>,
    /// Tokens a second between the first and last content, for a streamed
    /// response long enough to time it.
    pub decode_tps: Option<f64>,
    /// Until the last content, or the end when nothing streamed.
    pub total_s: f64,
    pub predicted_total_s: Option<f64>,
}

pub fn sample_point(sample: &SpeedSample) -> SamplePoint {
    let shape = Shape::of(sample);
    let buffered = buffered(sample, &shape) == Some(true);
    let uncached = sample.input.saturating_add(sample.cache_write);
    let decode_tps = match (sample.first_content_us, sample.last_content_us) {
        (Some(first), Some(last))
            if !buffered
                && sample.outcome == SampleOutcome::Completed
                && shape.decoded as u64 >= MIN_DECODE_TOKENS
                && last > first =>
        {
            Some((shape.decoded - 1.0) * MICROS_PER_SECOND / (last - first) as f64)
        }
        _ => None,
    };
    SamplePoint {
        at_ms: sample.recorded_at_ms,
        outcome: match sample.outcome {
            SampleOutcome::Completed => COMPLETED,
            SampleOutcome::Errored => ERRORED,
            SampleOutcome::Cancelled => CANCELLED,
        },
        purpose: sample.purpose.clone(),
        effort: sample.effort.clone(),
        buffered,
        in_flight: sample.in_flight,
        uncached,
        cached: sample.cache_read,
        output: sample.output,
        context: uncached.saturating_add(sample.cache_read),
        ttft_s: sample.first_content_us.map(micros_to_seconds),
        decode_tps,
        total_s: micros_to_seconds(sample.last_content_us.unwrap_or(sample.done_us)),
        predicted_total_s: sample.predicted_total_us.map(micros_to_seconds),
    }
}

impl EndpointSpeed {
    fn unknown(newest_age: Option<Duration>) -> Self {
        Self {
            status: SpeedStatus::Unknown,
            theta: None,
            confidence: 0.0,
            effective_samples: 0.0,
            buffered: false,
            decodes: false,
            spread: None,
            newest_age,
            reference_context: 0,
        }
    }

    pub fn rates_at(&self, context_tokens: u64) -> Option<SpeedEstimate> {
        let theta = self.theta.as_ref()?;
        let thousands = context_tokens as f64 / TOKENS_PER_THOUSAND;
        let rate =
            |flat: f64, growth: f64| 1.0 / (flat + growth * thousands).max(MIN_SECONDS_PER_TOKEN);
        Some(SpeedEstimate {
            prefill_tps: rate(theta.prefill, theta.prefill_context),
            decode_tps: self
                .decodes
                .then(|| rate(theta.decode, theta.decode_context)),
        })
    }

    pub fn predict(&self, request: &Request) -> Option<Prediction> {
        let theta = self.theta.as_ref()?.to_array();
        let shape = Shape {
            uncached: request.uncached as f64,
            cached: request.cached as f64,
            hidden: 0.0,
            decoded: request.expected_output as f64,
        };
        let ttft = dot(&shape.first_content_row(), &theta).max(0.0);
        let total = ttft + dot(&shape.decode_row(shape.decoded), &theta).max(0.0);
        let spread = self.spread.clone().unwrap_or_else(Spread::prior);
        Some(Prediction {
            ttft: seconds(ttft),
            total: seconds(total),
            p10_total: seconds(total * spread.p10),
            p90_total: seconds(total * spread.p90),
            confidence: self.confidence,
            status: self.status,
        })
    }
}

/// The speed of one endpoint from its own responses, any order, at `now_ms`.
/// `prior` is a comparable endpoint's rates: the fit leans on it where its
/// own responses say little, and it stands in when there are none.
pub fn summarize(
    samples: &[SpeedSample],
    now_ms: u64,
    half_life: Duration,
    prior: Option<&Theta>,
) -> EndpointSpeed {
    let mut newest_first: Vec<&SpeedSample> = samples.iter().collect();
    newest_first.sort_by_key(|sample| Reverse(sample.recorded_at_ms));
    newest_first.truncate(MAX_FIT_SAMPLES);
    let newest_age = newest_first
        .first()
        .map(|sample| Duration::from_millis(now_ms.saturating_sub(sample.recorded_at_ms)));
    let decodes = newest_first.iter().any(|sample| !unstreamed(sample));
    newest_first.retain(|sample| sample.in_flight <= 1);
    let half_life_ms = half_life.as_secs_f64() * MILLIS_PER_SECOND;
    let decays: Vec<f64> = newest_first
        .iter()
        .map(|sample| {
            let age_ms = now_ms.saturating_sub(sample.recorded_at_ms) as f64;
            (-age_ms / half_life_ms).exp2()
        })
        .collect();
    let reference_context = reference_context(&newest_first);
    let pivot = reference_context as f64 / TOKENS_PER_THOUSAND;
    let mut observations = Vec::with_capacity(newest_first.len() * 2);
    let mut timed = 0usize;
    let mut effective = 0.0;
    for (sample, decay) in newest_first.iter().zip(&decays) {
        if observe(sample, *decay, pivot, &mut observations) {
            timed += 1;
            effective += decay;
        }
    }
    if timed == 0 {
        return match prior {
            Some(prior) => EndpointSpeed {
                status: SpeedStatus::Prior,
                theta: Some(prior.clone()),
                confidence: PRIOR_CONFIDENCE,
                decodes,
                spread: Some(Spread::prior()),
                ..EndpointSpeed::unknown(newest_age)
            },
            None => EndpointSpeed {
                decodes,
                ..EndpointSpeed::unknown(newest_age)
            },
        };
    }
    let mut centered_prior = prior.map_or(GENERIC, Theta::to_array);
    for (flat, growth) in CONTEXT_TERMS {
        centered_prior[flat] += centered_prior[growth] * pivot;
    }
    let mut theta = fit(&observations, &centered_prior);
    for (flat, growth) in CONTEXT_TERMS {
        theta[flat] = (theta[flat] - theta[growth] * pivot).max(0.0);
    }
    let stale = effective < STALE_EFFECTIVE && newest_age.is_some_and(|age| age >= half_life);
    EndpointSpeed {
        status: if stale {
            SpeedStatus::Stale
        } else {
            SpeedStatus::Measured
        },
        confidence: effective / (effective + CONFIDENCE_HALF),
        effective_samples: effective,
        buffered: mostly_buffered(&newest_first),
        decodes,
        spread: Some(spread(&newest_first, &decays, &theta, effective)),
        newest_age,
        reference_context,
        theta: Some(Theta::from(theta)),
    }
}

/// The rates `target` may borrow before it has its own: the median of the
/// same model measured elsewhere, else of the provider's other models, only
/// ever of the same kind of endpoint.
pub fn prior_for(
    target: &SpeedEndpoint,
    others: &[(SpeedEndpoint, EndpointSpeed)],
) -> Option<Theta> {
    let measured = |same: &dyn Fn(&SpeedEndpoint) -> bool| -> Vec<[f64; PARAMETERS]> {
        others
            .iter()
            .filter(|(endpoint, speed)| {
                endpoint != target
                    && endpoint.kind == target.kind
                    && same(endpoint)
                    && matches!(speed.status, SpeedStatus::Measured | SpeedStatus::Stale)
            })
            .filter_map(|(_, speed)| speed.theta.as_ref().map(Theta::to_array))
            .collect()
    };
    let same_model = measured(&|endpoint| endpoint.model == target.model);
    let candidates = if same_model.is_empty() {
        measured(&|endpoint| endpoint.provider == target.provider)
    } else {
        same_model
    };
    if candidates.is_empty() {
        return None;
    }
    Some(Theta::from(std::array::from_fn(|parameter| {
        let mut values: Vec<f64> = candidates.iter().map(|theta| theta[parameter]).collect();
        median(&mut values)
    })))
}

/// Tokens of one response, by where in the stream they were spent.
struct Shape {
    uncached: f64,
    cached: f64,
    /// Reasoning decoded before the first content and never streamed.
    hidden: f64,
    /// Decoded from the first content on.
    decoded: f64,
}

impl Shape {
    fn of(sample: &SpeedSample) -> Self {
        let visible_thinking = sample.thinking_bytes / BYTES_PER_TOKEN;
        let hidden = sample
            .reasoning
            .saturating_sub(visible_thinking)
            .min(sample.output);
        Self {
            uncached: sample.input.saturating_add(sample.cache_write) as f64,
            cached: sample.cache_read as f64,
            hidden: hidden as f64,
            decoded: (sample.output - hidden) as f64,
        }
    }

    fn prompt(&self) -> f64 {
        self.uncached + self.cached
    }

    fn first_content_row(&self) -> [f64; PARAMETERS] {
        let Self {
            uncached,
            cached,
            hidden,
            ..
        } = *self;
        [
            1.0,
            uncached,
            uncached * (cached + uncached / 2.0) / TOKENS_PER_THOUSAND,
            cached,
            hidden,
            hidden * (self.prompt() + hidden / 2.0) / TOKENS_PER_THOUSAND,
        ]
    }

    /// `tokens` decoded after the first content.
    fn decode_row(&self, tokens: f64) -> [f64; PARAMETERS] {
        let context = self.prompt() + self.hidden + self.decoded / 2.0;
        let mut row = [0.0; PARAMETERS];
        row[DECODE] = tokens;
        row[DECODE_CONTEXT] = tokens * context / TOKENS_PER_THOUSAND;
        row
    }

    fn total_row(&self) -> [f64; PARAMETERS] {
        let decode = self.decode_row(self.decoded);
        let mut row = self.first_content_row();
        for (cell, add) in row.iter_mut().zip(decode) {
            *cell += add;
        }
        row
    }
}

/// One timed span, with the weight its information and age give it. Its row
/// is centred, as [`observe`] says.
struct Observation {
    row: [f64; PARAMETERS],
    seconds: f64,
    weight: f64,
}

/// Whether the content arrived all at once; `None` when the response cannot
/// tell.
fn buffered(sample: &SpeedSample, shape: &Shape) -> Option<bool> {
    let (Some(first), Some(last)) = (sample.first_content_us, sample.last_content_us) else {
        return None;
    };
    if sample.outcome != SampleOutcome::Completed
        || unstreamed(sample)
        || (shape.decoded as u64) < BUFFERED_MIN_TOKENS
    {
        return None;
    }
    let micros_per_token = last.saturating_sub(first) as f64 / shape.decoded;
    Some(
        sample.content_events <= BUFFERED_MAX_EVENTS
            || micros_per_token < BUFFERED_MAX_MICROS_PER_TOKEN,
    )
}

/// Adds what `sample` timed and reports whether it timed a rate, not only
/// the overhead.
///
/// The rows are centred on the context `pivot`, in thousands of tokens: the
/// fit solves for the flat rates at that context, which responses of one
/// size alone pin, so the growth terms stay near their prior unless
/// responses of other sizes say otherwise.
///
/// Every observation is a relative error, so one is worth about the same at
/// any length. A first-content time counts once: its error is the network and
/// queueing jitter of one request. A decode span averages the jitter of every
/// token in it, so it counts more the more tokens it spans, up to once.
fn observe(
    sample: &SpeedSample,
    decay: f64,
    pivot: f64,
    observations: &mut Vec<Observation>,
) -> bool {
    let mut push = |mut row: [f64; PARAMETERS], micros: u64, weight: f64| {
        let seconds = micros_to_seconds(micros);
        if seconds >= MIN_OBSERVED_SECONDS {
            for (flat, growth) in CONTEXT_TERMS {
                row[growth] -= row[flat] * pivot;
            }
            observations.push(Observation {
                row,
                seconds,
                weight: weight * decay,
            });
            return true;
        }
        false
    };
    if sample.outcome != SampleOutcome::Completed {
        if let Some(head) = sample.head_us {
            let mut row = [0.0; PARAMETERS];
            row[OVERHEAD] = 1.0;
            push(row, head, HEAD_WEIGHT);
        }
        return false;
    }
    let Some(first) = sample.first_content_us else {
        return false;
    };
    if sample.flags & SAMPLE_RESENT != 0 {
        return false;
    }
    let shape = Shape::of(sample);
    if unstreamed(sample) {
        return push(shape.first_content_row(), sample.done_us, 1.0);
    }
    if buffered(sample, &shape) == Some(true) {
        return push(
            shape.total_row(),
            sample.last_content_us.unwrap_or(sample.done_us),
            1.0,
        );
    }
    let mut timed = push(shape.first_content_row(), first, 1.0);
    if let Some(last) = sample.last_content_us
        && shape.decoded as u64 >= MIN_DECODE_TOKENS
    {
        let spans = shape.decoded - 1.0;
        timed |= push(
            shape.decode_row(spans),
            last.saturating_sub(first),
            shape.decoded / (shape.decoded + DECODE_HALF_TOKENS),
        );
    }
    timed
}

/// How one observation weighs in a round of the fit.
#[derive(Clone)]
struct Reweight {
    /// The time the fit expects, which residuals are relative to.
    expected: f64,
    /// The Huber weight of the residual.
    robust: f64,
}

/// Iteratively reweighted least squares. Residuals are relative to the time
/// the previous round expected, the prior's in the first, as a gamma GLM's
/// are, so neither a fast nor a slow observation counts for more than the
/// other, and Huber weights on
/// them keep one odd response from moving the rates.
fn fit(observations: &[Observation], prior: &[f64; PARAMETERS]) -> [f64; PARAMETERS] {
    let mut reweights: Vec<Reweight> = observations
        .iter()
        .map(|observation| Reweight {
            expected: expected(observation, prior),
            robust: 1.0,
        })
        .collect();
    let mut theta = solve_nonnegative(observations, &reweights, prior);
    for _ in 0..HUBER_ROUNDS {
        let residuals: Vec<f64> = observations
            .iter()
            .zip(&mut reweights)
            .map(|(observation, reweight)| {
                reweight.expected = expected(observation, &theta);
                observation.seconds / reweight.expected - 1.0
            })
            .collect();
        let mut magnitudes: Vec<(f64, f64)> = residuals
            .iter()
            .zip(observations)
            .map(|(residual, observation)| (residual.abs(), observation.weight))
            .collect();
        let [typical] = weighted_quantiles(&mut magnitudes, [MEDIAN]);
        let scale = (MAD_TO_SIGMA * typical).max(MIN_RESIDUAL_SCALE);
        for (reweight, residual) in reweights.iter_mut().zip(&residuals) {
            reweight.robust = (HUBER_K * scale / residual.abs()).min(1.0);
        }
        theta = solve_nonnegative(observations, &reweights, prior);
    }
    theta
}

fn expected(observation: &Observation, theta: &[f64; PARAMETERS]) -> f64 {
    dot(&observation.row, theta).max(observation.seconds * MIN_EXPECTED_SHARE)
}

/// Active set: holds the most negative rate at zero and solves again until
/// none is negative.
fn solve_nonnegative(
    observations: &[Observation],
    reweights: &[Reweight],
    prior: &[f64; PARAMETERS],
) -> [f64; PARAMETERS] {
    let mut free = [true; PARAMETERS];
    loop {
        let Some(theta) = solve(observations, reweights, prior, &free) else {
            return *prior;
        };
        let most_negative = (0..PARAMETERS)
            .filter(|&parameter| free[parameter] && theta[parameter] < 0.0)
            .min_by(|&a, &b| theta[a].total_cmp(&theta[b]));
        match most_negative {
            Some(parameter) => free[parameter] = false,
            None => return theta,
        }
    }
}

/// Minimises `Σ w·((y - x·θ)/μ)² + Σ λ·(θ - θ₀)²` over the free rates, the
/// others held at zero, through Jacobi-scaled normal equations.
fn solve(
    observations: &[Observation],
    reweights: &[Reweight],
    prior: &[f64; PARAMETERS],
    free: &[bool; PARAMETERS],
) -> Option<[f64; PARAMETERS]> {
    let mut normal = [[0.0; PARAMETERS]; PARAMETERS];
    let mut target = [0.0; PARAMETERS];
    for (observation, reweight) in observations.iter().zip(reweights) {
        let weight = observation.weight * reweight.robust;
        let scaled = observation.row.map(|cell| cell / reweight.expected);
        let observed = observation.seconds / reweight.expected;
        for (row, (normal_row, target)) in scaled.iter().zip(normal.iter_mut().zip(&mut target)) {
            *target += weight * row * observed;
            for (cell, column) in normal_row.iter_mut().zip(&scaled) {
                *cell += weight * row * column;
            }
        }
    }
    for parameter in 0..PARAMETERS {
        let precision = PRIOR_STRENGTH[parameter] / PRIOR_SCALES[parameter].powi(2);
        normal[parameter][parameter] += precision;
        target[parameter] += precision * prior[parameter];
        if !free[parameter] {
            for other in 0..PARAMETERS {
                normal[parameter][other] = 0.0;
                normal[other][parameter] = 0.0;
            }
            normal[parameter][parameter] = 1.0;
            target[parameter] = 0.0;
        }
    }
    let scale: [f64; PARAMETERS] =
        std::array::from_fn(|parameter| normal[parameter][parameter].sqrt().recip());
    for (row, (normal_row, target)) in normal.iter_mut().zip(&mut target).enumerate() {
        *target *= scale[row];
        for (column, cell) in normal_row.iter_mut().enumerate() {
            *cell *= scale[row] * scale[column];
        }
    }
    let solution = cholesky_solve(normal, target)?;
    Some(std::array::from_fn(|parameter| {
        solution[parameter] * scale[parameter]
    }))
}

fn cholesky_solve(
    mut matrix: [[f64; PARAMETERS]; PARAMETERS],
    mut vector: [f64; PARAMETERS],
) -> Option<[f64; PARAMETERS]> {
    for column in 0..PARAMETERS {
        let pivot = matrix[column];
        let diagonal = pivot[column] - pivot[..column].iter().map(|cell| cell * cell).sum::<f64>();
        if !diagonal.is_finite() || diagonal <= 0.0 {
            return None;
        }
        let root = diagonal.sqrt();
        matrix[column][column] = root;
        for row in matrix.iter_mut().skip(column + 1) {
            let inner: f64 = row[..column]
                .iter()
                .zip(&pivot[..column])
                .map(|(a, b)| a * b)
                .sum();
            row[column] = (row[column] - inner) / root;
        }
    }
    for row in 0..PARAMETERS {
        let inner: f64 = matrix[row][..row]
            .iter()
            .zip(&vector[..row])
            .map(|(a, b)| a * b)
            .sum();
        vector[row] = (vector[row] - inner) / matrix[row][row];
    }
    for row in (0..PARAMETERS).rev() {
        let inner: f64 = (row + 1..PARAMETERS)
            .map(|below| matrix[below][row] * vector[below])
            .sum();
        vector[row] = (vector[row] - inner) / matrix[row][row];
    }
    Some(vector)
}

fn unstreamed(sample: &SpeedSample) -> bool {
    sample.flags & SAMPLE_UNSTREAMED != 0
}

fn mostly_buffered(newest_first: &[&SpeedSample]) -> bool {
    let (buffered, told) = newest_first
        .iter()
        .filter_map(|sample| buffered(sample, &Shape::of(sample)))
        .take(BUFFERED_WINDOW)
        .fold((0usize, 0usize), |(buffered, told), is_buffered| {
            (buffered + usize::from(is_buffered), told + 1)
        });
    buffered * 2 > told
}

fn reference_context(newest_first: &[&SpeedSample]) -> u64 {
    let mut prompts: Vec<f64> = newest_first
        .iter()
        .filter(|sample| sample.outcome == SampleOutcome::Completed)
        .take(REFERENCE_WINDOW)
        .map(|sample| Shape::of(sample).prompt())
        .collect();
    if prompts.is_empty() {
        return 0;
    }
    median(&mut prompts).round() as u64
}

/// How far actual totals strayed from the fitted ones, as decay-weighted
/// quantiles of their log ratio.
fn spread(
    newest_first: &[&SpeedSample],
    decays: &[f64],
    theta: &[f64; PARAMETERS],
    effective: f64,
) -> Spread {
    let mut ratios: Vec<(f64, f64)> = newest_first
        .iter()
        .zip(decays)
        .filter(|(sample, _)| {
            sample.outcome == SampleOutcome::Completed && sample.first_content_us.is_some()
        })
        .filter_map(|(sample, decay)| {
            let shape = Shape::of(sample);
            let (actual, row) = if unstreamed(sample) {
                (sample.done_us, shape.first_content_row())
            } else {
                (
                    sample.last_content_us.unwrap_or(sample.done_us),
                    shape.total_row(),
                )
            };
            let actual = micros_to_seconds(actual);
            let predicted = dot(&row, theta);
            (actual >= MIN_OBSERVED_SECONDS && predicted > 0.0)
                .then(|| ((actual / predicted).ln(), *decay))
        })
        .collect();
    if ratios.is_empty() {
        return Spread::prior();
    }
    let [low, high] = weighted_quantiles(&mut ratios, [LOW_QUANTILE, HIGH_QUANTILE]);
    Spread::shrunk(low, high, effective)
}

/// Quantiles of `(value, weight)` pairs at each share of the total weight.
fn weighted_quantiles<const N: usize>(pairs: &mut [(f64, f64)], shares: [f64; N]) -> [f64; N] {
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: f64 = pairs.iter().map(|(_, weight)| weight).sum();
    shares.map(|share| {
        let mut seen = 0.0;
        pairs
            .iter()
            .find(|(_, weight)| {
                seen += weight;
                seen >= share * total
            })
            .map_or(0.0, |(value, _)| *value)
    })
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    match values.len() {
        0 => 0.0,
        length if length % 2 == 0 => (values[middle - 1] + values[middle]) / 2.0,
        _ => values[middle],
    }
}

fn dot(row: &[f64; PARAMETERS], theta: &[f64; PARAMETERS]) -> f64 {
    row.iter().zip(theta).map(|(a, b)| a * b).sum()
}

fn micros_to_seconds(micros: u64) -> f64 {
    micros as f64 / MICROS_PER_SECOND
}

fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.max(0.0)).unwrap_or(Duration::MAX)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;
    use std::time::Duration;

    use caudra_storage::speed_samples::{
        EndpointKind, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample,
    };
    use test_case::test_case;

    use super::{
        DECODE, DECODE_CONTEXT, EndpointSpeed, GENERIC, MICROS_PER_SECOND, OVERHEAD, PARAMETERS,
        PREFILL, Request, Shape, SpeedStatus, Theta, dot, prior_for, sample_point, summarize,
    };

    const HALF_LIFE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
    const HOUR_MS: u64 = 60 * 60 * 1_000;
    const NOW_MS: u64 = 1_000 * 24 * HOUR_MS;
    const SPACING_MS: u64 = HOUR_MS / 2;
    const SEED: u64 = 0x5eed;
    /// Log-normal jitter on every timed span.
    const JITTER: f64 = 0.05;
    const CACHED: usize = 3;
    /// 0.4 s to answer, 4,000 prefilled and 40,000 cached tokens a second,
    /// 50 decoded tokens a second.
    const TRUTH: [f64; PARAMETERS] = [0.4, 1.0 / 4_000.0, 0.0, 1.0 / 40_000.0, 1.0 / 50.0, 0.0];
    const STEADY: usize = 200;
    /// A pause no decode rate explains, after too few tokens to time one.
    const STALL_US: u64 = 10_000_000;
    const FEW: usize = 5;
    /// A wait behind other requests that no rate explains.
    const QUEUED_US: u64 = 5_000_000;
    const QUEUED_IN_FLIGHT: u32 = 4;
    const PROVIDER: &str = "provider";
    const MODEL: &str = "model";
    const OTHER: &str = "other";

    /// SplitMix64, so every run draws the same responses.
    struct Noise(u64);

    impl Noise {
        fn unit(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }

        fn between(&mut self, low: f64, high: f64) -> u64 {
            (low + (high - low) * self.unit()).round() as u64
        }

        fn jitter(&mut self, sigma: f64) -> f64 {
            let normal = (-2.0 * (1.0 - self.unit()).ln()).sqrt() * (TAU * self.unit()).cos();
            (sigma * normal).exp()
        }
    }

    struct Endpoint {
        truth: [f64; PARAMETERS],
        jitter: f64,
        noise: Noise,
    }

    struct Tokens {
        uncached: (f64, f64),
        cached: (f64, f64),
        decoded: (f64, f64),
        hidden: (f64, f64),
    }

    const TYPICAL: Tokens = Tokens {
        uncached: (500.0, 20_000.0),
        cached: (0.0, 100_000.0),
        decoded: (50.0, 2_000.0),
        hidden: (0.0, 0.0),
    };

    /// A decision: a short prompt and a handful of answer tokens.
    const DECISION: Tokens = Tokens {
        uncached: (200.0, 4_000.0),
        cached: (0.0, 20_000.0),
        decoded: (1.0, 20.0),
        hidden: (0.0, 0.0),
    };

    impl Endpoint {
        fn new(truth: [f64; PARAMETERS]) -> Self {
            Self {
                truth,
                jitter: JITTER,
                noise: Noise(SEED),
            }
        }

        fn exact(truth: [f64; PARAMETERS]) -> Self {
            Self {
                jitter: 0.0,
                ..Self::new(truth)
            }
        }

        fn response(&mut self, tokens: &Tokens, at_ms: u64) -> SpeedSample {
            let mut draw = |(low, high)| self.noise.between(low, high);
            let (uncached, cached, decoded, hidden) = (
                draw(tokens.uncached),
                draw(tokens.cached),
                draw(tokens.decoded),
                draw(tokens.hidden),
            );
            let shape = Shape {
                uncached: uncached as f64,
                cached: cached as f64,
                hidden: hidden as f64,
                decoded: decoded as f64,
            };
            let ttft =
                dot(&shape.first_content_row(), &self.truth) * self.noise.jitter(self.jitter);
            let decode = dot(&shape.decode_row(shape.decoded - 1.0), &self.truth)
                * self.noise.jitter(self.jitter);
            let first = micros(ttft);
            let last = first + micros(decode);
            SpeedSample {
                endpoint: endpoint(MODEL),
                recorded_at_ms: at_ms,
                purpose: None,
                effort: None,
                outcome: SampleOutcome::Completed,
                flags: 0,
                in_flight: 1,
                head_us: Some(micros(self.truth[0])),
                first_event_us: Some(first),
                first_content_us: Some(first),
                last_content_us: Some(last),
                done_us: last,
                content_events: u32::try_from(decoded).unwrap(),
                thinking_bytes: 0,
                input: uncached,
                cache_read: cached,
                cache_write: 0,
                output: decoded + hidden,
                reasoning: hidden,
                predicted_ttft_us: None,
                predicted_total_us: None,
            }
        }

        /// `count` responses, the newest at `newest_ms`.
        fn history(&mut self, tokens: &Tokens, count: usize, newest_ms: u64) -> Vec<SpeedSample> {
            (0..count as u64)
                .rev()
                .map(|older| self.response(tokens, newest_ms - older * SPACING_MS))
                .collect()
        }
    }

    fn endpoint(model: &str) -> SpeedEndpoint {
        SpeedEndpoint {
            kind: EndpointKind::Chat,
            provider: PROVIDER.into(),
            origin: String::new(),
            tier: String::new(),
            model: model.into(),
            fast: false,
        }
    }

    /// `sample` as a decision reply: read whole once its prompt was done.
    fn unstreamed(mut sample: SpeedSample) -> SpeedSample {
        let first = sample.first_content_us.unwrap();
        sample.endpoint.kind = EndpointKind::Decision;
        sample.flags = SAMPLE_UNSTREAMED;
        sample.last_content_us = Some(first);
        sample.done_us = first;
        sample.content_events = 1;
        sample
    }

    fn measured(key: SpeedEndpoint, rates: [f64; PARAMETERS]) -> (SpeedEndpoint, EndpointSpeed) {
        let speed = EndpointSpeed {
            status: SpeedStatus::Measured,
            theta: Some(Theta::from(rates)),
            ..summarize(&[], NOW_MS, HALF_LIFE, None)
        };
        (key, speed)
    }

    fn micros(seconds: f64) -> u64 {
        (seconds * MICROS_PER_SECOND).round() as u64
    }

    fn rates(samples: &[SpeedSample]) -> [f64; PARAMETERS] {
        theta(&summarize(samples, NOW_MS, HALF_LIFE, None))
    }

    fn theta(speed: &EndpointSpeed) -> [f64; PARAMETERS] {
        speed.theta.as_ref().unwrap().to_array()
    }

    fn error(estimate: f64, truth: f64) -> f64 {
        (estimate / truth - 1.0).abs()
    }

    fn width(speed: &EndpointSpeed) -> f64 {
        let spread = speed.spread.as_ref().unwrap();
        spread.p90 / spread.p10
    }

    #[test]
    fn a_steady_endpoint_converges_and_its_spread_narrows() {
        let mut endpoint = Endpoint::new(TRUTH);
        let few = summarize(
            &endpoint.history(&TYPICAL, FEW, NOW_MS),
            NOW_MS,
            HALF_LIFE,
            None,
        );
        let many = summarize(
            &endpoint.history(&TYPICAL, STEADY, NOW_MS),
            NOW_MS,
            HALF_LIFE,
            None,
        );

        let fitted = theta(&many);
        assert!(error(fitted[DECODE], TRUTH[DECODE]) < 0.05, "{fitted:?}");
        assert!(error(fitted[PREFILL], TRUTH[PREFILL]) < 0.05, "{fitted:?}");
        assert_eq!(many.status, SpeedStatus::Measured);
        assert!(width(&many) < width(&few));
        assert!(many.confidence > few.confidence);
    }

    /// After the endpoint turns twice as slow, `after` responses arrive half
    /// an hour apart, so 144 of them span two half-lives.
    #[test_case(144 ; "two_half_lives")]
    #[test_case(216 ; "three_half_lives")]
    fn a_slowdown_is_followed_within_half_lives(after: usize) {
        let changed_ms = NOW_MS - after as u64 * SPACING_MS;
        let mut samples = Endpoint::new(TRUTH).history(&TYPICAL, STEADY, changed_ms);
        let mut slower = TRUTH;
        slower[DECODE] *= 2.0;
        samples.extend(Endpoint::new(slower).history(&TYPICAL, after, NOW_MS));

        let speed = summarize(&samples, NOW_MS, HALF_LIFE, None);
        let decode = 1.0
            / speed
                .rates_at(speed.reference_context)
                .unwrap()
                .decode_tps
                .unwrap();
        assert!(error(decode, slower[DECODE]) < 0.1, "{decode}");
    }

    #[test]
    fn one_tenfold_outlier_barely_moves_the_rates() {
        let mut endpoint = Endpoint::new(TRUTH);
        let mut samples = endpoint.history(&TYPICAL, STEADY, NOW_MS);
        let clean = rates(&samples);
        let mut outlier = endpoint.response(&TYPICAL, NOW_MS);
        for offset in [&mut outlier.first_content_us, &mut outlier.last_content_us] {
            *offset = offset.map(|micros| micros * 10);
        }
        samples.push(outlier);

        let fitted = rates(&samples);
        assert!(error(fitted[DECODE], clean[DECODE]) < 0.1, "{fitted:?}");
        assert!(error(fitted[PREFILL], clean[PREFILL]) < 0.1, "{fitted:?}");
    }

    #[test]
    fn old_responses_leave_a_stale_estimate_near_the_prior() {
        let fresh = summarize(
            &Endpoint::new(TRUTH).history(&TYPICAL, STEADY, NOW_MS),
            NOW_MS,
            HALF_LIFE,
            None,
        );
        let long_ago = NOW_MS - 10 * HALF_LIFE.as_millis() as u64;
        let old = summarize(
            &Endpoint::new(TRUTH).history(&TYPICAL, STEADY, long_ago),
            NOW_MS,
            HALF_LIFE,
            None,
        );

        assert_eq!(old.status, SpeedStatus::Stale);
        assert!(old.confidence < fresh.confidence);
        let distance = |speed: &EndpointSpeed| (theta(speed)[DECODE] - GENERIC[DECODE]).abs();
        assert!(distance(&old) < distance(&fresh));
    }

    #[test_case(Tokens { uncached: (1_000.0, 10_000.0), cached: (40_000.0, 160_000.0), ..TYPICAL } ; "cache_heavy")]
    #[test_case(Tokens { hidden: (50.0, 500.0), ..TYPICAL } ; "hidden_reasoning")]
    fn time_spent_elsewhere_does_not_inflate_prefill(tokens: Tokens) {
        let fitted = rates(&Endpoint::new(TRUTH).history(&tokens, STEADY, NOW_MS));
        assert!(error(fitted[PREFILL], TRUTH[PREFILL]) < 0.1, "{fitted:?}");
        assert!(error(fitted[CACHED], TRUTH[CACHED]) < 0.2, "{fitted:?}");
    }

    #[test]
    fn a_buffered_endpoint_is_flagged_and_still_rated() {
        let mut samples = Endpoint::new(TRUTH).history(&TYPICAL, STEADY, NOW_MS);
        for sample in &mut samples {
            sample.first_content_us = sample.last_content_us;
            sample.content_events = 1;
        }

        let speed = summarize(&samples, NOW_MS, HALF_LIFE, None);
        assert!(speed.buffered);
        let rates = speed.rates_at(speed.reference_context).unwrap();
        assert!(
            rates
                .decode_tps
                .is_some_and(|tps| tps.is_finite() && tps > 0.0)
        );
        assert!(rates.prefill_tps.is_finite() && rates.prefill_tps > 0.0);
        assert!(sample_point(&samples[0]).buffered);
        assert_eq!(sample_point(&samples[0]).decode_tps, None);
    }

    #[test]
    fn failed_cancelled_and_tiny_responses_leave_the_rates_alone() {
        let mut samples = Endpoint::new(TRUTH).history(&TYPICAL, STEADY, NOW_MS);
        let clean = rates(&samples);
        let tiny = Tokens {
            decoded: (2.0, 12.0),
            ..TYPICAL
        };
        let others = Endpoint::exact(clean).history(&tiny, STEADY, NOW_MS);
        for (index, mut sample) in others.into_iter().enumerate() {
            match index % 3 {
                0 => sample.outcome = SampleOutcome::Errored,
                1 => {
                    sample.outcome = SampleOutcome::Cancelled;
                    sample.last_content_us = sample.first_content_us.map(|micros| micros + 1);
                    (sample.input, sample.cache_read, sample.output) = (0, 0, 0);
                }
                _ => {
                    sample.last_content_us = sample.first_content_us.map(|micros| micros + STALL_US)
                }
            }
            samples.push(sample);
        }

        let fitted = rates(&samples);
        assert!(
            error(fitted[DECODE], clean[DECODE]) < 0.01,
            "{fitted:?} {clean:?}"
        );
        assert!(
            error(fitted[PREFILL], clean[PREFILL]) < 0.01,
            "{fitted:?} {clean:?}"
        );
    }

    #[test]
    fn nothing_measured_is_unknown_unless_a_prior_stands_in() {
        let prior = Theta::from(TRUTH);
        assert_eq!(
            summarize(&[], NOW_MS, HALF_LIFE, None).status,
            SpeedStatus::Unknown
        );
        let borrowed = summarize(&[], NOW_MS, HALF_LIFE, Some(&prior));
        assert_eq!(borrowed.status, SpeedStatus::Prior);
        assert_eq!(borrowed.theta, Some(prior));
        assert!(
            borrowed
                .predict(&Request {
                    uncached: 1_000,
                    cached: 0,
                    expected_output: 100,
                })
                .is_some()
        );
    }

    #[test_case(MODEL, TRUTH[DECODE] ; "the_same_model_elsewhere_first")]
    #[test_case(OTHER, GENERIC[DECODE] ; "else_the_providers_other_models")]
    fn a_prior_comes_from_the_closest_measured_endpoint(elsewhere_model: &str, decode: f64) {
        let elsewhere = |model: &str, origin: &str, rates: [f64; PARAMETERS]| {
            let mut key = endpoint(model);
            key.origin = origin.into();
            measured(key, rates)
        };
        let target = endpoint(MODEL);
        let others = [
            elsewhere(elsewhere_model, OTHER, TRUTH),
            elsewhere(OTHER, OTHER, GENERIC),
            elsewhere(OTHER, PROVIDER, GENERIC),
        ];

        let prior = prior_for(&target, &others).unwrap();
        assert_eq!(prior.decode, decode);
    }

    #[test]
    fn chat_and_decision_endpoints_never_lend_each_other_a_prior() {
        let chat = endpoint(MODEL);
        let mut decision = endpoint(MODEL);
        decision.kind = EndpointKind::Decision;
        let mut other_decision = decision.clone();
        other_decision.origin = OTHER.into();

        assert_eq!(prior_for(&decision, &[measured(chat.clone(), TRUTH)]), None);
        assert_eq!(prior_for(&chat, &[measured(decision.clone(), TRUTH)]), None);
        let prior = prior_for(
            &decision,
            &[measured(chat, GENERIC), measured(other_decision, TRUTH)],
        );
        assert_eq!(prior, Some(Theta::from(TRUTH)));
    }

    #[test]
    fn unstreamed_replies_fit_the_prompt_rates_and_no_decode() {
        let samples: Vec<SpeedSample> = Endpoint::new(TRUTH)
            .history(&DECISION, STEADY, NOW_MS)
            .into_iter()
            .map(unstreamed)
            .collect();

        let speed = summarize(&samples, NOW_MS, HALF_LIFE, None);
        let fitted = theta(&speed);
        for parameter in [OVERHEAD, PREFILL, CACHED] {
            assert!(
                error(fitted[parameter], TRUTH[parameter]) < 0.1,
                "{parameter}: {fitted:?}"
            );
        }
        assert_eq!(speed.status, SpeedStatus::Measured);
        assert!(!speed.decodes);
        assert_eq!(
            speed.rates_at(speed.reference_context).unwrap().decode_tps,
            None
        );
        let point = sample_point(&samples[0]);
        assert!(!point.buffered);
        assert_eq!(point.decode_tps, None);
    }

    #[test]
    fn requests_sent_behind_others_never_inflate_prefill() {
        let mut samples = Endpoint::new(TRUTH).history(&TYPICAL, STEADY, NOW_MS);
        let clean = rates(&samples);
        let queued = Endpoint::new(TRUTH)
            .history(&TYPICAL, STEADY, NOW_MS)
            .into_iter()
            .map(|mut sample| {
                sample.in_flight = QUEUED_IN_FLIGHT;
                for offset in [&mut sample.first_content_us, &mut sample.last_content_us] {
                    *offset = offset.map(|micros| micros + QUEUED_US);
                }
                sample.done_us += QUEUED_US;
                sample
            });
        samples.extend(queued);

        let fitted = rates(&samples);
        assert!(error(fitted[PREFILL], clean[PREFILL]) < 0.001, "{fitted:?}");
        assert!(
            error(fitted[OVERHEAD], clean[OVERHEAD]) < 0.001,
            "{fitted:?}"
        );
        let point = sample_point(samples.last().unwrap());
        assert_eq!(point.in_flight, QUEUED_IN_FLIGHT);
    }

    #[test]
    fn decode_slowing_with_context_is_recovered() {
        let mut truth = TRUTH;
        truth[DECODE_CONTEXT] = TRUTH[DECODE] / 50.0;
        let tokens = Tokens {
            cached: (0.0, 120_000.0),
            ..TYPICAL
        };
        let speed = summarize(
            &Endpoint::new(truth).history(&tokens, STEADY, NOW_MS),
            NOW_MS,
            HALF_LIFE,
            None,
        );
        let fitted = theta(&speed);
        assert!(
            error(fitted[DECODE_CONTEXT], truth[DECODE_CONTEXT]) < 0.2,
            "{fitted:?}"
        );

        let far = 4 * speed.reference_context;
        let actual = truth[DECODE] + truth[DECODE_CONTEXT] * far as f64 / 1_000.0;
        let decode_at = |context: u64| 1.0 / speed.rates_at(context).unwrap().decode_tps.unwrap();
        let with_context = decode_at(far);
        let flat = decode_at(speed.reference_context);
        assert!((with_context - actual).abs() < (flat - actual).abs());
    }
}
