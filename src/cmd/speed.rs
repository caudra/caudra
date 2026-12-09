use std::fmt::Write as _;
use std::time::Duration;

use caudra_agent::speed::{EndpointSpeed, Request, SpeedEstimate, SpeedStatus, stored_speeds};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::speed_samples::{EndpointKind, SpeedSamples, StoredEndpoint};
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
            kind: stored.endpoint.kind,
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
        if self.kind == EndpointKind::Decision {
            model.push_str(" (decision)");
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
                .and_then(|r| r.decode_tps)
                .map_or_else(|| MISSING.into(), |tps| format!("{tps:.1}")),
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

fn list(state: &StateDir, now: u64, half_life: Duration, json: bool) -> Result<String> {
    let rows: Vec<SpeedRow> = match SpeedSamples::open_read_only(state)? {
        Some(store) => stored_speeds(&store, now, half_life)?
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
    const MODEL: &str = "alpha";
    const OTHER_MODEL: &str = "beta";
    const TOKENS: u64 = 100;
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
        let stored = StoredEndpoint {
            id: 3,
            endpoint: SpeedEndpoint {
                kind,
                ..endpoint(MODEL)
            },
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
            decodes: kind == EndpointKind::Chat,
            spread: Some(Spread { p10: 0.8, p90: 1.4 }),
            newest_age: None,
            reference_context: TOKENS,
        };
        assert_eq!(
            SpeedRow::new(stored, speed).cells(NOW),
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
        assert_eq!(reset(&dir, Some(id), false).unwrap(), 1);
        assert!(
            reset(&dir, Some(id), false)
                .unwrap_err()
                .to_string()
                .contains(LIST_HINT)
        );
        let table = list(&dir, NOW, HALF_LIFE, false).unwrap();
        assert!(table.contains(DECISION_MODEL_CELL) && table.contains(OTHER_MODEL));
        assert!(!table.contains(MODEL_CELL) && table.contains("unknown"));
        assert_eq!(reset(&dir, None, true).unwrap(), 2);
        assert_eq!(list(&dir, NOW, HALF_LIFE, false).unwrap(), EMPTY);
    }
}
