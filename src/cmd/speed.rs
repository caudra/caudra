use std::fmt::Write as _;
use std::time::Duration;

use caudra_agent::speed::{
    EndpointSpeed, MAX_FIT_SAMPLES, Request, SpeedEstimate, SpeedStatus, prior_for, summarize,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::speed_samples::{SpeedSamples, StoredEndpoint};
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};
use serde::Serialize;

use super::{SECONDS_PER_DAY, speed_settings};
use crate::cli::SpeedAction;
use crate::startup::Startup;

const EMPTY: &str = "No speeds measured yet";
const MISSING: &str = "-";
const LIST_HINT: &str = "run `caudra models speed` to list endpoint IDs";
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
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
}

impl SpeedRow {
    fn new(stored: StoredEndpoint, speed: EndpointSpeed) -> Self {
        let rates = speed.rates_at(speed.reference_context);
        let ttft_s = speed
            .predict(&Request {
                uncached: speed.reference_context,
                cached: 0,
                expected_output: 1,
            })
            .map(|p| p.ttft.as_secs_f64());
        Self {
            id: stored.id,
            model: stored.endpoint.model,
            provider: stored.endpoint.provider,
            origin: stored.endpoint.origin,
            tier: stored.endpoint.tier,
            fast: stored.endpoint.fast,
            last_used_ms: stored.last_used_ms,
            samples: stored.samples,
            speed,
            rates,
            ttft_s,
        }
    }

    fn cells(&self, now: u64) -> [String; HEADINGS.len()] {
        let mut model = format!("{}/{}", self.provider, self.model);
        if self.fast {
            model.push_str(" (fast)");
        }
        if !self.origin.is_empty() {
            let _ = write!(model, " @ {}", self.origin);
        }
        let mut status = match self.speed.status {
            SpeedStatus::Unknown => "unknown",
            SpeedStatus::Prior => "prior",
            SpeedStatus::Stale => "stale",
            SpeedStatus::Measured => "measured",
        }
        .to_owned();
        if self.speed.buffered {
            status.push_str(" (buffered)");
        }
        let seconds = |value: f64| format!("{value:.2}s");
        [
            self.id.to_string(),
            model,
            self.rates
                .as_ref()
                .map_or_else(|| MISSING.into(), |r| format!("{:.1}", r.prefill_tps)),
            self.rates
                .as_ref()
                .map_or_else(|| MISSING.into(), |r| format!("{:.1}", r.decode_tps)),
            self.speed
                .theta
                .as_ref()
                .map_or_else(|| MISSING.into(), |t| seconds(t.overhead)),
            self.ttft_s.map_or_else(|| MISSING.into(), seconds),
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

fn report(store: &SpeedSamples, now: u64, half_life: Duration) -> Result<Vec<SpeedRow>> {
    let endpoints = store.endpoints()?;
    let mut fits = Vec::with_capacity(endpoints.len());
    let mut measured = Vec::new();
    for stored in endpoints {
        let samples = store.newest(stored.id, MAX_FIT_SAMPLES)?;
        let speed = summarize(&samples, now, half_life, None);
        if speed.status != SpeedStatus::Unknown {
            measured.push((stored.endpoint.clone(), speed.clone()));
        }
        fits.push((stored, speed));
    }
    Ok(fits
        .into_iter()
        .map(|(stored, mut speed)| {
            if speed.status == SpeedStatus::Unknown
                && let Some(prior) = prior_for(&stored.endpoint, &measured)
            {
                speed = summarize(&[], now, half_life, Some(&prior));
            }
            SpeedRow::new(stored, speed)
        })
        .collect())
}

fn list(state: &StateDir, now: u64, half_life: Duration, json: bool) -> Result<String> {
    let rows = match SpeedSamples::open_read_only(state)? {
        Some(store) => report(&store, now, half_life)?,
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

fn reset(state: &StateDir, endpoint_id: Option<i64>, all: bool) -> Result<u64> {
    let store = SpeedSamples::open(state)?;
    match (endpoint_id, all) {
        (None, true) => Ok(store.reset_all()?),
        (Some(id), false) if store.reset(id)? => Ok(1),
        (Some(id), false) => bail!("Unknown endpoint ID {id}; {LIST_HINT}"),
        _ => bail!("Pass one endpoint ID or --all"),
    }
}

pub(super) fn run(startup: &Startup, json: bool, action: Option<SpeedAction>) -> Result<()> {
    let state = StateDir::resolve().context("resolve data directory")?;
    if let Some(SpeedAction::Reset { endpoint_id, all }) = action {
        let removed = reset(&state, endpoint_id, all)?;
        println!("Endpoints removed: {removed}");
    } else {
        let (_, half_life) = speed_settings(startup)?;
        println!("{}", list(&state, now_millis(), half_life, json)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{EMPTY, LIST_HINT, SpeedRow, list, reset};
    use caudra_agent::speed::{EndpointSpeed, SpeedStatus, Spread, Theta};
    use caudra_storage::StateDir;
    use caudra_storage::speed_samples::{
        SampleOutcome, SpeedEndpoint, SpeedSample, SpeedSamples, StoredEndpoint,
    };
    use serde_json::Value;
    use std::time::Duration;
    use tempfile::TempDir;
    use test_case::test_case;

    const NOW: u64 = 70_000;
    const LAST_USED: u64 = 10_000;
    const HALF_LIFE: Duration = Duration::from_secs(super::SECONDS_PER_DAY);
    const MODEL: &str = "alpha";
    const OTHER_MODEL: &str = "beta";
    const TOKENS: u64 = 100;
    const FIRST_US: u64 = 200_000;
    const DONE_US: u64 = 300_000;

    fn endpoint(model: &str) -> SpeedEndpoint {
        SpeedEndpoint {
            provider: "local".into(),
            model: model.into(),
            origin: "http://localhost".into(),
            tier: String::new(),
            fast: true,
        }
    }

    #[test_case(true, "measured (buffered)"; "buffered")]
    #[test_case(false, "measured"; "streaming")]
    fn speed_row_formats_reference_request(buffered: bool, status: &str) {
        let stored = StoredEndpoint {
            id: 3,
            endpoint: endpoint(MODEL),
            last_used_ms: LAST_USED,
            samples: 8,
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
            }),
            confidence: 1.0,
            effective_samples: 8.0,
            buffered,
            spread: Some(Spread { p10: 0.8, p90: 1.4 }),
            newest_age: None,
            reference_context: TOKENS,
        };
        assert_eq!(
            SpeedRow::new(stored, speed).cells(NOW),
            [
                "3",
                "local/alpha (fast) @ http://localhost",
                "1000.0",
                "50.0",
                "0.20s",
                "0.30s",
                "0.8x–1.4x",
                status,
                "8",
                "1m ago"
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
            head_us: None,
            first_event_us: None,
            first_content_us: Some(FIRST_US),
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
        };
        store.append(&sample).unwrap();
        store
            .append(&SpeedSample {
                endpoint: endpoint(OTHER_MODEL),
                outcome: other_outcome,
                ..sample
            })
            .unwrap();
        drop(store);
        let table = list(&dir, NOW, HALF_LIFE, false).unwrap();
        assert!(table.contains(MODEL) && table.contains(OTHER_MODEL));
        let rows: Vec<Value> =
            serde_json::from_str(&list(&dir, NOW, HALF_LIFE, true).unwrap()).unwrap();
        let measured = rows.iter().find(|row| row["model"] == MODEL).unwrap();
        let borrowed = rows.iter().find(|row| row["model"] == OTHER_MODEL).unwrap();
        assert_eq!(measured["status"], "measured");
        assert_eq!(borrowed["status"], "prior");
        let id = measured["id"].as_i64().unwrap();
        assert_eq!(reset(&dir, Some(id), false).unwrap(), 1);
        assert!(
            reset(&dir, Some(id), false)
                .unwrap_err()
                .to_string()
                .contains(LIST_HINT)
        );
        let table = list(&dir, NOW, HALF_LIFE, false).unwrap();
        assert!(!table.contains(MODEL) && table.contains(OTHER_MODEL) && table.contains("unknown"));
        assert_eq!(reset(&dir, None, true).unwrap(), 1);
        assert_eq!(list(&dir, NOW, HALF_LIFE, false).unwrap(), EMPTY);
    }
}
