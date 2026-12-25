use std::collections::HashMap;
use std::error::Error;
use std::path::Path as FilePath;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::delete;
use axum::{Extension, Json, Router};
use caudra_agent::speed::{
    Bands, EndpointSpeed, SamplePoint, SpeedEstimate, StoredSpeed, fit_stored, now_ms,
    stored_speeds,
};
use caudra_config::config_file::load_global_config;
use caudra_config::models::ModelsConfig;
use caudra_config::named_endpoint::host_is_loopback;
use caudra_storage::sessions::SessionError;
use caudra_storage::speed_samples::{EndpointKind, SpeedEndpoint, SpeedSamples};
use http::StatusCode;
use serde::Serialize;
use thiserror::Error;
use tokio::task::{self, JoinError};
use url::Url;

use super::{ManageGuard, ManageRefusal};
use crate::node::NodeState;
use crate::precondition::refused;

pub(super) const READ_OPERATION: &str = "speed.read";
pub(super) const RESET_OPERATION: &str = "speed.reset";
pub(super) const SPEED_PATH: &str = "/manage/speed";
pub(super) const ENDPOINT_PATH: &str = "/manage/speed/endpoints/{id}";
/// The shape of every answer under `manage/speed`. Raised when a field
/// changes meaning or goes; a new field is only added.
const SPEED_VERSION: u32 = 1;
/// Newest responses of an endpoint its answer plots.
const MAX_POINTS: usize = 500;
/// How long a fit answers polls before it is fitted again at the time of
/// asking, unless its samples changed first. Next to a half-life of a day
/// or more, a minute moves no estimate.
const FIT_REUSE_MS: u64 = 60_000;
const UNAVAILABLE: &str = "speed_unavailable";
const MISSING: &str = "speed_endpoint_missing";
const INVALID: &str = "speed_endpoint_invalid";

#[derive(Debug, Error)]
enum SpeedError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Worker(#[from] JoinError),
    #[error(transparent)]
    Refused(#[from] ManageRefusal),
    #[error("No measured endpoint has this ID")]
    Missing,
    #[error("An endpoint ID is a number")]
    Invalid,
}

impl IntoResponse for SpeedError {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(refusal) => refusal.into_response(),
            Self::Missing => refused(StatusCode::NOT_FOUND, &self.to_string(), MISSING),
            Self::Invalid => refused(StatusCode::BAD_REQUEST, &self.to_string(), INVALID),
            Self::Storage(_) | Self::Worker(_) => {
                tracing::error!(error = %self, "could not reach the speed samples");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not reach the speed samples on this node",
                    UNAVAILABLE,
                )
            }
        }
    }
}

#[derive(Serialize)]
struct Report {
    version: u32,
    half_life_days: u32,
    endpoints: Vec<Summary>,
}

#[derive(Serialize)]
struct Detail {
    version: u32,
    endpoint: Summary,
    /// Newest first.
    points: Vec<SamplePoint>,
}

#[derive(Serialize)]
struct Summary {
    id: i64,
    kind: EndpointKind,
    provider: String,
    origin: Option<String>,
    model: String,
    fast: bool,
    /// The origin's host is a loopback address.
    local: bool,
    last_used_ms: u64,
    samples: u64,
    #[serde(flatten)]
    speed: EndpointSpeed,
    /// At the reference context.
    rates: Option<SpeedEstimate>,
    /// For a prompt of the reference context, none of it cached, after the
    /// reference reasoning.
    ttft_s: Option<f64>,
    /// 80% confidence intervals of `rates`, the overhead and `ttft_s`.
    bands: Option<Bands>,
}

impl Summary {
    fn new(StoredSpeed { stored, speed }: StoredSpeed) -> Self {
        let SpeedEndpoint {
            kind,
            provider,
            origin,
            model,
            fast,
            ..
        } = stored.endpoint;
        Self {
            id: stored.id,
            kind,
            local: Url::parse(&origin).is_ok_and(|url| host_is_loopback(&url)),
            origin: Some(origin).filter(|origin| !origin.is_empty()),
            provider,
            model,
            fast,
            last_used_ms: stored.last_used_ms,
            samples: stored.samples,
            rates: speed.reference_rates(),
            ttft_s: speed.reference_ttft().map(|ttft| ttft.as_secs_f64()),
            bands: speed.reference_bands(),
            speed,
        }
    }
}

#[derive(Serialize)]
struct Reset {
    removed: u64,
}

/// Each endpoint's fit from its own samples, kept across polls until its
/// samples or the half-life change, or [`FIT_REUSE_MS`] passes, so a poll
/// refits only what changed.
#[derive(Default)]
pub(crate) struct SpeedFits(Mutex<HashMap<i64, CachedFit>>);

struct CachedFit {
    key: FitKey,
    speed: EndpointSpeed,
}

#[derive(PartialEq)]
struct FitKey {
    samples: u64,
    newest_sample: i64,
    half_life: Duration,
    period: u64,
}

impl SpeedFits {
    fn summaries(
        &self,
        store: &SpeedSamples,
        now_ms: u64,
        half_life: Duration,
    ) -> Result<Vec<Summary>, SessionError> {
        let mut fits = self.lock();
        let fitted = stored_speeds(store, now_ms, half_life, |stored| {
            let key = FitKey {
                samples: stored.samples,
                newest_sample: stored.newest_sample,
                half_life,
                period: now_ms / FIT_REUSE_MS,
            };
            if let Some(cached) = fits.get(&stored.id).filter(|cached| cached.key == key) {
                return Ok(cached.speed.clone());
            }
            let speed = fit_stored(store, stored, now_ms, half_life)?;
            fits.insert(
                stored.id,
                CachedFit {
                    key,
                    speed: speed.clone(),
                },
            );
            Ok(speed)
        })?;
        fits.retain(|id, _| fitted.iter().any(|fit| fit.stored.id == *id));
        Ok(fitted.into_iter().map(Summary::new).collect())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<i64, CachedFit>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(SPEED_PATH, delete(reset_all).get(report))
        .route(ENDPOINT_PATH, delete(reset_endpoint).get(detail))
}

async fn report(State(state): State<Arc<NodeState>>) -> Result<Json<Report>, SpeedError> {
    Ok(Json(
        task::spawn_blocking(move || {
            let models = models(state.config_path.as_deref());
            let endpoints = match SpeedSamples::open_read_only(&state.state_dir)? {
                Some(store) => {
                    state
                        .speed_fits
                        .summaries(&store, now_ms(), models.speed_half_life())?
                }
                None => Vec::new(),
            };
            Ok::<_, SessionError>(Report {
                version: SPEED_VERSION,
                half_life_days: models.speed_half_life_days,
                endpoints,
            })
        })
        .await??,
    ))
}

async fn detail(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<Detail>, SpeedError> {
    let id = endpoint_id(&id)?;
    task::spawn_blocking(move || {
        let store = SpeedSamples::open_read_only(&state.state_dir)?.ok_or(SpeedError::Missing)?;
        let half_life = models(state.config_path.as_deref()).speed_half_life();
        let endpoint = state
            .speed_fits
            .summaries(&store, now_ms(), half_life)?
            .into_iter()
            .find(|summary| summary.id == id)
            .ok_or(SpeedError::Missing)?;
        let points = store
            .newest(id, MAX_POINTS)?
            .iter()
            .map(|sample| endpoint.speed.point(sample))
            .collect();
        Ok(Json(Detail {
            version: SPEED_VERSION,
            endpoint,
            points,
        }))
    })
    .await?
}

/// The `[models]` settings, the defaults when the global config is absent or
/// unreadable.
fn models(config_path: Option<&FilePath>) -> ModelsConfig {
    let configured = || -> Result<ModelsConfig, Box<dyn Error>> {
        let Some(path) = config_path else {
            return Ok(ModelsConfig::default());
        };
        Ok(load_global_config(path)?.settings.models.resolve()?)
    };
    configured().unwrap_or_else(|error| {
        tracing::warn!(%error, "speed settings unreadable; using the defaults");
        ModelsConfig::default()
    })
}

fn endpoint_id(id: &str) -> Result<i64, SpeedError> {
    id.parse().map_err(|_| SpeedError::Invalid)
}

async fn reset_endpoint(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(id): Path<String>,
) -> Result<Json<Reset>, SpeedError> {
    let id = endpoint_id(&id)?;
    reset(state, guard, move |store| {
        Ok(u64::from(store.reset(id, now_ms())?))
    })
    .await
}

async fn reset_all(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
) -> Result<Json<Reset>, SpeedError> {
    reset(state, guard, |store| store.reset_all(now_ms())).await
}

async fn reset(
    state: Arc<NodeState>,
    guard: ManageGuard,
    remove: impl FnOnce(&SpeedSamples) -> Result<u64, SessionError> + Send + 'static,
) -> Result<Json<Reset>, SpeedError> {
    let removed = task::spawn_blocking(move || {
        guard.commit(|| remove(&SpeedSamples::open(&state.state_dir)?))
    })
    .await???;
    Ok(Json(Reset { removed }))
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt::Display;
    use std::fs;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_config::models::DEFAULT_SPEED_HALF_LIFE_DAYS;
    use caudra_storage::sessions::SESSIONS_DB_FILE;
    use caudra_storage::speed_samples::{
        EndpointKind, SAMPLE_UNSTREAMED, SampleOutcome, SpeedEndpoint, SpeedSample, SpeedSamples,
    };
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{FIT_REUSE_MS, INVALID, MAX_POINTS, MISSING, SPEED_PATH, SPEED_VERSION, now_ms};
    use crate::Access;
    use crate::test_server::{Reply, TestServer, self_path};

    const MODEL: &str = "test-model";
    const PROVIDER: &str = "anthropic";
    const OTHER_PROVIDER: &str = "openai";
    const LOCAL_ORIGIN: &str = "http://127.0.0.1:8080";
    const SPACING_MS: u64 = 1_000;
    const CONFIGURED_DAYS: u32 = 7;
    const QUEUED_BEHIND: u32 = 2;
    const SUMMARY_FIELDS: [&str; 24] = [
        "id",
        "kind",
        "provider",
        "origin",
        "model",
        "fast",
        "local",
        "last_used_ms",
        "samples",
        "status",
        "buffered",
        "decodes",
        "confidence",
        "effective_samples",
        "reference_context",
        "reference_reasoning",
        "theta",
        "spread",
        "reasoning_spread",
        "bytes_per_token",
        "covariance",
        "rates",
        "ttft_s",
        "bands",
    ];
    const POINT_FIELDS: [&str; 18] = [
        "at_ms",
        "outcome",
        "purpose",
        "effort",
        "buffered",
        "in_flight",
        "uncached",
        "cached",
        "output",
        "reasoning",
        "responses",
        "visible_span_s",
        "context",
        "decode_context",
        "ttft_s",
        "decode_tps",
        "total_s",
        "predicted_total_s",
    ];

    fn request(server: &TestServer, method: Method, path: &str) -> Reply {
        server.send(method, &self_path(path), |request| {
            request.bearer_auth(server.server.secret().expose())
        })
    }

    fn send(server: &TestServer, method: Method, path: &str) -> Result<Value, Box<dyn Error>> {
        let Reply { status, body, .. } = request(server, method, path);
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(serde_json::from_str(&body)?)
    }

    /// What `read` answers when every request it makes reuses the same fits.
    fn within_one_fit<T>(
        read: impl Fn() -> Result<T, Box<dyn Error>>,
    ) -> Result<T, Box<dyn Error>> {
        loop {
            let period = now_ms() / FIT_REUSE_MS;
            let answer = read()?;
            if now_ms() / FIT_REUSE_MS == period {
                return Ok(answer);
            }
        }
    }

    fn endpoint_path(id: impl Display) -> String {
        format!("{SPEED_PATH}/endpoints/{id}")
    }

    fn keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        keys.sort_unstable();
        keys
    }

    fn sorted<const N: usize>(mut fields: [&'static str; N]) -> Vec<&'static str> {
        fields.sort_unstable();
        fields.to_vec()
    }

    fn endpoint(provider: &str, origin: &str) -> SpeedEndpoint {
        SpeedEndpoint {
            kind: EndpointKind::Chat,
            provider: provider.into(),
            origin: origin.into(),
            tier: String::new(),
            model: MODEL.into(),
            fast: false,
        }
    }

    /// A streamed response that times its prefill and decode.
    fn streamed(endpoint: SpeedEndpoint, recorded_at_ms: u64) -> SpeedSample {
        SpeedSample {
            endpoint,
            recorded_at_ms,
            purpose: None,
            effort: None,
            outcome: SampleOutcome::Completed,
            flags: 0,
            in_flight: 1,
            head_us: Some(300_000),
            first_event_us: Some(800_000),
            first_content_us: Some(800_000),
            first_visible_us: Some(800_000),
            last_content_us: Some(2_800_000),
            done_us: 2_900_000,
            content_events: 100,
            thinking_bytes: 0,
            input: 1_000,
            cache_read: 0,
            cache_write: 0,
            output: 100,
            reasoning: 0,
            predicted_ttft_us: None,
            predicted_total_us: None,
            visible_bytes: None,
            responses: 1,
        }
    }

    /// A response that failed after its head, which times no rate.
    fn failed(endpoint: SpeedEndpoint, recorded_at_ms: u64) -> SpeedSample {
        SpeedSample {
            outcome: SampleOutcome::Errored,
            first_event_us: None,
            first_content_us: None,
            first_visible_us: None,
            last_content_us: None,
            content_events: 0,
            output: 0,
            ..streamed(endpoint, recorded_at_ms)
        }
    }

    /// A decision reply to the same model, read whole, sent behind another.
    fn decided(recorded_at_ms: u64) -> SpeedSample {
        SpeedSample {
            endpoint: SpeedEndpoint {
                kind: EndpointKind::Decision,
                ..endpoint(PROVIDER, LOCAL_ORIGIN)
            },
            flags: SAMPLE_UNSTREAMED,
            in_flight: QUEUED_BEHIND,
            first_content_us: Some(500_000),
            first_visible_us: Some(500_000),
            last_content_us: Some(500_000),
            done_us: 500_000,
            content_events: 1,
            output: 3,
            ..streamed(endpoint(PROVIDER, LOCAL_ORIGIN), recorded_at_ms)
        }
    }

    fn ids(report: &Value) -> Vec<Value> {
        report["endpoints"]
            .as_array()
            .map(|endpoints| endpoints.iter().map(|e| e["id"].clone()).collect())
            .unwrap_or_default()
    }

    fn find<'a>(
        report: &'a Value,
        provider: &str,
        kind: &str,
    ) -> Result<&'a Value, Box<dyn Error>> {
        Ok(report["endpoints"]
            .as_array()
            .ok_or("no endpoints")?
            .iter()
            .find(|e| e["provider"] == provider && e["kind"] == kind)
            .ok_or("no such endpoint")?)
    }

    #[test_case(None, DEFAULT_SPEED_HALF_LIFE_DAYS ; "default_half_life")]
    #[test_case(Some(CONFIGURED_DAYS), CONFIGURED_DAYS ; "configured_half_life")]
    fn a_node_without_samples_reports_none_and_creates_nothing(
        configured: Option<u32>,
        expected: u32,
    ) -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config_path = directory.path().join(CONFIG_FILE);
        if let Some(days) = configured {
            fs::write(
                &config_path,
                format!("version = {CONFIG_VERSION}\n[models]\nspeed_half_life_days = {days}\n"),
            )?;
        }
        let server = TestServer::start_with_access(Access {
            config_path: Some(config_path),
            idle: true,
            ..Access::default()
        });

        let report = send(&server, Method::GET, SPEED_PATH)?;

        assert_eq!(
            report,
            json!({"version": SPEED_VERSION, "half_life_days": expected, "endpoints": []})
        );
        assert!(
            !server
                .state_dir
                .path()
                .join(SESSIONS_DB_FILE)
                .try_exists()?
        );
        Ok(())
    }

    #[test]
    fn report_summarizes_each_endpoint_and_lends_a_prior_to_the_unmeasured()
    -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let store = SpeedSamples::open(&server.state_dir)?;
        let newest = now_ms();
        store.append(&streamed(endpoint(PROVIDER, LOCAL_ORIGIN), newest))?;
        store.append(&failed(endpoint(OTHER_PROVIDER, ""), newest))?;
        store.append(&decided(newest))?;
        store.append(&SpeedSample {
            in_flight: 1,
            ..decided(newest)
        })?;

        let report = send(&server, Method::GET, SPEED_PATH)?;

        assert_eq!(
            report["endpoints"].as_array().ok_or("no endpoints")?.len(),
            3
        );
        let measured = find(&report, PROVIDER, "chat")?;
        assert_eq!(keys(measured), sorted(SUMMARY_FIELDS));
        assert_eq!(measured["status"], "measured");
        assert_eq!(measured["decodes"], true);
        assert_eq!(measured["origin"], LOCAL_ORIGIN);
        assert_eq!(measured["local"], true);
        assert!(measured["theta"]["decode"].is_f64());
        assert!(measured["rates"]["prefill_tps"].is_f64());
        assert!(measured["rates"]["decode_tps"].is_f64());
        assert!(measured["ttft_s"].is_f64());
        assert!(measured["bands"]["decode_tps"]["low"].is_f64());
        assert_eq!(
            measured["covariance"].as_array().map(Vec::len),
            measured["theta"].as_object().map(|theta| theta.len())
        );
        let borrowed = find(&report, OTHER_PROVIDER, "chat")?;
        assert_eq!(borrowed["status"], "prior");
        assert_eq!(borrowed["origin"], Value::Null);
        assert_eq!(borrowed["local"], false);
        assert_eq!(borrowed["theta"], measured["theta"]);
        assert_eq!(borrowed["bands"], Value::Null);
        let decision = find(&report, PROVIDER, "decision")?;
        assert_eq!(decision["model"], MODEL);
        assert_eq!(decision["decodes"], false);
        assert_eq!(decision["rates"]["decode_tps"], Value::Null);
        assert_eq!(decision["bands"]["decode_tps"], Value::Null);
        assert!(decision["bands"]["ttft_s"]["high"].is_f64());
        Ok(())
    }

    #[test]
    fn an_endpoint_answers_its_summary_and_newest_points() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let store = SpeedSamples::open(&server.state_dir)?;
        let start = now_ms() - (MAX_POINTS as u64 + 1) * SPACING_MS;
        let mut newest = start;
        for index in 0..=MAX_POINTS as u64 {
            newest = start + index * SPACING_MS;
            store.append(&streamed(endpoint(PROVIDER, LOCAL_ORIGIN), newest))?;
        }
        store.append(&decided(newest))?;
        let (report, detail) = within_one_fit(|| {
            let report = send(&server, Method::GET, SPEED_PATH)?;
            let id = &find(&report, PROVIDER, "chat")?["id"];
            let detail = send(&server, Method::GET, &endpoint_path(id))?;
            Ok((report, detail))
        })?;

        let summary = find(&report, PROVIDER, "chat")?;
        assert_eq!(keys(&detail), ["endpoint", "points", "version"]);
        assert_eq!(detail["version"], SPEED_VERSION);
        assert_eq!(&detail["endpoint"], summary);
        assert_eq!(summary["samples"], MAX_POINTS + 1);
        let points = detail["points"].as_array().ok_or("no points")?;
        assert_eq!(points.len(), MAX_POINTS);
        assert_eq!(keys(&points[0]), sorted(POINT_FIELDS));
        assert_eq!(points[0]["at_ms"], newest);
        assert_eq!(points[0]["outcome"], "completed");
        assert_eq!(points[0]["in_flight"], 1);
        assert_eq!(points[0]["decode_context"], 1_050);
        assert_eq!(points[MAX_POINTS - 1]["at_ms"], start + SPACING_MS);
        let decision = find(&report, PROVIDER, "decision")?;
        let decided = send(&server, Method::GET, &endpoint_path(&decision["id"]))?;
        assert_eq!(decided["points"][0]["in_flight"], QUEUED_BEHIND);
        assert_eq!(decided["points"][0]["decode_tps"], Value::Null);
        Ok(())
    }

    #[test]
    fn a_new_sample_refits_its_endpoint_between_polls() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let store = SpeedSamples::open(&server.state_dir)?;
        let now = now_ms();
        store.append(&streamed(endpoint(PROVIDER, ""), now))?;
        let (before, again) = within_one_fit(|| {
            let before = send(&server, Method::GET, SPEED_PATH)?;
            Ok((before, send(&server, Method::GET, SPEED_PATH)?))
        })?;
        assert_eq!(again, before);

        store.append(&streamed(endpoint(PROVIDER, ""), now))?;
        let after = send(&server, Method::GET, SPEED_PATH)?;

        let effective = |report: &Value| report["endpoints"][0]["effective_samples"].as_f64();
        assert_eq!(after["endpoints"][0]["samples"], 2);
        assert!(effective(&after) > effective(&before));
        Ok(())
    }

    #[test_case(Method::GET, "unknown", StatusCode::BAD_REQUEST, INVALID ; "reading_a_malformed_id")]
    #[test_case(Method::DELETE, "unknown", StatusCode::BAD_REQUEST, INVALID ; "resetting_a_malformed_id")]
    #[test_case(Method::GET, "9999", StatusCode::NOT_FOUND, MISSING ; "reading_an_unknown_id")]
    fn an_endpoint_route_refuses_what_names_no_endpoint(
        method: Method,
        id: &str,
        status: StatusCode,
        kind: &str,
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        SpeedSamples::open(&server.state_dir)?
            .append(&streamed(endpoint(PROVIDER, ""), now_ms()))?;

        let reply = request(&server, method, &endpoint_path(id));

        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(serde_json::from_str::<Value>(&reply.body)?["kind"], kind);
        assert_eq!(ids(&send(&server, Method::GET, SPEED_PATH)?).len(), 1);
        Ok(())
    }

    #[test]
    fn resetting_one_endpoint_keeps_the_other_provider() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let store = SpeedSamples::open(&server.state_dir)?;
        let now = now_ms();
        store.append(&streamed(endpoint(PROVIDER, ""), now))?;
        store.append(&streamed(endpoint(OTHER_PROVIDER, ""), now))?;
        let before = ids(&send(&server, Method::GET, SPEED_PATH)?);
        let path = endpoint_path(before.first().ok_or("no endpoint")?);

        assert_eq!(send(&server, Method::DELETE, &path)?, json!({"removed": 1}));
        assert_eq!(send(&server, Method::DELETE, &path)?, json!({"removed": 0}));
        assert_eq!(ids(&send(&server, Method::GET, SPEED_PATH)?), before[1..]);
        Ok(())
    }

    #[test]
    fn resetting_all_removes_every_endpoint() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let store = SpeedSamples::open(&server.state_dir)?;
        let now = now_ms();
        store.append(&streamed(endpoint(PROVIDER, ""), now))?;
        store.append(&failed(endpoint(OTHER_PROVIDER, LOCAL_ORIGIN), now))?;

        assert_eq!(
            send(&server, Method::DELETE, SPEED_PATH)?,
            json!({"removed": 2})
        );
        assert_eq!(
            send(&server, Method::GET, SPEED_PATH)?["endpoints"],
            json!([])
        );
        Ok(())
    }
}
