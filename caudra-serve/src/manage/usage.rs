use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_storage::StateDir;
use caudra_storage::cache_warming::{CacheWarmLedger, EpisodeKind, WarmingSummary, WarmingTotals};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::usage_ledger::{
    SessionRow, SessionUsage, Split, Step, UsageFilters, UsageLedger, UsageQuery, UsageReport,
};
use http::StatusCode;
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::{self, JoinError};

use crate::node::NodeState;
use crate::precondition::refused;

pub(super) const READ_OPERATION: &str = "usage.read";
pub(crate) const USAGE_PATH: &str = "/manage/usage";
pub(super) const SESSIONS_PATH: &str = "/manage/usage/sessions";
pub(super) const SESSION_PATH: &str = "/manage/usage/sessions/{id}";
/// The shape of every answer under `manage/usage`. Raised when a field
/// changes meaning or goes; a new field is only added.
const USAGE_VERSION: u32 = 1;
const UTC: &str = "UTC";
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;
const BAD_QUERY: &str = "bad_usage_query";
const UNKNOWN_SESSION: &str = "unknown_session";
const UNREADABLE: &str = "usage_unreadable";

#[derive(Debug, Error)]
enum UsageError {
    #[error("{0}")]
    Query(String),
    #[error("No session has that ID")]
    UnknownSession,
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Worker(#[from] JoinError),
}

impl IntoResponse for UsageError {
    fn into_response(self) -> Response {
        match self {
            Self::Query(message) => refused(StatusCode::BAD_REQUEST, &message, BAD_QUERY),
            Self::UnknownSession => {
                refused(StatusCode::NOT_FOUND, &self.to_string(), UNKNOWN_SESSION)
            }
            Self::Storage(_) | Self::Worker(_) => {
                tracing::error!(error = %self, "could not read usage");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not read usage on this node",
                    UNREADABLE,
                )
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportParams {
    from: Option<i64>,
    to: Option<i64>,
    tz: Option<String>,
    #[serde(default)]
    step: Step,
    #[serde(default)]
    split: Split,
    project: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    credential: Option<String>,
    purpose: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionParams {
    from: Option<i64>,
    to: Option<i64>,
    project: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize)]
struct Report {
    version: u32,
    tz: String,
    from: Option<i64>,
    to: i64,
    #[serde(flatten)]
    usage: UsageReport,
    warming: Vec<Warming>,
}

#[derive(Serialize)]
struct Warming {
    kind: EpisodeKind,
    mode: String,
    #[serde(flatten)]
    totals: WarmingTotals,
}

#[derive(Serialize)]
struct Sessions {
    version: u32,
    sessions: Vec<SessionRow>,
}

#[derive(Serialize)]
struct Detail {
    version: u32,
    #[serde(flatten)]
    usage: SessionUsage,
    warming: Vec<Warming>,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(USAGE_PATH, get(report))
        .route(SESSIONS_PATH, get(sessions))
        .route(SESSION_PATH, get(session))
}

fn end(from: Option<i64>, to: Option<i64>) -> Result<i64, UsageError> {
    let to = to.unwrap_or_else(|| Timestamp::now().as_second());
    if from.is_some_and(|from| from >= to) {
        return Err(UsageError::Query("from must be earlier than to".into()));
    }
    Ok(to)
}

fn qualified(value: Option<&str>, field: &str) -> Result<Option<(String, String)>, UsageError> {
    value
        .map(|s| {
            s.split_once('/')
                .filter(|(p, n)| !p.is_empty() && !n.is_empty())
                .map(|(p, n)| (p.to_owned(), n.to_owned()))
                .ok_or_else(|| {
                    UsageError::Query(format!("{field} must have the form provider/name"))
                })
        })
        .transpose()
}

fn params<T>(query: Result<Query<T>, QueryRejection>) -> Result<T, UsageError> {
    query
        .map(|Query(q)| q)
        .map_err(|error| UsageError::Query(error.body_text()))
}

async fn read<T: Serialize>(
    state: Arc<NodeState>,
    load: impl FnOnce(&StateDir) -> Result<T, UsageError> + Send + 'static,
) -> Result<Response, UsageError> {
    task::spawn_blocking(move || Ok(Json(load(&state.state_dir)?).into_response())).await?
}

fn warming(summary: WarmingSummary) -> Vec<Warming> {
    summary
        .into_iter()
        .map(|((kind, mode), totals)| Warming { kind, mode, totals })
        .collect()
}

async fn report(
    State(state): State<Arc<NodeState>>,
    query: Result<Query<ReportParams>, QueryRejection>,
) -> Result<Response, UsageError> {
    let p = params(query)?;
    let to = end(p.from, p.to)?;
    let query = UsageQuery {
        from: p.from,
        to,
        filters: UsageFilters {
            provider: p.provider,
            cwd: p.project,
            purpose: p.purpose,
            model: qualified(p.model.as_deref(), "model")?,
            credential: qualified(p.credential.as_deref(), "credential")?,
        },
    };
    read(state, move |dir| {
        let tz =
            p.tz.as_deref()
                .and_then(|name| TimeZone::get(name).ok())
                .unwrap_or(TimeZone::UTC);
        let usage = UsageLedger::open(dir)?.report(&query, &tz, p.step, p.split)?;
        let summary = CacheWarmLedger::open(dir)?.summary_in(
            None,
            query.from,
            Some(to),
            query.filters.cwd.as_deref(),
        )?;
        Ok(Report {
            version: USAGE_VERSION,
            tz: tz.iana_name().unwrap_or(UTC).to_owned(),
            from: query.from,
            to,
            usage,
            warming: warming(summary),
        })
    })
    .await
}

async fn sessions(
    State(state): State<Arc<NodeState>>,
    query: Result<Query<SessionParams>, QueryRejection>,
) -> Result<Response, UsageError> {
    let p = params(query)?;
    let to = end(p.from, p.to)?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(UsageError::Query(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    read(state, move |dir| {
        Ok(Sessions {
            version: USAGE_VERSION,
            sessions: SessionDatabase::open_state(dir)?.session_usage_ranking(
                p.from,
                to,
                p.project.as_deref(),
                limit,
            )?,
        })
    })
    .await
}

async fn session(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Response, UsageError> {
    let id: SessionId = id.parse().map_err(|_| UsageError::UnknownSession)?;
    read(state, move |dir| {
        let usage = SessionDatabase::open_state(dir)?
            .session_usage(id)?
            .ok_or(UsageError::UnknownSession)?;
        let summary = CacheWarmLedger::open(dir)?.summary(Some(&id.to_string()))?;
        Ok(Detail {
            version: USAGE_VERSION,
            usage,
            warming: warming(summary),
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use caudra_agent::StoredSession;
    use caudra_storage::cache_warming::{
        EpisodeKind, EpisodeOutcome, WarmingSummary, WarmingTotals,
    };
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::StoredTokenUsage;
    use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use std::error::Error;
    use test_case::test_case;

    use super::{
        BAD_QUERY, SESSIONS_PATH, UNKNOWN_SESSION, USAGE_PATH, USAGE_VERSION, UTC, warming,
    };
    use crate::test_server::{Reply, TestServer, self_path};

    const PROVIDER: &str = "anthropic";
    const MODEL: &str = "vendor/model";
    const PROJECT: &str = "/repo";
    const COVERED: f64 = 0.125;
    const INPUT: u64 = 10;
    const OUTPUT: u64 = 3;
    const BERLIN: &str = "Europe/Berlin";
    const MODE: &str = "running";

    #[test_case(EpisodeKind::Real ; "real")]
    #[test_case(EpisodeKind::Shadow ; "shadow")]
    fn warming_rows_include_kind_mode_and_sparse_outcomes(
        kind: EpisodeKind,
    ) -> Result<(), serde_json::Error> {
        let summary = WarmingSummary::from([(
            (kind, MODE.to_owned()),
            WarmingTotals {
                episodes: 1,
                warms: 1,
                warm_cost: COVERED,
                outcomes: [(EpisodeOutcome::Saved, 1)].into(),
                ..Default::default()
            },
        )]);
        assert_eq!(
            serde_json::to_value(warming(summary))?,
            json!([{"kind":kind.as_str(),"mode":MODE,"episodes":1,"warms":1,"warm_cost":COVERED,"saved_cost":0.0,"uncalibrated_cost":0.0,"outcomes":{"saved":1}}])
        );
        Ok(())
    }

    fn get(server: &TestServer, path: &str) -> Reply {
        server.send(Method::GET, &self_path(path), |r| {
            r.bearer_auth(server.server.secret().expose())
        })
    }

    #[test_case(USAGE_PATH,"from=n" ; "malformed_epoch")]
    #[test_case(USAGE_PATH,"from=2&to=2" ; "empty_range")]
    #[test_case(USAGE_PATH,"step=year" ; "unknown_step")]
    #[test_case(USAGE_PATH,"split=node" ; "unknown_split")]
    #[test_case(USAGE_PATH,"model=bare" ; "bare_model")]
    #[test_case(USAGE_PATH,"credential=provider/" ; "empty_credential")]
    #[test_case(SESSIONS_PATH,"limit=0" ; "zero_limit")]
    #[test_case(SESSIONS_PATH,"limit=101" ; "large_limit")]
    #[test_case(SESSIONS_PATH,"from=3&to=2" ; "reversed_session_range")]
    fn malformed_query_returns_a_typed_error(
        path: &str,
        query: &str,
    ) -> Result<(), serde_json::Error> {
        let response = get(&TestServer::start(), &format!("{path}?{query}"));
        assert_eq!(
            response.status,
            StatusCode::BAD_REQUEST,
            "{}",
            response.body
        );
        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["kind"], BAD_QUERY);
        assert!(body["error"].is_string());
        Ok(())
    }

    #[test_case(BERLIN, BERLIN ; "requested_zone")]
    #[test_case("Nowhere/Unknown",UTC ; "unknown_zone")]
    fn usage_report_returns_recorded_spend(
        zone: &str,
        expected_zone: &str,
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let turn = TurnUsage {
            provider: PROVIDER.into(),
            credential: String::new(),
            model: MODEL.into(),
            cwd: PROJECT.into(),
            purpose: LedgerPurpose::Chat,
            input: INPUT,
            output: OUTPUT,
            cache_creation: 0,
            cache_read: 0,
            cost: Some(COVERED),
            subscription: true,
        };
        UsageLedger::open(&server.state_dir)?.record_at(&turn, 0)?;
        let label = format!("{PROVIDER}/{MODEL}");
        let response = get(
            &server,
            &format!("{USAGE_PATH}?tz={zone}&model={label}&to=1"),
        );
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["version"], USAGE_VERSION);
        assert_eq!(body["tz"], expected_zone);
        assert_eq!(body["since"], 0);
        assert_eq!(body["previous"], Value::Null);
        assert_eq!(
            body["totals"],
            json!({"input":INPUT,"output":OUTPUT,"cache_creation":0,"cache_read":0,"cost":0.0,"subscription_cost":COVERED,"ephemeral_cost":0.0,"priced_turns":1,"unpriced_turns":0})
        );
        assert_eq!(
            body["breakdowns"]["model"],
            json!({"rows":[{"label":label,"input":INPUT,"output":OUTPUT,"cache_creation":0,"cache_read":0,"cost":0.0,"subscription_cost":COVERED,"turns":1}],"other":null})
        );
        assert_eq!(
            body["series"]["points"][0]["parts"][&label],
            json!({"cost":0.0,"subscription_cost":COVERED,"tokens":INPUT+OUTPUT,"turns":1})
        );
        Ok(())
    }

    #[test_case(true ; "ranked_session")]
    #[test_case(false ; "session_detail")]
    fn session_query_serializes_each_nullable_payer(list: bool) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let mut session = StoredSession::new(MODEL, PROJECT);
        session.add_model_usage(
            MODEL,
            LedgerPurpose::Chat,
            StoredTokenUsage {
                input: INPUT,
                output: OUTPUT,
                subscription_cost: Some(COVERED),
                ..Default::default()
            },
        );
        session.save(&server.state_dir)?;
        let path = if list {
            format!("{SESSIONS_PATH}?to={}", i64::MAX)
        } else {
            format!("{SESSIONS_PATH}/{}", session.id)
        };
        let response = get(&server, &path);
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        let row = if list { &body["sessions"][0] } else { &body };
        assert_eq!(row["id"], session.id.to_string());
        let totals = if list { row } else { &row["totals"] };
        assert_eq!(totals.get("cost"), Some(&Value::Null));
        assert_eq!(totals["subscription_cost"], COVERED);
        assert_eq!(totals["input"], INPUT);
        if !list {
            assert_eq!(body["by_model"][0]["label"], MODEL);
            assert_eq!(
                body["by_purpose"][0]["label"],
                LedgerPurpose::Chat.storage_name()
            );
            assert_eq!(body["warming"], json!([]));
        }
        Ok(())
    }

    #[test_case(true ; "unknown_id")]
    #[test_case(false ; "invalid_id")]
    fn session_query_returns_not_found(valid: bool) -> Result<(), serde_json::Error> {
        let id = if valid {
            SessionId::generate().to_string()
        } else {
            "not-a-session".into()
        };
        let response = get(&TestServer::start(), &format!("{SESSIONS_PATH}/{id}"));
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["kind"], UNKNOWN_SESSION);
        Ok(())
    }
}
