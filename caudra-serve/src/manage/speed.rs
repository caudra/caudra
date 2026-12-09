use std::error::Error;
use std::path::Path as FilePath;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::delete;
use axum::{Extension, Json, Router};
use caudra_agent::speed::{EndpointSpeed, SamplePoint, StoredSpeed, sample_point, stored_speeds};
use caudra_config::config_file::load_global_config;
use caudra_config::models::DEFAULT_SPEED_HALF_LIFE_DAYS;
use caudra_config::named_endpoint::host_is_loopback;
use caudra_storage::sessions::SessionError;
use caudra_storage::speed_samples::{EndpointKind, SpeedEndpoint, SpeedSamples};
use http::StatusCode;
use jiff::Timestamp;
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
/// Newest responses of an endpoint the answer plots.
const MAX_POINTS: usize = 500;
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
const UNAVAILABLE: &str = "speed_unavailable";

#[derive(Debug, Error)]
enum SpeedError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Worker(#[from] JoinError),
    #[error(transparent)]
    Refused(#[from] ManageRefusal),
}

impl IntoResponse for SpeedError {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(refusal) => refusal.into_response(),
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
    endpoints: Vec<Endpoint>,
}

#[derive(Serialize)]
struct Endpoint {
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
    /// Newest first.
    points: Vec<SamplePoint>,
}

#[derive(Serialize)]
struct Reset {
    removed: u64,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(SPEED_PATH, delete(reset_all).get(report))
        .route(ENDPOINT_PATH, delete(reset_endpoint))
}

async fn report(State(state): State<Arc<NodeState>>) -> Result<Json<Report>, SpeedError> {
    Ok(Json(
        task::spawn_blocking(move || {
            let half_life_days = half_life_days(state.config_path.as_deref());
            let endpoints = match SpeedSamples::open_read_only(&state.state_dir)? {
                Some(store) => endpoints(&store, now_ms(), half_life_days)?,
                None => Vec::new(),
            };
            Ok::<_, SessionError>(Report {
                version: SPEED_VERSION,
                half_life_days,
                endpoints,
            })
        })
        .await??,
    ))
}

fn endpoints(
    store: &SpeedSamples,
    now_ms: u64,
    half_life_days: u32,
) -> Result<Vec<Endpoint>, SessionError> {
    let half_life = Duration::from_secs(u64::from(half_life_days) * SECONDS_PER_DAY);
    Ok(stored_speeds(store, now_ms, half_life)?
        .into_iter()
        .map(
            |StoredSpeed {
                 stored,
                 samples,
                 speed,
             }| {
                let SpeedEndpoint {
                    kind,
                    provider,
                    origin,
                    model,
                    fast,
                    ..
                } = stored.endpoint;
                Endpoint {
                    id: stored.id,
                    kind,
                    local: Url::parse(&origin).is_ok_and(|url| host_is_loopback(&url)),
                    origin: Some(origin).filter(|origin| !origin.is_empty()),
                    provider,
                    model,
                    fast,
                    last_used_ms: stored.last_used_ms,
                    samples: stored.samples,
                    speed,
                    points: samples.iter().take(MAX_POINTS).map(sample_point).collect(),
                }
            },
        )
        .collect())
}

fn half_life_days(config_path: Option<&FilePath>) -> u32 {
    let configured = || -> Result<u32, Box<dyn Error>> {
        let Some(path) = config_path else {
            return Ok(DEFAULT_SPEED_HALF_LIFE_DAYS);
        };
        Ok(load_global_config(path)?
            .settings
            .models
            .resolve()?
            .speed_half_life_days)
    };
    configured().unwrap_or_else(|error| {
        tracing::warn!(%error, "speed half-life unreadable; using the default");
        DEFAULT_SPEED_HALF_LIFE_DAYS
    })
}

async fn reset_endpoint(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(id): Path<String>,
) -> Result<Json<Reset>, SpeedError> {
    let Ok(id) = id.parse::<i64>() else {
        return Ok(Json(Reset { removed: 0 }));
    };
    reset(state, guard, move |store| Ok(u64::from(store.reset(id)?))).await
}

async fn reset_all(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
) -> Result<Json<Reset>, SpeedError> {
    reset(state, guard, SpeedSamples::reset_all).await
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

fn now_ms() -> u64 {
    u64::try_from(Timestamp::now().as_millisecond()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::error::Error;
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

    use super::{MAX_POINTS, SPEED_PATH, SPEED_VERSION, now_ms};
    use crate::Access;
    use crate::test_server::{Reply, TestServer, self_path};

    const MODEL: &str = "test-model";
    const PROVIDER: &str = "anthropic";
    const OTHER_PROVIDER: &str = "openai";
    const LOCAL_ORIGIN: &str = "http://127.0.0.1:8080";
    const SPACING_MS: u64 = 1_000;
    const CONFIGURED_DAYS: u32 = 7;
    const QUEUED_BEHIND: u32 = 2;

    fn send(server: &TestServer, method: Method, path: &str) -> Result<Value, Box<dyn Error>> {
        let Reply { status, body, .. } = server.send(method, &self_path(path), |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(serde_json::from_str(&body)?)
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
        }
    }

    /// A response that failed before any content, which times no rate.
    fn failed(endpoint: SpeedEndpoint, recorded_at_ms: u64) -> SpeedSample {
        SpeedSample {
            outcome: SampleOutcome::Errored,
            first_event_us: None,
            first_content_us: None,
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
    fn report_fits_each_endpoint_and_lends_a_prior_to_the_unmeasured() -> Result<(), Box<dyn Error>>
    {
        let server = TestServer::start();
        let store = SpeedSamples::open(&server.state_dir)?;
        let start = now_ms() - (MAX_POINTS as u64 + 1) * SPACING_MS;
        let mut newest = start;
        for index in 0..=MAX_POINTS as u64 {
            newest = start + index * SPACING_MS;
            store.append(&streamed(endpoint(PROVIDER, LOCAL_ORIGIN), newest))?;
        }
        store.append(&failed(endpoint(OTHER_PROVIDER, ""), newest))?;
        store.append(&decided(newest))?;

        let report = send(&server, Method::GET, SPEED_PATH)?;

        let endpoints = report["endpoints"].as_array().ok_or("no endpoints")?;
        assert_eq!(endpoints.len(), 3);
        let measured = endpoints
            .iter()
            .find(|e| e["provider"] == PROVIDER && e["kind"] == "chat")
            .ok_or("no measured endpoint")?;
        assert_eq!(measured["status"], "measured");
        assert_eq!(measured["decodes"], true);
        assert_eq!(measured["points"][0]["in_flight"], 1);
        assert_eq!(measured["origin"], LOCAL_ORIGIN);
        assert_eq!(measured["local"], true);
        assert_eq!(measured["samples"], MAX_POINTS + 1);
        assert!(measured["theta"]["decode"].is_f64());
        let points = measured["points"].as_array().ok_or("no points")?;
        assert_eq!(points.len(), MAX_POINTS);
        assert_eq!(points[0]["at_ms"], newest);
        assert_eq!(points[MAX_POINTS - 1]["at_ms"], start + SPACING_MS);
        let borrowed = endpoints
            .iter()
            .find(|e| e["provider"] == OTHER_PROVIDER)
            .ok_or("no unmeasured endpoint")?;
        assert_eq!(borrowed["status"], "prior");
        assert_eq!(borrowed["origin"], Value::Null);
        assert_eq!(borrowed["local"], false);
        assert_eq!(borrowed["theta"], measured["theta"]);
        assert_eq!(borrowed["points"][0]["outcome"], "errored");
        let decision = endpoints
            .iter()
            .find(|e| e["kind"] == "decision")
            .ok_or("no decision endpoint")?;
        assert_eq!(decision["provider"], PROVIDER);
        assert_eq!(decision["model"], MODEL);
        assert_eq!(decision["decodes"], false);
        assert_eq!(decision["points"][0]["in_flight"], QUEUED_BEHIND);
        assert_eq!(decision["points"][0]["decode_tps"], Value::Null);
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
        let target = before.first().ok_or("no endpoint")?;
        let path = format!("{SPEED_PATH}/endpoints/{target}");

        assert_eq!(send(&server, Method::DELETE, &path)?, json!({"removed": 1}));
        assert_eq!(send(&server, Method::DELETE, &path)?, json!({"removed": 0}));
        assert_eq!(ids(&send(&server, Method::GET, SPEED_PATH)?), before[1..]);
        Ok(())
    }

    #[test_case("unknown" ; "malformed_id")]
    #[test_case("9999" ; "unknown_id")]
    fn resetting_an_unknown_endpoint_removes_nothing(id: &str) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        SpeedSamples::open(&server.state_dir)?
            .append(&streamed(endpoint(PROVIDER, ""), now_ms()))?;

        let reset = send(
            &server,
            Method::DELETE,
            &format!("{SPEED_PATH}/endpoints/{id}"),
        )?;

        assert_eq!(reset, json!({"removed": 0}));
        assert_eq!(ids(&send(&server, Method::GET, SPEED_PATH)?).len(), 1);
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
