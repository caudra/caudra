//! How fast an endpoint answers, as seven rates fitted to its timed responses.
//!
//! A response of `u` uncached prompt tokens (fresh input and cache writes)
//! after `r` cached ones, which decodes `h` hidden reasoning tokens before its
//! first visible token and `n` visible tokens from it on, is expected to take
//!
//! - until its first visible token: `o + c·u + d·u·(r + u/2)/1000 + e·r + g·h + b·h·(C + h/2)/1000`
//! - from its first to its last content: `(n - 1)·(a + b·(C + h + n/2)/1000)`
//!
//! where `C = u + r`: an overhead `o`, a cost per prefilled token `c` that
//! grows by `d` for every thousand tokens already in context, a cost per
//! cached token `e`, a cost per decoded token `a` that grows by `b` for every
//! thousand tokens in context, and a cost per hidden reasoning token `g` that
//! grows by `b` too. Every rate is in seconds per token. All reasoning a
//! response reports counts as hidden, even when the provider streamed a
//! summary of it: the summary is not what the model decoded. Hidden reasoning
//! has a rate of its own because a provider may count fewer reasoning tokens
//! than it decoded, or decode them apart from the answer: OpenAI's reasoning
//! models take several times as long per reported reasoning token as per
//! visible one, which a shared rate would push onto the prefill.
//!
//! The rates minimise the squared relative error of every observation, so a
//! ten-second answer counts as much as a one-second one, plus a pull toward a
//! prior that keeps a rate the data cannot tell apart near a plausible value.
//! Observations count less as they age, and Huber weights on the relative
//! residuals keep one odd response from moving the fit. No rate goes below
//! zero, so neither does any rate at any context.
//!
//! A stream that delivers its content all at once times only its total. A
//! reply that was never streamed, such as a decision's, times only its prompt
//! work: its handful of output tokens is decoded before it arrives, and that
//! time lands in the overhead. A failed or cancelled response times at most
//! the overhead, through its response head. A request sent while others to
//! the endpoint were in flight may have queued behind them, and one the
//! provider sent again mixes attempts, so both are kept and shown but never
//! fitted.

use std::cmp::Reverse;
use std::f64::consts::LN_2;
use std::time::Duration;

use caudra_storage::speed_samples::{
    MAX_SAMPLES_PER_ENDPOINT, SAMPLE_RESENT, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint,
    SpeedSample,
};
use serde::{Serialize, Serializer};

pub const MAX_FIT_SAMPLES: usize = MAX_SAMPLES_PER_ENDPOINT;
const PARAMETERS: usize = 7;
const OVERHEAD: usize = 0;
const PREFILL: usize = 1;
const PREFILL_CONTEXT: usize = 2;
const CACHED: usize = 3;
const DECODE: usize = 4;
const DECODE_CONTEXT: usize = 5;
const REASONING: usize = 6;
/// Each flat rate and the rate it grows by with context.
const CONTEXT_TERMS: [(usize, usize); 2] = [(PREFILL, PREFILL_CONTEXT), (DECODE, DECODE_CONTEXT)];
/// Every subset of the rates the fit may leave free.
const FREE_SETS: usize = 1 << PARAMETERS;
const TOKENS_PER_THOUSAND: f64 = 1_000.0;
const MICROS_PER_SECOND: f64 = 1_000_000.0;
const MILLIS_PER_SECOND: f64 = 1_000.0;
/// Fewest visible tokens that time a decode rate.
const MIN_DECODE_TOKENS: u64 = 16;
/// Fewest tokens a response needs before it can tell a buffered stream.
const BUFFERED_MIN_TOKENS: u64 = 64;
const BUFFERED_MAX_EVENTS: u32 = 2;
/// Faster than this per token, the content arrived all at once.
const BUFFERED_MAX_MICROS_PER_TOKEN: f64 = 50.0;
/// Newest responses that decide whether an endpoint buffers.
const BUFFERED_WINDOW: usize = 20;
/// Newest responses whose prompt and reasoning sizes give the reference
/// request.
const REFERENCE_WINDOW: usize = 50;
/// Decoded tokens at which a decode observation counts half as much as a
/// first-token one.
const DECODE_HALF_TOKENS: f64 = 64.0;
/// A failed response's head times only the overhead, and loosely.
const HEAD_WEIGHT: f64 = 0.1;
/// Shorter observations are clock noise.
const MIN_OBSERVED_SECONDS: f64 = 0.001;
/// A generic hosted model: half a second to answer, 5,000 prefilled and
/// 50,000 cached tokens a second, 60 decoded tokens a second, visible or
/// reasoning, and no slowdown with context.
const GENERIC: [f64; PARAMETERS] = [
    0.5,
    1.0 / 5_000.0,
    0.0,
    1.0 / 50_000.0,
    1.0 / 60.0,
    0.0,
    1.0 / 60.0,
];
/// How far each rate plausibly strays from the prior. The context terms
/// scale to a rate that doubles at 100,000 tokens of context. A reported
/// reasoning token may stand for several decoded ones, so its rate may stray
/// as far as ten a second.
const PRIOR_SCALES: [f64; PARAMETERS] = [
    0.5,
    1.0 / 5_000.0,
    1.0 / 500_000.0,
    1.0 / 50_000.0,
    1.0 / 60.0,
    1.0 / 6_000.0,
    1.0 / 10.0,
];
/// About how many fresh observations the prior is worth for each rate. The
/// flat rates are pulled at the reference context, which responses of one
/// size alone pin, so the context terms need less and stay near their prior
/// unless responses of other sizes say otherwise.
const PRIOR_STRENGTH: [f64; PARAMETERS] = [0.25, 0.25, 0.05, 0.25, 0.25, 0.05, 0.25];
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
/// The standard normal's 90th percentile: an 80% band reaches this many
/// standard deviations to each side.
const BAND_Z: f64 = 1.281_551_565_545;
const LOW_QUANTILE: f64 = 0.1;
const MEDIAN: f64 = 0.5;
const HIGH_QUANTILE: f64 = 0.9;
/// Fastest rate an estimate reports, ten million tokens a second.
const MIN_SECONDS_PER_TOKEN: f64 = 1e-7;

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
    /// Per hidden reasoning token, before the first visible one.
    pub reasoning: f64,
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
            self.reasoning,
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
            reasoning,
        ]: [f64; PARAMETERS],
    ) -> Self {
        Self {
            overhead,
            prefill,
            prefill_context,
            cached,
            decode,
            decode_context,
            reasoning,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedStatus {
    /// Nothing measured here or anywhere comparable.
    Unknown,
    /// Borrowed from the same model elsewhere or the provider's other models.
    Prior,
    /// Measured, but too long ago to trust much.
    Stale,
    Measured,
}

impl SpeedStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Prior => "prior",
            Self::Stale => "stale",
            Self::Measured => "measured",
        }
    }
}

impl Serialize for SpeedStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Tokens a second at one context size: what routing compares.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpeedEstimate {
    pub prefill_tps: f64,
    /// `None` for an endpoint none of whose responses timed decoding.
    pub decode_tps: Option<f64>,
}

/// Estimated factors on a predicted total between which the 10th and 90th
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

/// The rates' covariance, in the order of [`Theta`]'s fields.
pub type Covariance = [[f64; PARAMETERS]; PARAMETERS];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Interval {
    pub low: f64,
    pub high: f64,
}

/// 80% confidence intervals of the estimates at one context: where the
/// rates themselves likely lie, not where single responses fall.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bands {
    pub prefill_tps: Interval,
    pub decode_tps: Option<Interval>,
    pub overhead_s: Interval,
    pub ttft_s: Interval,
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
    /// Some response timed decoding, so the decode rates are measured rather
    /// than the prior's.
    pub decodes: bool,
    pub spread: Option<Spread>,
    /// How far the rates could stray: their residual variance, shrunk toward
    /// the prior's as the spread is, times the inverse of the fit's normal
    /// matrix. `None` until the endpoint's own responses time a rate.
    pub covariance: Option<Covariance>,
    /// Since the newest response that timed a rate.
    #[serde(skip)]
    pub newest_age: Option<Duration>,
    /// Median prompt tokens of the recent responses.
    pub reference_context: u64,
    /// Median hidden reasoning tokens of the recent responses.
    pub reference_reasoning: u64,
}

/// A request to estimate, in tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub uncached: u64,
    pub cached: u64,
    /// Visible tokens: text and tool calls.
    pub expected_output: u64,
    /// Reasoning decoded before the first visible token.
    pub expected_reasoning: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    /// Until the first visible token.
    pub ttft: Duration,
    /// Until the last token.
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
    pub outcome: SampleOutcome,
    pub purpose: Option<String>,
    pub effort: Option<String>,
    pub buffered: bool,
    /// Sent while others were in flight, so left out of the fit.
    pub in_flight: u32,
    pub uncached: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
    pub visible_span_s: Option<f64>,
    /// Prompt tokens, uncached and cached.
    pub context: u64,
    /// Tokens in context halfway through the visible output: where
    /// `decode_tps` was measured.
    pub decode_context: u64,
    /// Until the first visible token, unless the response hid how much it
    /// reasoned before it.
    pub ttft_s: Option<f64>,
    /// Tokens a second between the first visible and the last content, for
    /// a streamed response long enough to time it that reported its
    /// reasoning.
    pub decode_tps: Option<f64>,
    /// Until the last content, or the end when nothing streamed.
    pub total_s: f64,
    pub predicted_total_s: Option<f64>,
}

pub fn sample_point(sample: &SpeedSample) -> SamplePoint {
    let shape = Shape::of(sample);
    let buffered = buffered(sample, &shape) == Some(true);
    let visible = visible_start(sample).filter(|_| !reasoning_unreported(sample));
    let visible_span_s = match (visible, sample.last_content_us) {
        (Some(first), Some(last))
            if !buffered
                && sample.outcome == SampleOutcome::Completed
                && shape.decoded as u64 >= MIN_DECODE_TOKENS
                && last > first =>
        {
            Some(micros_to_seconds(last - first))
        }
        _ => None,
    };
    SamplePoint {
        at_ms: sample.recorded_at_ms,
        outcome: sample.outcome.clone(),
        purpose: sample.purpose.clone(),
        effort: sample.effort.clone(),
        buffered,
        in_flight: sample.in_flight,
        uncached: shape.uncached as u64,
        cached: sample.cache_read,
        output: sample.output,
        reasoning: sample.reasoning,
        visible_span_s,
        context: shape.prompt() as u64,
        decode_context: shape.decode_context().round() as u64,
        ttft_s: visible.map(micros_to_seconds),
        decode_tps: visible_span_s.map(|seconds| (shape.decoded - 1.0) / seconds),
        total_s: micros_to_seconds(sample.last_content_us.unwrap_or(sample.done_us)),
        predicted_total_s: sample.predicted_total_us.map(micros_to_seconds),
    }
}

impl EndpointSpeed {
    fn unknown() -> Self {
        Self {
            status: SpeedStatus::Unknown,
            theta: None,
            confidence: 0.0,
            effective_samples: 0.0,
            buffered: false,
            decodes: false,
            spread: None,
            covariance: None,
            newest_age: None,
            reference_context: 0,
            reference_reasoning: 0,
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

    pub fn reference_rates(&self) -> Option<SpeedEstimate> {
        self.rates_at(self.reference_context)
    }

    /// The bands at `context_tokens` of uncached prompt, the first token's
    /// after `reasoning_tokens` of hidden reasoning.
    pub fn bands_at(&self, context_tokens: u64, reasoning_tokens: u64) -> Option<Bands> {
        let thousands = context_tokens as f64 / TOKENS_PER_THOUSAND;
        let per_token = |flat: usize, growth: usize| {
            let mut row = [0.0; PARAMETERS];
            row[flat] = 1.0;
            row[growth] = thousands;
            self.seconds_band(&row).map(|seconds| Interval {
                low: 1.0 / seconds.high.max(MIN_SECONDS_PER_TOKEN),
                high: 1.0 / seconds.low.max(MIN_SECONDS_PER_TOKEN),
            })
        };
        let mut overhead = [0.0; PARAMETERS];
        overhead[OVERHEAD] = 1.0;
        let first_token = Shape {
            uncached: context_tokens as f64,
            cached: 0.0,
            hidden: reasoning_tokens as f64,
            decoded: 1.0,
        }
        .first_token_row();
        Some(Bands {
            prefill_tps: per_token(PREFILL, PREFILL_CONTEXT)?,
            decode_tps: self
                .decodes
                .then(|| per_token(DECODE, DECODE_CONTEXT))
                .flatten(),
            overhead_s: self.seconds_band(&overhead)?,
            ttft_s: self.seconds_band(&first_token)?,
        })
    }

    pub fn reference_bands(&self) -> Option<Bands> {
        self.bands_at(self.reference_context, self.reference_reasoning)
    }

    /// The 80% interval of `row · θ` in seconds: log-normal around a positive
    /// estimate, so it never reaches zero, and from zero otherwise.
    fn seconds_band(&self, row: &[f64; PARAMETERS]) -> Option<Interval> {
        let theta = self.theta.as_ref()?.to_array();
        let covariance = self.covariance.as_ref()?;
        let estimate = dot(row, &theta);
        let variance: f64 = covariance
            .iter()
            .zip(row)
            .map(|(covariance_row, weight)| weight * dot(covariance_row, row))
            .sum();
        let reach = BAND_Z * variance.max(0.0).sqrt();
        Some(if estimate > 0.0 {
            let factor = (reach / estimate).exp();
            Interval {
                low: estimate / factor,
                high: estimate * factor,
            }
        } else {
            Interval {
                low: 0.0,
                high: reach,
            }
        })
    }

    /// Time to the first visible token of a prompt of the reference context,
    /// none of it cached, after the reference reasoning.
    pub fn reference_ttft(&self) -> Option<Duration> {
        self.predict(&Request {
            uncached: self.reference_context,
            cached: 0,
            expected_output: 1,
            expected_reasoning: self.reference_reasoning,
        })
        .map(|prediction| prediction.ttft)
    }

    /// A streamed reply's visible tokens follow its first one; a buffered
    /// reply's all arrive at its end; and an unstreamed reply, which times
    /// only its prompt work, arrives whole once that is done.
    pub fn predict(&self, request: &Request) -> Option<Prediction> {
        let theta = self.theta.as_ref()?.to_array();
        let shape = Shape {
            uncached: request.uncached as f64,
            cached: request.cached as f64,
            hidden: request.expected_reasoning as f64,
            decoded: request.expected_output as f64,
        };
        let first = dot(&shape.first_token_row(), &theta);
        let total = if self.decodes {
            dot(&shape.total_row(), &theta)
        } else {
            first
        };
        let ttft = if self.buffered { total } else { first };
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
    let mut newest_first: Vec<&SpeedSample> = samples
        .iter()
        .filter(|sample| sample.in_flight <= 1)
        .collect();
    newest_first.sort_by_key(|sample| Reverse(sample.recorded_at_ms));
    newest_first.truncate(MAX_FIT_SAMPLES);
    let half_life_ms = half_life.as_secs_f64() * MILLIS_PER_SECOND;
    let decays: Vec<f64> = newest_first
        .iter()
        .map(|sample| {
            let age_ms = now_ms.saturating_sub(sample.recorded_at_ms) as f64;
            (-age_ms / half_life_ms).exp2()
        })
        .collect();
    let (reference_context, reference_reasoning) = reference_request(&newest_first);
    let mut observations = Vec::with_capacity(newest_first.len() * 2);
    let mut newest_timed = None;
    let mut effective = 0.0;
    let mut decodes = false;
    for (sample, decay) in newest_first.iter().zip(&decays) {
        let informed = observe(sample, *decay, &mut observations);
        if informed.rates {
            newest_timed.get_or_insert(sample.recorded_at_ms);
            effective += decay;
        }
        decodes |= informed.decode;
    }
    let Some(newest_timed) = newest_timed else {
        return match prior {
            Some(prior) => EndpointSpeed {
                status: SpeedStatus::Prior,
                theta: Some(prior.clone()),
                confidence: PRIOR_CONFIDENCE,
                spread: Some(Spread::prior()),
                ..EndpointSpeed::unknown()
            },
            None => EndpointSpeed::unknown(),
        };
    };
    let newest_age = Duration::from_millis(now_ms.saturating_sub(newest_timed));
    let prior = Prior::new(
        prior.map_or(GENERIC, Theta::to_array),
        reference_context as f64 / TOKENS_PER_THOUSAND,
    );
    let Fitted {
        theta,
        scale,
        inverse,
    } = fit(&observations, &prior);
    let prior_scale = PRIOR_LOG_SPREAD / BAND_Z;
    let variance = (effective * scale.powi(2) + prior_scale.powi(2)) / (effective + 1.0);
    let stale = effective < STALE_EFFECTIVE && newest_age >= half_life;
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
        covariance: inverse.map(|inverse| inverse.map(|row| row.map(|cell| cell * variance))),
        newest_age: Some(newest_age),
        reference_context,
        reference_reasoning,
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
    /// Reasoning decoded before the first visible token.
    hidden: f64,
    /// Visible tokens, decoded from the first visible one on.
    decoded: f64,
}

impl Shape {
    fn of(sample: &SpeedSample) -> Self {
        let hidden = sample.reasoning.min(sample.output);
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

    /// Tokens in context halfway through the visible output.
    fn decode_context(&self) -> f64 {
        self.prompt() + self.hidden + self.decoded / 2.0
    }

    fn first_token_row(&self) -> [f64; PARAMETERS] {
        let Self {
            uncached,
            cached,
            hidden,
            ..
        } = *self;
        let mut row = [0.0; PARAMETERS];
        row[OVERHEAD] = 1.0;
        row[PREFILL] = uncached;
        row[PREFILL_CONTEXT] = uncached * (cached + uncached / 2.0) / TOKENS_PER_THOUSAND;
        row[CACHED] = cached;
        row[DECODE_CONTEXT] = hidden * (self.prompt() + hidden / 2.0) / TOKENS_PER_THOUSAND;
        row[REASONING] = hidden;
        row
    }

    /// The intervals between the visible tokens.
    fn decode_row(&self) -> [f64; PARAMETERS] {
        let intervals = (self.decoded - 1.0).max(0.0);
        let mut row = [0.0; PARAMETERS];
        row[DECODE] = intervals;
        row[DECODE_CONTEXT] = intervals * self.decode_context() / TOKENS_PER_THOUSAND;
        row
    }

    /// Until the last visible token.
    fn total_row(&self) -> [f64; PARAMETERS] {
        let decode = self.decode_row();
        let mut row = self.first_token_row();
        for (cell, add) in row.iter_mut().zip(decode) {
            *cell += add;
        }
        row
    }
}

/// When the first visible token arrived. A response that reasoned may have
/// streamed a summary of it first, which says nothing of when its reasoning
/// ended.
fn visible_start(sample: &SpeedSample) -> Option<u64> {
    if sample.reasoning > 0 {
        sample.first_visible_us
    } else {
        sample.first_content_us
    }
}

/// A completed response of one attempt, sent alone, whose rows the fit and
/// the spread read.
fn fitted(sample: &SpeedSample) -> bool {
    sample.outcome == SampleOutcome::Completed
        && sample.flags & SAMPLE_RESENT == 0
        && sample.in_flight <= 1
}

/// One timed span, with the weight its information and age give it.
struct Observation {
    row: [f64; PARAMETERS],
    seconds: f64,
    weight: f64,
}

/// What one response's observations told the fit.
#[derive(Default)]
struct Informed {
    /// A rate, not only the overhead.
    rates: bool,
    /// The decode rates.
    decode: bool,
}

/// Whether the content arrived all at once; `None` when the response cannot
/// tell.
fn buffered(sample: &SpeedSample, shape: &Shape) -> Option<bool> {
    let (Some(first), Some(last)) = (visible_start(sample), sample.last_content_us) else {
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

/// Adds what `sample` timed.
///
/// Every observation is a relative error, so one is worth about the same at
/// any length. A first-token time counts once: its error is the network and
/// queueing jitter of one request. A decode span averages the jitter of every
/// token in it, so it counts more the more tokens it spans, up to once.
fn observe(sample: &SpeedSample, decay: f64, observations: &mut Vec<Observation>) -> Informed {
    let mut push = |row: [f64; PARAMETERS], micros: u64, weight: f64| {
        let seconds = micros_to_seconds(micros);
        let kept = seconds >= MIN_OBSERVED_SECONDS;
        if kept {
            observations.push(Observation {
                row,
                seconds,
                weight: weight * decay,
            });
        }
        kept
    };
    if sample.outcome != SampleOutcome::Completed {
        if let Some(head) = sample.head_us {
            let mut row = [0.0; PARAMETERS];
            row[OVERHEAD] = 1.0;
            push(row, head, HEAD_WEIGHT);
        }
        return Informed::default();
    }
    let Some(first) = visible_start(sample).filter(|_| fitted(sample)) else {
        return Informed::default();
    };
    let shape = Shape::of(sample);
    if unstreamed(sample) {
        return Informed {
            rates: push(shape.first_token_row(), sample.done_us, 1.0),
            decode: false,
        };
    }
    if buffered(sample, &shape) == Some(true) || reasoning_unreported(sample) {
        let timed = push(
            shape.total_row(),
            sample.last_content_us.unwrap_or(sample.done_us),
            1.0,
        );
        return Informed {
            rates: timed,
            decode: timed,
        };
    }
    let mut informed = Informed {
        rates: push(shape.first_token_row(), first, 1.0),
        decode: false,
    };
    if let Some(last) = sample.last_content_us
        && shape.decoded as u64 >= MIN_DECODE_TOKENS
    {
        informed.decode = push(
            shape.decode_row(),
            last.saturating_sub(first),
            shape.decoded / (shape.decoded + DECODE_HALF_TOKENS),
        );
        informed.rates |= informed.decode;
    }
    informed
}

/// The prior's pull on each rate. A flat rate is pulled at the `pivot`
/// context, in thousands of tokens, together with the rate it grows by, so
/// responses of one size pin the flat rates there and leave the growth at
/// the prior.
struct Prior {
    /// The rates themselves, which the first round's residuals are relative to.
    rates: [f64; PARAMETERS],
    /// The direction each pull acts along, and the value it pulls toward.
    pulls: [([f64; PARAMETERS], f64); PARAMETERS],
}

impl Prior {
    fn new(rates: [f64; PARAMETERS], pivot: f64) -> Self {
        let pulls = std::array::from_fn(|parameter| {
            let mut direction = [0.0; PARAMETERS];
            direction[parameter] = 1.0;
            let mut toward = rates[parameter];
            if let Some((_, growth)) = CONTEXT_TERMS.iter().find(|(flat, _)| *flat == parameter) {
                direction[*growth] = pivot;
                toward += rates[*growth] * pivot;
            }
            (direction, toward)
        });
        Self { rates, pulls }
    }
}

/// How one observation weighs in a round of the fit.
#[derive(Clone)]
struct Reweight {
    /// The time the fit expects, which residuals are relative to.
    expected: f64,
    /// The Huber weight of the residual.
    robust: f64,
}

struct Fitted {
    theta: [f64; PARAMETERS],
    /// Robust scale of the relative residuals of the final rates.
    scale: f64,
    /// Inverse of the final round's normal matrix: the rates' covariance per
    /// unit of relative residual variance.
    inverse: Option<Covariance>,
}

/// Iteratively reweighted least squares. Residuals are relative to the time
/// the previous round expected, the prior's in the first, as a gamma GLM's
/// are, so neither a fast nor a slow observation counts for more than the
/// other, and Huber weights on them keep one odd response from moving the
/// rates.
fn fit(observations: &[Observation], prior: &Prior) -> Fitted {
    let mut reweights: Vec<Reweight> = observations
        .iter()
        .map(|observation| Reweight {
            expected: expected(observation, &prior.rates),
            robust: 1.0,
        })
        .collect();
    let mut quadratic = Quadratic::new(observations, &reweights, prior);
    let mut theta = quadratic.minimize_nonnegative();
    let mut scale = reweigh(observations, &mut reweights, &theta);
    for _ in 0..HUBER_ROUNDS {
        quadratic = Quadratic::new(observations, &reweights, prior);
        theta = quadratic.minimize_nonnegative();
        scale = reweigh(observations, &mut reweights, &theta);
    }
    Fitted {
        theta,
        scale,
        inverse: quadratic.inverse(),
    }
}

/// Sets each observation's expected time and Huber weight from `theta`, and
/// returns the robust scale of the relative residuals.
fn reweigh(
    observations: &[Observation],
    reweights: &mut [Reweight],
    theta: &[f64; PARAMETERS],
) -> f64 {
    let residuals: Vec<f64> = observations
        .iter()
        .zip(reweights.iter_mut())
        .map(|(observation, reweight)| {
            reweight.expected = expected(observation, theta);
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
    scale
}

fn expected(observation: &Observation, theta: &[f64; PARAMETERS]) -> f64 {
    dot(&observation.row, theta).max(observation.seconds * MIN_EXPECTED_SHARE)
}

/// `θ·A·θ - 2·b·θ`, the objective of one round up to a constant.
struct Quadratic {
    matrix: [[f64; PARAMETERS]; PARAMETERS],
    target: [f64; PARAMETERS],
}

impl Quadratic {
    /// `Σ w·((y - x·θ)/μ)² + Σ λ·(v·θ - m)²` for the observations, reweighted,
    /// and the prior's pulls.
    fn new(observations: &[Observation], reweights: &[Reweight], prior: &Prior) -> Self {
        let mut quadratic = Self {
            matrix: [[0.0; PARAMETERS]; PARAMETERS],
            target: [0.0; PARAMETERS],
        };
        for (observation, reweight) in observations.iter().zip(reweights) {
            quadratic.add(
                &observation.row.map(|cell| cell / reweight.expected),
                observation.seconds / reweight.expected,
                observation.weight * reweight.robust,
            );
        }
        for (parameter, (direction, toward)) in prior.pulls.iter().enumerate() {
            let precision = PRIOR_STRENGTH[parameter] / PRIOR_SCALES[parameter].powi(2);
            quadratic.add(direction, *toward, precision);
        }
        quadratic
    }

    fn add(&mut self, row: &[f64; PARAMETERS], observed: f64, weight: f64) {
        for (cell, (normal_row, target)) in
            row.iter().zip(self.matrix.iter_mut().zip(&mut self.target))
        {
            *target += weight * cell * observed;
            for (normal, column) in normal_row.iter_mut().zip(row) {
                *normal += weight * cell * column;
            }
        }
    }

    fn objective(&self, theta: &[f64; PARAMETERS]) -> f64 {
        let quadratic: f64 = self
            .matrix
            .iter()
            .zip(theta)
            .map(|(row, value)| value * dot(row, theta))
            .sum();
        quadratic - 2.0 * dot(&self.target, theta)
    }

    /// The minimum with every rate at or above zero. The objective is
    /// strictly convex, so the minimum is the unconstrained minimum over the
    /// rates it leaves positive: the feasible one of least objective among
    /// the minima over every subset of free rates.
    fn minimize_nonnegative(&self) -> [f64; PARAMETERS] {
        let mut best = ([0.0; PARAMETERS], 0.0);
        for set in 1..FREE_SETS {
            let free = std::array::from_fn(|parameter| set >> parameter & 1 == 1);
            let Some(theta) = self.minimize(&free) else {
                continue;
            };
            if theta.iter().any(|value| *value < 0.0) {
                continue;
            }
            let objective = self.objective(&theta);
            if objective < best.1 {
                best = (theta, objective);
            }
        }
        best.0
    }

    /// The unconstrained minimum over the free rates, the others held at
    /// zero.
    fn minimize(&self, free: &[bool; PARAMETERS]) -> Option<[f64; PARAMETERS]> {
        let mut normal = self.matrix;
        let mut target = self.target;
        for parameter in 0..PARAMETERS {
            if !free[parameter] {
                for other in 0..PARAMETERS {
                    normal[parameter][other] = 0.0;
                    normal[other][parameter] = 0.0;
                }
                normal[parameter][parameter] = 1.0;
                target[parameter] = 0.0;
            }
        }
        scaled_solve(&normal, target)
    }

    fn inverse(&self) -> Option<Covariance> {
        let mut inverse = [[0.0; PARAMETERS]; PARAMETERS];
        for column in 0..PARAMETERS {
            let mut unit = [0.0; PARAMETERS];
            unit[column] = 1.0;
            let solution = scaled_solve(&self.matrix, unit)?;
            for (row, value) in solution.into_iter().enumerate() {
                inverse[row][column] = value;
            }
        }
        Some(inverse)
    }
}

/// Solves `matrix · x = target` through Jacobi-scaled normal equations, as
/// the rates span many orders of magnitude.
fn scaled_solve(
    matrix: &[[f64; PARAMETERS]; PARAMETERS],
    mut target: [f64; PARAMETERS],
) -> Option<[f64; PARAMETERS]> {
    let mut normal = *matrix;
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

/// The response streamed reasoning but reported none of its tokens apart
/// from its output, as Anthropic's do: its first content is a summary that
/// trails the reasoning by an unknown share of it, so only its total, with
/// every output token decoded after the prompt, times anything.
fn reasoning_unreported(sample: &SpeedSample) -> bool {
    sample.reasoning == 0 && sample.thinking_bytes > 0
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

/// The median prompt and hidden reasoning tokens of the recent responses.
fn reference_request(newest_first: &[&SpeedSample]) -> (u64, u64) {
    let (mut prompts, mut reasoning): (Vec<f64>, Vec<f64>) = newest_first
        .iter()
        .filter(|sample| fitted(sample))
        .take(REFERENCE_WINDOW)
        .map(|sample| {
            let shape = Shape::of(sample);
            (shape.prompt(), shape.hidden)
        })
        .unzip();
    (
        median(&mut prompts).round() as u64,
        median(&mut reasoning).round() as u64,
    )
}

/// How far actual totals strayed from the fitted ones, as decay-weighted
/// quantiles of their log ratio, over the responses the fit reads.
fn spread(
    newest_first: &[&SpeedSample],
    decays: &[f64],
    theta: &[f64; PARAMETERS],
    effective: f64,
) -> Spread {
    let mut ratios: Vec<(f64, f64)> = newest_first
        .iter()
        .zip(decays)
        .filter(|(sample, _)| fitted(sample) && visible_start(sample).is_some())
        .filter_map(|(sample, decay)| {
            let shape = Shape::of(sample);
            let (actual, row) = if unstreamed(sample) {
                (sample.done_us, shape.first_token_row())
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
        EndpointKind, SAMPLE_RESENT, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample,
    };
    use test_case::test_case;

    use super::{
        CACHED, DECODE, DECODE_CONTEXT, EndpointSpeed, GENERIC, Interval, MICROS_PER_SECOND,
        OVERHEAD, Observation, PARAMETERS, PREFILL, PREFILL_CONTEXT, Prior, Quadratic, REASONING,
        Request, Reweight, SpeedStatus, Spread, Theta, dot, prior_for, sample_point, summarize,
    };

    const HALF_LIFE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
    const HOUR_MS: u64 = 60 * 60 * 1_000;
    const NOW_MS: u64 = 1_000 * 24 * HOUR_MS;
    const SPACING_MS: u64 = HOUR_MS / 2;
    /// Responses that arrive [`SPACING_MS`] apart over one half-life.
    const PER_HALF_LIFE: usize = (HALF_LIFE.as_millis() / SPACING_MS as u128) as usize;
    const SEED: u64 = 0x5eed;
    /// Log-normal jitter on every timed span.
    const JITTER: f64 = 0.05;
    /// 0.4 s to answer, 4,000 prefilled and 40,000 cached tokens a second,
    /// 50 decoded tokens a second, visible or reasoning.
    const TRUTH: [f64; PARAMETERS] = [
        0.4,
        1.0 / 4_000.0,
        0.0,
        1.0 / 40_000.0,
        1.0 / 50.0,
        0.0,
        1.0 / 50.0,
    ];
    /// How much longer a reported reasoning token takes than a visible one
    /// on an endpoint that counts only part of its reasoning, as OpenAI's
    /// reasoning models seem to.
    const SLOW_REASONING: f64 = 6.0;
    const STEADY: usize = 200;
    /// A pause no decode rate explains, after too few tokens to time one.
    const STALL_US: u64 = 10_000_000;
    /// How much slower the responses that must be ignored are made.
    const SKEW: u64 = 10;
    const FEW: usize = 5;
    /// A wait behind other requests that no rate explains.
    const QUEUED_US: u64 = 5_000_000;
    const QUEUED_IN_FLIGHT: u32 = 4;
    /// Exact copies of each hand-written response, so the prior's pull is
    /// small.
    const COPIES: usize = 400;
    /// Far below the thousandfold error a unit mistake makes.
    const UNITS_TOLERANCE: f64 = 0.02;
    const CALIBRATION_ENDPOINTS: u64 = 40;
    /// Below the 80% an exact band holds, with room for forty draws.
    const MIN_COVERAGE: f64 = 0.65;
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

    /// The times the module documentation gives, written out apart from the
    /// rows the fit builds: until the first visible token, and from it to
    /// the last.
    fn documented_times(
        [o, c, d, e, a, b, g]: [f64; PARAMETERS],
        uncached: f64,
        cached: f64,
        hidden: f64,
        visible: f64,
    ) -> (f64, f64) {
        let context = uncached + cached;
        let first = o
            + c * uncached
            + d * uncached * (cached + uncached / 2.0) / 1_000.0
            + e * cached
            + g * hidden
            + b * hidden * (context + hidden / 2.0) / 1_000.0;
        let decode = (visible - 1.0) * (a + b * (context + hidden + visible / 2.0) / 1_000.0);
        (first, decode)
    }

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

        /// A streamed response. One that reasoned streamed a summary of it
        /// once its prompt was read, before its first visible token.
        fn response(&mut self, tokens: &Tokens, at_ms: u64) -> SpeedSample {
            let mut draw = |(low, high)| self.noise.between(low, high);
            let (uncached, cached, visible, hidden) = (
                draw(tokens.uncached),
                draw(tokens.cached),
                draw(tokens.decoded),
                draw(tokens.hidden),
            );
            let (first, decode) = documented_times(
                self.truth,
                uncached as f64,
                cached as f64,
                hidden as f64,
                visible as f64,
            );
            let (prompt, _) =
                documented_times(self.truth, uncached as f64, cached as f64, 0.0, 1.0);
            let first = micros(first * self.noise.jitter(self.jitter));
            let last = first + micros(decode * self.noise.jitter(self.jitter));
            let summary = if hidden > 0 { micros(prompt) } else { first };
            SpeedSample {
                endpoint: endpoint(MODEL),
                recorded_at_ms: at_ms,
                purpose: None,
                effort: None,
                outcome: SampleOutcome::Completed,
                flags: 0,
                in_flight: 1,
                head_us: Some(micros(self.truth[OVERHEAD])),
                first_event_us: Some(summary),
                first_content_us: Some(summary),
                first_visible_us: Some(first),
                last_content_us: Some(last),
                done_us: last,
                content_events: u32::try_from(visible).unwrap(),
                thinking_bytes: hidden,
                input: uncached,
                cache_read: cached,
                cache_write: 0,
                output: visible + hidden,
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

    /// A response written out by hand, timed in microseconds.
    fn timed(input: u64, cached: u64, output: u64, first_us: u64, last_us: u64) -> SpeedSample {
        SpeedSample {
            endpoint: endpoint(MODEL),
            recorded_at_ms: NOW_MS,
            purpose: None,
            effort: None,
            outcome: SampleOutcome::Completed,
            flags: 0,
            in_flight: 1,
            head_us: None,
            first_event_us: Some(first_us),
            first_content_us: Some(first_us),
            first_visible_us: Some(first_us),
            last_content_us: Some(last_us),
            done_us: last_us,
            content_events: u32::try_from(output).unwrap(),
            thinking_bytes: 0,
            input,
            cache_read: cached,
            cache_write: 0,
            output,
            reasoning: 0,
            predicted_ttft_us: None,
            predicted_total_us: None,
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

    fn speed_of(theta: [f64; PARAMETERS], decodes: bool, buffered: bool) -> EndpointSpeed {
        EndpointSpeed {
            status: SpeedStatus::Measured,
            theta: Some(Theta::from(theta)),
            decodes,
            buffered,
            spread: Some(Spread { p10: 1.0, p90: 1.0 }),
            ..EndpointSpeed::unknown()
        }
    }

    fn measured(key: SpeedEndpoint, rates: [f64; PARAMETERS]) -> (SpeedEndpoint, EndpointSpeed) {
        (key, speed_of(rates, true, false))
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
    fn hand_timed_responses_give_rates_in_tokens_a_second() {
        // 0.4 s overhead, 4,000 prefilled, 40,000 cached and 50 decoded
        // tokens a second: 1,000 fresh tokens take 0.4 + 0.25 s to the first
        // token, and 100 more tokens 2 s after it.
        let fixtures = [
            timed(1_000, 0, 101, 650_000, 2_650_000),
            timed(2_000, 0, 51, 900_000, 1_900_000),
            timed(1_000, 40_000, 201, 1_650_000, 5_650_000),
            timed(4_000, 0, 21, 1_400_000, 1_800_000),
        ];
        let samples: Vec<SpeedSample> = fixtures
            .iter()
            .flat_map(|fixture| std::iter::repeat_n(fixture.clone(), COPIES))
            .collect();

        let speed = summarize(&samples, NOW_MS, HALF_LIFE, None);
        let fitted = theta(&speed);
        let rates = speed.rates_at(0).unwrap();
        assert!(error(fitted[OVERHEAD], 0.4) < UNITS_TOLERANCE, "{fitted:?}");
        assert!(
            error(rates.prefill_tps, 4_000.0) < UNITS_TOLERANCE,
            "{rates:?}"
        );
        assert!(
            error(1.0 / fitted[CACHED], 40_000.0) < UNITS_TOLERANCE,
            "{fitted:?}"
        );
        assert!(
            error(rates.decode_tps.unwrap(), 50.0) < UNITS_TOLERANCE,
            "{rates:?}"
        );
    }

    #[test]
    fn context_terms_slow_rates_per_thousand_tokens_in_context() {
        let mut truth = [0.0; PARAMETERS];
        // 0.25 ms per prefilled token plus 0.01 ms per thousand in context;
        // 20 ms per decoded token plus 0.4 ms per thousand.
        truth[PREFILL] = 0.000_25;
        truth[PREFILL_CONTEXT] = 0.000_01;
        truth[DECODE] = 0.02;
        truth[DECODE_CONTEXT] = 0.000_4;
        let rates = speed_of(truth, true, false).rates_at(10_000).unwrap();

        assert!(
            error(rates.prefill_tps, 1.0 / 0.000_35) < 1e-12,
            "{rates:?}"
        );
        assert!(
            error(rates.decode_tps.unwrap(), 1.0 / 0.024) < 1e-12,
            "{rates:?}"
        );
    }

    /// 1 s to the first token of 1,000 fresh tokens after a 0.5 s
    /// overhead, then 20 ms a token.
    #[test_case(1, true, false, 1.5, 1.5 ; "one_streamed_token")]
    #[test_case(2, true, false, 1.5, 1.52 ; "two_streamed_tokens")]
    #[test_case(101, true, false, 1.5, 3.5 ; "a_hundred_tokens_after_the_first")]
    #[test_case(2, true, true, 1.52, 1.52 ; "a_buffered_reply_arrives_whole")]
    #[test_case(101, false, false, 1.5, 1.5 ; "an_unstreamed_reply_times_its_prompt_alone")]
    fn predictions_follow_the_first_token_with_one_interval_a_token(
        output: u64,
        decodes: bool,
        buffered: bool,
        ttft: f64,
        total: f64,
    ) {
        let theta = [0.5, 0.001, 0.0, 0.0, 0.02, 0.0, 0.02];
        let prediction = speed_of(theta, decodes, buffered)
            .predict(&Request {
                uncached: 1_000,
                cached: 0,
                expected_output: output,
                expected_reasoning: 0,
            })
            .unwrap();

        assert!(
            (prediction.ttft.as_secs_f64() - ttft).abs() < 1e-9,
            "{prediction:?}"
        );
        assert!(
            (prediction.total.as_secs_f64() - total).abs() < 1e-9,
            "{prediction:?}"
        );
    }

    #[test]
    fn resent_and_queued_responses_never_move_the_fit_or_its_spread() {
        let clean = vec![
            timed(1_000, 0, 1, 650_000, 650_000),
            timed(1_000, 0, 2, 650_000, 670_000),
            timed(2_000, 0, 101, 900_000, 2_900_000),
        ];
        let mut resent = timed(1_000, 0, 2, SKEW * 650_000, SKEW * 670_000);
        resent.flags = SAMPLE_RESENT;
        let mut queued = resent.clone();
        queued.flags = 0;
        queued.in_flight = QUEUED_IN_FLIGHT;
        let mut skewed = clean.clone();
        skewed.extend([resent, queued]);

        assert_eq!(
            summarize(&skewed, NOW_MS, HALF_LIFE, None),
            summarize(&clean, NOW_MS, HALF_LIFE, None)
        );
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

    #[test_case(2 ; "two_half_lives")]
    #[test_case(3 ; "three_half_lives")]
    fn a_slowdown_is_followed_within_half_lives(half_lives: usize) {
        let after = half_lives * PER_HALF_LIFE;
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
        for offset in [
            &mut outlier.first_content_us,
            &mut outlier.first_visible_us,
            &mut outlier.last_content_us,
        ] {
            *offset = offset.map(|micros| micros * SKEW);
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

    #[test]
    fn a_fresh_failure_leaves_old_rates_stale() {
        let long_ago = NOW_MS - 10 * HALF_LIFE.as_millis() as u64;
        let mut samples = Endpoint::new(TRUTH).history(&TYPICAL, STEADY, long_ago);
        let mut failed = timed(1_000, 0, 0, 0, 0);
        (failed.outcome, failed.head_us) = (SampleOutcome::Errored, Some(micros(TRUTH[OVERHEAD])));
        (
            failed.first_content_us,
            failed.first_visible_us,
            failed.last_content_us,
        ) = (None, None, None);
        samples.push(failed);

        let speed = summarize(&samples, NOW_MS, HALF_LIFE, None);
        assert_eq!(speed.status, SpeedStatus::Stale);
        assert!(speed.newest_age.unwrap() >= HALF_LIFE);
    }

    #[test_case(Tokens { uncached: (1_000.0, 10_000.0), cached: (40_000.0, 160_000.0), ..TYPICAL }, 1.0 ; "cache_heavy")]
    #[test_case(Tokens { hidden: (50.0, 500.0), ..TYPICAL }, 1.0 ; "summarized_hidden_reasoning")]
    #[test_case(Tokens { hidden: (0.0, 150.0), ..TYPICAL }, SLOW_REASONING ; "reasoning_slower_than_the_answer")]
    fn time_spent_elsewhere_does_not_inflate_prefill(tokens: Tokens, reasoning_slowdown: f64) {
        let mut truth = TRUTH;
        truth[REASONING] *= reasoning_slowdown;
        let fitted = rates(&Endpoint::new(truth).history(&tokens, STEADY, NOW_MS));
        assert!(error(fitted[PREFILL], truth[PREFILL]) < 0.1, "{fitted:?}");
        assert!(error(fitted[CACHED], truth[CACHED]) < 0.2, "{fitted:?}");
        assert!(error(fitted[DECODE], truth[DECODE]) < 0.05, "{fitted:?}");
        if tokens.hidden.1 > 0.0 {
            assert!(
                error(fitted[REASONING], truth[REASONING]) < 0.1,
                "{fitted:?}"
            );
        }
    }

    #[test]
    fn the_reference_first_token_waits_for_the_typical_reasoning() {
        let mut truth = TRUTH;
        truth[REASONING] *= SLOW_REASONING;
        let tokens = Tokens {
            hidden: (0.0, 150.0),
            ..TYPICAL
        };
        let speed = summarize(
            &Endpoint::exact(truth).history(&tokens, STEADY, NOW_MS),
            NOW_MS,
            HALF_LIFE,
            None,
        );

        assert!(speed.reference_reasoning > 0);
        let (expected, _) = documented_times(
            truth,
            speed.reference_context as f64,
            0.0,
            speed.reference_reasoning as f64,
            1.0,
        );
        let ttft = speed.reference_ttft().unwrap().as_secs_f64();
        assert!(error(ttft, expected) < 0.05, "{ttft} {expected}");
    }

    #[test]
    fn a_reasoning_response_is_timed_to_its_first_visible_token() {
        let tokens = Tokens {
            hidden: (50.0, 500.0),
            ..TYPICAL
        };
        let sample = Endpoint::exact(TRUTH).response(&tokens, NOW_MS);
        let point = sample_point(&sample);
        let visible = sample.output - sample.reasoning;
        let first = sample.first_visible_us.unwrap();
        let span = sample.last_content_us.unwrap() - first;

        assert!(sample.first_content_us < sample.first_visible_us);
        assert_eq!(point.ttft_s, Some(first as f64 / MICROS_PER_SECOND));
        assert_eq!(point.visible_span_s, Some(span as f64 / MICROS_PER_SECOND));
        assert_eq!(point.reasoning, sample.reasoning);
        let decode_tps = point.decode_tps.unwrap();
        let expected = (visible - 1) as f64 * MICROS_PER_SECOND / span as f64;
        assert!(
            (decode_tps - expected).abs() < 1e-9,
            "{decode_tps} {expected}"
        );
        let midway =
            (sample.input + sample.cache_read + sample.reasoning) as f64 + visible as f64 / 2.0;
        assert_eq!(point.decode_context, midway.round() as u64);
    }

    /// `sample` from a provider that counts reasoning only as output, its
    /// summary streamed halfway through the reasoning.
    fn reasoning_unreported(mut sample: SpeedSample) -> SpeedSample {
        let prompt = sample.first_content_us.unwrap();
        let first = sample.first_visible_us.unwrap();
        let summary = Some(prompt + (first - prompt) / 2);
        (
            sample.first_event_us,
            sample.first_content_us,
            sample.reasoning,
        ) = (summary, summary, 0);
        sample
    }

    /// Half the responses reasoned, as adaptive reasoning does.
    #[test]
    fn reasoning_reported_only_as_output_times_the_whole_response() {
        let tokens = Tokens {
            hidden: (50.0, 500.0),
            ..TYPICAL
        };
        let mut endpoint = Endpoint::new(TRUTH);
        let mut samples = endpoint.history(&TYPICAL, STEADY, NOW_MS - SPACING_MS / 2);
        samples.extend(
            endpoint
                .history(&tokens, STEADY, NOW_MS)
                .into_iter()
                .map(reasoning_unreported),
        );

        let fitted = rates(&samples);
        assert!(
            error(fitted[OVERHEAD], TRUTH[OVERHEAD]) < 0.25,
            "{fitted:?}"
        );
        assert!(error(fitted[DECODE], TRUTH[DECODE]) < 0.05, "{fitted:?}");
        let point = sample_point(samples.last().unwrap());
        assert_eq!((point.ttft_s, point.decode_tps), (None, None));
        assert_eq!(point.visible_span_s, None);
    }

    #[test]
    fn confidence_bands_narrow_with_responses() {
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
        let (few, many) = (
            few.reference_bands().unwrap(),
            many.reference_bands().unwrap(),
        );

        let ratio = |interval: &Interval| interval.high / interval.low;
        for (few, many) in [
            (&few.prefill_tps, &many.prefill_tps),
            (
                few.decode_tps.as_ref().unwrap(),
                many.decode_tps.as_ref().unwrap(),
            ),
            (&few.overhead_s, &many.overhead_s),
            (&few.ttft_s, &many.ttft_s),
        ] {
            assert!(ratio(many) < ratio(few), "{many:?} {few:?}");
        }
    }

    /// Over endpoints that differ only in their jitter, at least about four
    /// in five 80% bands hold the true rate, and each is narrower than the
    /// jitter of a single response.
    #[test]
    fn confidence_bands_hold_the_truth_about_as_often_as_they_claim() {
        let truth_decode = 1.0 / TRUTH[DECODE];
        let (mut decode_held, mut first_held) = (0, 0);
        for seed in 0..CALIBRATION_ENDPOINTS {
            let mut endpoint = Endpoint {
                noise: Noise(SEED + seed),
                ..Endpoint::new(TRUTH)
            };
            let speed = summarize(
                &endpoint.history(&TYPICAL, STEADY, NOW_MS),
                NOW_MS,
                HALF_LIFE,
                None,
            );
            let bands = speed.reference_bands().unwrap();
            let truth_first = TRUTH[OVERHEAD] + TRUTH[PREFILL] * speed.reference_context as f64;
            let holds = |interval: &Interval, truth: f64| {
                assert!(interval.high / interval.low < 1.0 + JITTER, "{interval:?}");
                usize::from(interval.low <= truth && truth <= interval.high)
            };
            decode_held += holds(bands.decode_tps.as_ref().unwrap(), truth_decode);
            first_held += holds(&bands.ttft_s, truth_first);
        }
        for held in [decode_held, first_held] {
            let share = held as f64 / CALIBRATION_ENDPOINTS as f64;
            assert!(share >= MIN_COVERAGE, "{decode_held} {first_held}");
        }
    }

    #[test]
    fn a_buffered_endpoint_is_flagged_and_still_rated() {
        let mut samples = Endpoint::new(TRUTH).history(&TYPICAL, STEADY, NOW_MS);
        for sample in &mut samples {
            sample.first_content_us = sample.last_content_us;
            sample.first_visible_us = sample.last_content_us;
            sample.content_events = 1;
        }

        let speed = summarize(&samples, NOW_MS, HALF_LIFE, None);
        assert!(speed.buffered);
        assert!(speed.decodes);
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
                0 => {
                    sample.outcome = SampleOutcome::Errored;
                    for offset in [
                        &mut sample.first_content_us,
                        &mut sample.first_visible_us,
                        &mut sample.last_content_us,
                    ] {
                        *offset = offset.map(|micros| micros * SKEW);
                    }
                }
                1 => {
                    sample.outcome = SampleOutcome::Cancelled;
                    sample.first_visible_us = sample.first_visible_us.map(|micros| micros * SKEW);
                    sample.last_content_us = sample.first_visible_us.map(|micros| micros + 1);
                    (sample.input, sample.cache_read, sample.output) = (0, 0, 0);
                }
                _ => {
                    sample.last_content_us = sample.first_visible_us.map(|micros| micros + STALL_US)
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

    #[test_case(TYPICAL, true ; "long_streamed_replies")]
    #[test_case(Tokens { decoded: (2.0, 12.0), ..TYPICAL }, false ; "replies_too_short_to_time_decoding")]
    fn decoding_counts_as_measured_only_once_timed(tokens: Tokens, decodes: bool) {
        let speed = summarize(
            &Endpoint::new(TRUTH).history(&tokens, STEADY, NOW_MS),
            NOW_MS,
            HALF_LIFE,
            None,
        );

        assert_eq!(speed.status, SpeedStatus::Measured);
        assert_eq!(speed.decodes, decodes);
        assert_eq!(
            speed
                .rates_at(speed.reference_context)
                .unwrap()
                .decode_tps
                .is_some(),
            decodes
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
                    expected_reasoning: 0,
                })
                .is_some()
        );
        assert_eq!(borrowed.reference_bands(), None);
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
                for offset in [
                    &mut sample.first_content_us,
                    &mut sample.first_visible_us,
                    &mut sample.last_content_us,
                ] {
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

    /// Projected coordinate descent, which reaches the nonnegative minimum
    /// of a strictly convex quadratic however slowly.
    fn descended(quadratic: &Quadratic) -> [f64; PARAMETERS] {
        const SWEEPS: usize = 200_000;
        let mut theta = [0.0; PARAMETERS];
        for _ in 0..SWEEPS {
            for parameter in 0..PARAMETERS {
                let row = &quadratic.matrix[parameter];
                let others: f64 = (0..PARAMETERS)
                    .filter(|other| *other != parameter)
                    .map(|other| row[other] * theta[other])
                    .sum();
                theta[parameter] =
                    ((quadratic.target[parameter] - others) / row[parameter]).max(0.0);
            }
        }
        theta
    }

    /// Responses whose first token comes sooner the longer their prompt,
    /// which only a negative prefill rate explains, and whose decode
    /// speeds up with context.
    fn contrary() -> Vec<Observation> {
        (1..=40)
            .map(|step| {
                let uncached = 500.0 * f64::from(step);
                let mut row = [0.0; PARAMETERS];
                row[OVERHEAD] = 1.0;
                row[PREFILL] = uncached;
                row[PREFILL_CONTEXT] = uncached * uncached / 2.0 / 1_000.0;
                row[DECODE] = 100.0;
                row[DECODE_CONTEXT] = 100.0 * uncached / 1_000.0;
                Observation {
                    row,
                    seconds: 8.0 - uncached / 10_000.0,
                    weight: 1.0,
                }
            })
            .collect()
    }

    #[test_case(GENERIC, 0.0 ; "generic_prior_at_no_context")]
    #[test_case(TRUTH, 8.0 ; "measured_prior_at_eight_thousand_tokens")]
    fn the_nonnegative_minimum_matches_a_brute_force_descent(prior: [f64; PARAMETERS], pivot: f64) {
        let observations = contrary();
        let reweights: Vec<Reweight> = observations
            .iter()
            .map(|observation| Reweight {
                expected: observation.seconds,
                robust: 1.0,
            })
            .collect();
        let quadratic = Quadratic::new(&observations, &reweights, &Prior::new(prior, pivot));

        let exact = quadratic.minimize_nonnegative();
        let oracle = descended(&quadratic);
        let (found, expected) = (quadratic.objective(&exact), quadratic.objective(&oracle));
        assert!(exact.iter().all(|rate| *rate >= 0.0), "{exact:?}");
        assert!(exact.contains(&0.0), "{exact:?}");
        for (parameter, rate) in exact.iter().enumerate() {
            let row = &quadratic.matrix[parameter];
            let slope = dot(row, &exact) - quadratic.target[parameter];
            let scale = quadratic.target[parameter].abs()
                + row
                    .iter()
                    .zip(&exact)
                    .map(|(a, b)| (a * b).abs())
                    .sum::<f64>();
            let tolerance = 1e-9 * scale;
            if *rate > 0.0 {
                assert!(slope.abs() <= tolerance, "{parameter}: {slope} {exact:?}");
            } else {
                assert!(slope >= -tolerance, "{parameter}: {slope} {exact:?}");
            }
        }
        assert!(
            found <= expected + 1e-9 * expected.abs(),
            "{found} > {expected}: {exact:?} {oracle:?}"
        );
    }
}
