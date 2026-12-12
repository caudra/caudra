use std::fmt::Write as _;
use std::time::Duration;

use caudra_agent::speed::{
    Bands, EndpointSpeed, Interval, SpeedEstimate, fit_stored, stored_speeds,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::speed_samples::{EndpointKind, SpeedSamples, StoredEndpoint};
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};
use serde::Serialize;

use super::measurement_settings;
use crate::cli::SpeedAction;
use crate::startup::Startup;

const EMPTY: &str = "No speeds measured yet";
const MISSING: &str = "-";
const LIST_HINT: &str = "run `caudra models speed` to list endpoint IDs";
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: u64 = 24 * SECONDS_PER_HOUR;
const HEADINGS: [&str; 10] = [
    "ID",
    "MODEL",
    "PREFILL tok/s",
    "DECODE tok/s",
    "OVERHEAD",
    "TTFT",
    "SPREAD",
    "STATUS",
    "SAMPLES",
    "LAST USED",
];

#[derive(Serialize)]
struct SpeedRow {
    id: i64,
    kind: EndpointKind,
    model: String,
    provider: String,
    origin: String,
    tier: String,
    fast: bool,
    last_used_ms: u64,
    samples: u64,
    #[serde(flatten)]
    speed: EndpointSpeed,
    rates: Option<SpeedEstimate>,
    ttft_s: Option<f64>,
    /// 80% confidence intervals of `rates`, the overhead and `ttft_s`.
    bands: Option<Bands>,
}

impl SpeedRow {
    fn new(stored: StoredEndpoint, speed: EndpointSpeed) -> Self {
        Self {
            id: stored.id,
            kind: stored.endpoint.kind,
            model: stored.endpoint.model,
            provider: stored.endpoint.provider,
            origin: stored.endpoint.origin,
            tier: stored.endpoint.tier,
            fast: stored.endpoint.fast,
            last_used_ms: stored.last_used_ms,
            samples: stored.samples,
            rates: speed.reference_rates(),
            ttft_s: speed.reference_ttft().map(|ttft| ttft.as_secs_f64()),
            bands: speed.reference_bands(),
            speed,
        }
    }

    fn cells(&self, now: u64) -> [String; HEADINGS.len()] {
        let mut model = format!("{}/{}", self.provider, self.model);
        if self.fast {
            model.push_str(" (fast)");
        }
        if self.kind == EndpointKind::Decision {
            model.push_str(" (decision)");
        }
        if !self.origin.is_empty() {
            let _ = write!(model, " @ {}", self.origin);
        }
        let mut status = self.speed.status.as_str().to_owned();
        if self.speed.buffered {
            status.push_str(" (buffered)");
        }
        let bands = self.bands.as_ref();
        let rate = |value: Option<f64>, band: Option<&Interval>| {
            value.map_or_else(
                || MISSING.into(),
                |value| with_band(format!("{value:.1}"), band, |end| format!("{end:.0}")),
            )
        };
        let seconds = |value: Option<f64>, band: Option<&Interval>| {
            value.map_or_else(
                || MISSING.into(),
                |value| with_band(format!("{value:.2}s"), band, |end| format!("{end:.2}")),
            )
        };
        [
            self.id.to_string(),
            model,
            rate(
                self.rates.as_ref().map(|r| r.prefill_tps),
                bands.map(|b| &b.prefill_tps),
            ),
            rate(
                self.rates.as_ref().and_then(|r| r.decode_tps),
                bands.and_then(|b| b.decode_tps.as_ref()),
            ),
            seconds(
                self.speed.theta.as_ref().map(|t| t.overhead),
                bands.map(|b| &b.overhead_s),
            ),
            seconds(self.ttft_s, bands.map(|b| &b.ttft_s)),
            self.speed.spread.as_ref().map_or_else(
                || MISSING.into(),
                |s| format!("{:.1}x–{:.1}x", s.p10, s.p90),
            ),
            status,
            self.samples.to_string(),
            relative_age(now.saturating_sub(self.last_used_ms)),
        ]
    }
}

fn with_band(value: String, band: Option<&Interval>, end: impl Fn(f64) -> String) -> String {
    match band {
        Some(band) => format!("{value} ({}–{})", end(band.low), end(band.high)),
        None => value,
    }
}

fn relative_age(ms: u64) -> String {
    let secs = Duration::from_millis(ms).as_secs();
    let (unit, suffix) = [
        (SECONDS_PER_DAY, "d"),
        (SECONDS_PER_HOUR, "h"),
        (SECONDS_PER_MINUTE, "m"),
    ]
    .into_iter()
    .find(|&(unit, _)| secs >= unit)
    .unwrap_or((1, "s"));
    format!("{}{suffix} ago", secs / unit)
}

fn list(state: &StateDir, now: u64, half_life: Duration, json: bool) -> Result<String> {
    let rows: Vec<SpeedRow> = match SpeedSamples::open_read_only(state)? {
        Some(store) => stored_speeds(&store, now, half_life, |stored| {
            fit_stored(&store, stored, now, half_life)
        })?
        .into_iter()
        .map(|fit| SpeedRow::new(fit.stored, fit.speed))
        .collect(),
        None => Vec::new(),
    };
    if json {
        return Ok(serde_json::to_string_pretty(&rows)?);
    }
    if rows.is_empty() {
        return Ok(EMPTY.into());
    }
    let cells: Vec<_> = std::iter::once(HEADINGS.map(str::to_owned))
        .chain(rows.iter().map(|row| row.cells(now)))
        .collect();
    let mut widths = [0; HEADINGS.len()];
    for row in &cells {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in cells {
        if !out.is_empty() {
            out.push('\n');
        }
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == widths.len() {
                out.push_str(cell);
            } else {
                write!(out, "{cell:width$}  ", width = widths[i])?;
            }
        }
    }
    Ok(out)
}

fn reset(state: &StateDir, endpoint_id: Option<i64>, all: bool, now: u64) -> Result<u64> {
    let store = SpeedSamples::open(state)?;
    match (endpoint_id, all) {
        (None, true) => Ok(store.reset_all(now)?),
        (Some(id), false) if store.reset(id, now)? => Ok(1),
        (Some(id), false) => bail!("Unknown endpoint ID {id}; {LIST_HINT}"),
        _ => bail!("Pass one endpoint ID or --all"),
    }
}

pub(super) fn run(startup: &Startup, json: bool, action: Option<SpeedAction>) -> Result<()> {
    let state = StateDir::resolve().context("resolve data directory")?;
    if let Some(SpeedAction::Reset { endpoint_id, all }) = action {
        let removed = reset(&state, endpoint_id, all, now_millis())?;
        println!("Endpoints removed: {removed}");
    } else {
        let (_, half_life, _) = measurement_settings(startup)?;
        println!("{}", list(&state, now_millis(), half_life, json)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{EMPTY, LIST_HINT, SpeedRow, list, reset};
    use caudra_agent::speed::{Covariance, EndpointSpeed, SpeedStatus, Spread, Theta};
    use caudra_storage::StateDir;
    use caudra_storage::speed_samples::{
        EndpointKind, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample, SpeedSamples,
        StoredEndpoint,
    };
    use serde_json::Value;
    use std::time::Duration;
    use tempfile::TempDir;
    use test_case::test_case;

    const NOW: u64 = 70_000;
    const LAST_USED: u64 = 10_000;
    const HALF_LIFE: Duration = Duration::from_secs(super::SECONDS_PER_DAY);
    const RESET_AT: u64 = NOW;
    const MODEL: &str = "alpha";
    const OTHER_MODEL: &str = "beta";
    const TOKENS: u64 = 100;
    /// Only the overhead is uncertain, so only it and the first token, which
    /// includes it, get a band wider than their estimate.
    const OVERHEAD_VARIANCE: f64 = 0.01;
    const FIRST_US: u64 = 200_000;
    const DONE_US: u64 = 300_000;
    const MODEL_CELL: &str = "local/alpha (fast) @ http://localhost";
    const DECISION_MODEL_CELL: &str = "local/alpha (fast) (decision) @ http://localhost";

    fn endpoint(model: &str) -> SpeedEndpoint {
        SpeedEndpoint {
            kind: EndpointKind::Chat,
            provider: "local".into(),
            model: model.into(),
            origin: "http://localhost".into(),
            tier: String::new(),
            fast: true,
        }
    }

    fn speed_row(kind: EndpointKind, buffered: bool, covariance: Option<Covariance>) -> SpeedRow {
        let stored = StoredEndpoint {
            id: 3,
            endpoint: SpeedEndpoint {
                kind,
                ..endpoint(MODEL)
            },
            last_used_ms: LAST_USED,
            samples: 8,
            newest_sample: 8,
        };
        let speed = EndpointSpeed {
            status: SpeedStatus::Measured,
            theta: Some(Theta {
                overhead: 0.2,
                prefill: 0.001,
                prefill_context: 0.0,
                cached: 0.0,
                decode: 0.02,
                decode_context: 0.0,
                reasoning: 0.02,
                queue: 0.0,
                shared_decode: 0.0,
            }),
            confidence: 1.0,
            effective_samples: 8.0,
            buffered,
            decodes: kind == EndpointKind::Chat,
            spread: Some(Spread { p10: 0.8, p90: 1.4 }),
            reasoning_spread: Some(Spread { p10: 0.7, p90: 1.6 }),
            covariance,
            newest_age: None,
            reference_context: TOKENS,
            reference_reasoning: 0,
            bytes_per_token: 4.0,
            burst_floor_us: None,
        };
        SpeedRow::new(stored, speed)
    }

    #[test_case(EndpointKind::Chat, true, "measured (buffered)", MODEL_CELL, "50.0"; "buffered")]
    #[test_case(EndpointKind::Chat, false, "measured", MODEL_CELL, "50.0"; "streaming")]
    #[test_case(EndpointKind::Decision, false, "measured", DECISION_MODEL_CELL, "-"; "decision")]
    fn speed_row_formats_reference_request(
        kind: EndpointKind,
        buffered: bool,
        status: &str,
        model: &str,
        decode: &str,
    ) {
        assert_eq!(
            speed_row(kind, buffered, None).cells(NOW),
            [
                "3",
                model,
                "1000.0",
                decode,
                "0.20s",
                "0.30s",
                "0.8x–1.4x",
                status,
                "8",
                "1m ago"
            ]
        );
    }

    #[test]
    fn speed_row_brackets_the_estimates_its_covariance_leaves_uncertain() {
        let mut covariance = Covariance::default();
        covariance[0][0] = OVERHEAD_VARIANCE;
        let cells = speed_row(EndpointKind::Chat, false, Some(covariance)).cells(NOW);
        assert_eq!(
            cells[2..6],
            [
                "1000.0 (1000–1000)",
                "50.0 (50–50)",
                "0.20s (0.11–0.38)",
                "0.30s (0.20–0.46)"
            ]
        );
    }

    #[test_case(false, EMPTY; "table")]
    #[test_case(true, "[]"; "json")]
    fn speed_list_leaves_missing_database_absent(json: bool, expected: &str) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        assert_eq!(list(&dir, NOW, HALF_LIFE, json).unwrap(), expected);
        assert!(SpeedSamples::open_read_only(&dir).unwrap().is_none());
    }

    #[test_case(SampleOutcome::Errored; "errored_borrows_prior")]
    #[test_case(SampleOutcome::Cancelled; "cancelled_borrows_prior")]
    fn speed_list_and_reset_by_reported_id(other_outcome: SampleOutcome) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        let store = SpeedSamples::open(&dir).unwrap();
        let sample = SpeedSample {
            endpoint: endpoint(MODEL),
            recorded_at_ms: LAST_USED,
            purpose: None,
            effort: None,
            outcome: SampleOutcome::Completed,
            flags: 0,
            in_flight: 1,
            head_us: None,
            first_event_us: None,
            first_content_us: Some(FIRST_US),
            first_visible_us: Some(FIRST_US),
            last_content_us: Some(DONE_US),
            done_us: DONE_US,
            content_events: 8,
            thinking_bytes: 0,
            input: TOKENS,
            cache_read: 0,
            cache_write: 0,
            output: TOKENS,
            reasoning: 0,
            predicted_ttft_us: None,
            predicted_total_us: None,
            visible_bytes: None,
            responses: 1,
        };
        store.append(&sample).unwrap();
        store
            .append(&SpeedSample {
                endpoint: endpoint(OTHER_MODEL),
                outcome: other_outcome,
                ..sample.clone()
            })
            .unwrap();
        store
            .append(&SpeedSample {
                endpoint: SpeedEndpoint {
                    kind: EndpointKind::Decision,
                    ..endpoint(MODEL)
                },
                flags: SAMPLE_UNSTREAMED,
                first_content_us: Some(DONE_US),
                first_visible_us: Some(DONE_US),
                content_events: 1,
                ..sample
            })
            .unwrap();
        drop(store);
        let table = list(&dir, NOW, HALF_LIFE, false).unwrap();
        assert!(table.contains(MODEL) && table.contains(OTHER_MODEL));
        let rows: Vec<Value> =
            serde_json::from_str(&list(&dir, NOW, HALF_LIFE, true).unwrap()).unwrap();
        let of = |model: &str, kind: &str| {
            rows.iter()
                .find(|row| row["model"] == model && row["kind"] == kind)
                .unwrap()
        };
        let measured = of(MODEL, "chat");
        let borrowed = of(OTHER_MODEL, "chat");
        let decision = of(MODEL, "decision");
        assert_eq!(measured["status"], "measured");
        assert_eq!(measured["decodes"], true);
        assert_eq!(borrowed["status"], "prior");
        assert_eq!(decision["decodes"], false);
        assert_eq!(decision["rates"]["decode_tps"], Value::Null);
        let id = measured["id"].as_i64().unwrap();
        assert_eq!(reset(&dir, Some(id), false, RESET_AT).unwrap(), 1);
        assert!(
            reset(&dir, Some(id), false, RESET_AT)
                .unwrap_err()
                .to_string()
                .contains(LIST_HINT)
        );
        let table = list(&dir, NOW, HALF_LIFE, false).unwrap();
        assert!(table.contains(DECISION_MODEL_CELL) && table.contains(OTHER_MODEL));
        assert!(!table.contains(MODEL_CELL) && table.contains("unknown"));
        assert_eq!(reset(&dir, None, true, RESET_AT).unwrap(), 2);
        assert_eq!(list(&dir, NOW, HALF_LIFE, false).unwrap(), EMPTY);
    }
}
