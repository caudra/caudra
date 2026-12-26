use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_config::providers::ProvidersConfig;
use caudra_providers::endpoint_usage::endpoint_usage_provider;
use caudra_providers::provider::usage_provider_name;
use caudra_storage::cache_warming::{EpisodeKind, WarmingSummary, WarmingTotals};
use caudra_storage::endpoint_usage::EndpointOwner;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::usage_ledger::inference::ComputerUsage;
use caudra_storage::usage_ledger::{
    SessionRow, SessionUsage, Split, Step, UsageFilters, UsageQuery, UsageReport, UsageReportError,
};
use caudra_storage::{StateClass, StorageError};
use http::{HeaderMap, StatusCode};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::{self, JoinError};

use super::usage_merge::CurrentNames;
use crate::node::NodeState;
use crate::precondition::refused;

pub(super) const READ_OPERATION: &str = "usage.read";
pub(crate) const USAGE_PATH: &str = "/manage/usage";
pub(super) const SESSIONS_PATH: &str = "/manage/usage/sessions";
pub(super) const SESSION_PATH: &str = "/manage/usage/sessions/{id}";
/// The shape of every answer under `manage/usage`. Raised when a field
/// changes meaning or goes; a new field is only added.
pub(super) const USAGE_VERSION: u32 = 2;
/// The report's shape for a client that names it in [`VERSION_HEADER`]: each
/// endpoint's rows nest under the provider it counts under, whose figures and
/// filter take them in. A client that names none reads [`USAGE_VERSION`]'s,
/// so one that predates nesting still reads a newer node.
pub(super) const NESTED_VERSION: u32 = 3;
/// [`NESTED_VERSION`]'s shape, whose account breakdown also has a row per
/// provider for its spend with no account recorded, labelled `provider/`.
pub(super) const NO_ACCOUNT_VERSION: u32 = 4;
/// Names the newest report version the client reads.
const VERSION_HEADER: &str = "x-caudra-usage-version";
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
    worktree: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    provider_account: Option<String>,
    purpose: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionParams {
    from: Option<i64>,
    to: Option<i64>,
    project: Option<String>,
    worktree: Option<String>,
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
    /// What each computer spent on this node's models, which the totals count too. Absent from a
    /// filtered report, whose figures these would not match.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    computers: Vec<ComputerUsage>,
    /// The name this node shows each provider by, keyed by the slug its rows
    /// and filters name it by.
    provider_names: BTreeMap<String, String>,
    /// The provider, provider account and endpoint rows whose name this node
    /// no longer has, by label, with the name a merge takes for each.
    stale: BTreeMap<String, String>,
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
        .map(|value| {
            value
                .split_once('/')
                .filter(|(provider, name)| !provider.is_empty() && !name.is_empty())
                .map(|(provider, name)| (provider.to_owned(), name.to_owned()))
                .ok_or_else(|| {
                    UsageError::Query(format!("{field} must have the form provider/name"))
                })
        })
        .transpose()
}

fn params<T>(query: Result<Query<T>, QueryRejection>) -> Result<T, UsageError> {
    query
        .map(|Query(params)| params)
        .map_err(|error| UsageError::Query(error.body_text()))
}

async fn read<T: Serialize>(
    state: Arc<NodeState>,
    class: StateClass,
    load: impl FnOnce(Option<&SessionDatabase>) -> Result<T, UsageError> + Send + 'static,
) -> Result<Response, UsageError> {
    task::spawn_blocking(move || {
        let database = match SessionDatabase::open_read_only(&state.state_dir.for_class(class)) {
            Ok(database) => Some(database),
            Err(SessionError::Storage(StorageError::NotFound(_))) => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Json(load(database.as_ref())?).into_response())
    })
    .await?
}

fn warming(summary: WarmingSummary) -> Vec<Warming> {
    summary
        .into_iter()
        .map(|((kind, mode), totals)| Warming { kind, mode, totals })
        .collect()
}

async fn report(
    State(state): State<Arc<NodeState>>,
    headers: HeaderMap,
    query: Result<Query<ReportParams>, QueryRejection>,
) -> Result<Response, UsageError> {
    let params = params(query)?;
    let requested = headers
        .get(VERSION_HEADER)
        .and_then(|value| value.to_str().ok()?.trim().parse::<u32>().ok());
    let version = [NO_ACCOUNT_VERSION, NESTED_VERSION]
        .into_iter()
        .find(|version| requested.is_some_and(|requested| requested >= *version))
        .unwrap_or(USAGE_VERSION);
    let nested = version >= NESTED_VERSION;
    let to = end(params.from, params.to)?;
    let query = UsageQuery {
        from: params.from,
        to,
        filters: UsageFilters {
            provider: params.provider,
            project: params.project,
            worktree: params.worktree,
            purpose: params.purpose,
            model: qualified(params.model.as_deref(), "model")?,
            provider_account: qualified(params.provider_account.as_deref(), "provider_account")?,
        },
    };
    read(state, StateClass::Persistent, move |database| {
        let tz = params
            .tz
            .as_deref()
            .and_then(|name| TimeZone::get(name).ok())
            .unwrap_or(TimeZone::UTC);
        let providers = ProvidersConfig::load();
        let owner = |class, name: &str| endpoint_usage_provider(&providers, class, name);
        let owner: EndpointOwner = &owner;
        let (usage, summary) = UsageReport::read(
            database,
            &query,
            &tz,
            params.step,
            params.split,
            nested.then_some(owner),
            version >= NO_ACCOUNT_VERSION,
        )
        .map_err(|error| match error {
            UsageReportError::Storage(storage) => UsageError::Storage(storage),
            UsageReportError::TooManyPoints | UsageReportError::InvalidRange(_) => {
                UsageError::Query(error.to_string())
            }
        })?;
        let second = |at: i64| at.max(0) as u64;
        let computers = match database {
            Some(database) if query.filters == UsageFilters::default() => {
                database.computer_usage(second(query.from.unwrap_or(0))..second(to))?
            }
            _ => Vec::new(),
        };
        Ok(Report {
            version,
            tz: tz.iana_name().unwrap_or(UTC).to_owned(),
            from: query.from,
            to,
            provider_names: provider_names(&usage, &providers),
            stale: CurrentNames::load().stale(&usage),
            usage,
            warming: warming(summary),
            computers,
        })
    })
    .await
}

/// The slug of every provider a provider, nested endpoint, provider
/// account, or model row names, which a series key is one of, with its
/// display name.
fn provider_names(usage: &UsageReport, providers: &ProvidersConfig) -> BTreeMap<String, String> {
    let breakdowns = &usage.breakdowns;
    let slugs: BTreeSet<&str> = [
        &breakdowns.provider,
        &breakdowns.provider_account,
        &breakdowns.model,
    ]
    .into_iter()
    .flat_map(|breakdown| &breakdown.rows)
    .flat_map(|row| [row].into_iter().chain(&row.endpoints))
    .filter_map(|row| row.label.split('/').next())
    .filter(|slug| !slug.is_empty())
    .collect();
    slugs
        .into_iter()
        .map(|slug| (slug.to_owned(), usage_provider_name(slug, providers)))
        .collect()
}

async fn sessions(
    State(state): State<Arc<NodeState>>,
    query: Result<Query<SessionParams>, QueryRejection>,
) -> Result<Response, UsageError> {
    let params = params(query)?;
    let to = end(params.from, params.to)?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(UsageError::Query(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    read(state, StateClass::Volatile, move |database| {
        Ok(Sessions {
            version: USAGE_VERSION,
            sessions: match database {
                Some(database) => database.session_usage_ranking(
                    params.from,
                    to,
                    params.project.as_deref(),
                    params.worktree.as_deref(),
                    limit,
                )?,
                None => Vec::new(),
            },
        })
    })
    .await
}

async fn session(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Response, UsageError> {
    let id: SessionId = id.parse().map_err(|_| UsageError::UnknownSession)?;
    read(state, StateClass::Volatile, move |database| {
        let (usage, summary) = database
            .ok_or(UsageError::UnknownSession)?
            .session_usage(id)?
            .ok_or(UsageError::UnknownSession)?;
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
    use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
    use caudra_providers::provider::ProviderKind;
    use caudra_providers::provider::UNGROUPED_NAME;
    use caudra_storage::cache_warming::{
        EpisodeKind, EpisodeOutcome, WarmingSummary, WarmingTotals,
    };
    use caudra_storage::endpoint_usage::{UNGROUPED, UsageClass, endpoint_label};
    use caudra_storage::id::{CallId, ComputerId, NodeId, RequestId, SessionId};
    use caudra_storage::paths::config_dir_path;
    use caudra_storage::sessions::{SESSIONS_DB_FILE, StoredTokenUsage};
    use caudra_storage::usage_ledger::inference::{
        Admission, Amounts, Attempt, Limits, Machine, Quota, Reservation,
    };
    use caudra_storage::usage_ledger::{
        BUCKET_SECONDS, LedgerPurpose, MAX_SERIES_POINTS, TurnUsage, UsageLedger,
    };
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use std::env;
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        BAD_QUERY, NESTED_VERSION, NO_ACCOUNT_VERSION, SESSIONS_PATH, UNKNOWN_SESSION, USAGE_PATH,
        USAGE_VERSION, UTC, VERSION_HEADER, warming,
    };
    use crate::Access;
    use crate::test_server::{
        OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
    };

    const MODULE: &str = "manage::usage::tests::";
    const PROVIDER: &str = "anthropic";
    const ENDPOINT: &str = "ninfer";
    const MODEL: &str = "vendor/model";
    const PROJECT: &str = "/repo";
    const COVERED: f64 = 0.125;
    const INPUT: u64 = 10;
    const OUTPUT: u64 = 3;
    const BERLIN: &str = "Europe/Berlin";
    const MODE: &str = "running";
    const MAIN_DIR: &str = "repo";
    const WORKTREE_DIR: &str = "feature";
    const NESTED: &str = "src";
    const GIT_MARKER: &str = ".git";
    const HEAD: &str = "ref: refs/heads/main\n";
    /// [`PROVIDER`]'s row of spend with no account recorded.
    const NO_ACCOUNT_LABEL: &str = "anthropic/";
    const NOT_STALE: &str = "spend with no account recorded names no account a merge could take";
    const UNNESTED: &str =
        "a client that names no version must read the report as it was before endpoints nested";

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

    fn get_nested(server: &TestServer, path: &str) -> Reply {
        server.send(Method::GET, &self_path(path), |r| {
            r.bearer_auth(server.server.secret().expose())
                .header(VERSION_HEADER, NESTED_VERSION)
        })
    }

    #[test_case(USAGE_PATH,"from=n" ; "malformed_epoch")]
    #[test_case(USAGE_PATH,"from=2&to=2" ; "empty_range")]
    #[test_case(USAGE_PATH,"step=year" ; "unknown_step")]
    #[test_case(USAGE_PATH,"split=node" ; "unknown_split")]
    #[test_case(USAGE_PATH,"model=bare" ; "bare_model")]
    #[test_case(USAGE_PATH,"provider_account=provider/" ; "empty_provider_account")]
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

    #[test_case(USAGE_PATH ; "report")]
    #[test_case(SESSIONS_PATH ; "sessions")]
    fn first_poll_does_not_create_the_database(path: &str) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start_with_access(Access {
            idle: true,
            ..Access::default()
        });
        let database_file = server.state_dir.path().join(SESSIONS_DB_FILE);
        assert!(!database_file.try_exists()?);
        let response = get(&server, path);
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        if path == USAGE_PATH {
            assert_eq!(body["series"]["points"], json!([]));
            assert_eq!(body["warming"], json!([]));
        } else {
            assert_eq!(body["sessions"], json!([]));
        }
        assert!(!database_file.try_exists()?);
        Ok(())
    }

    #[test_case("&from=0", 0, StatusCode::OK ; "exact_limit")]
    #[test_case("&from=0", 1, StatusCode::BAD_REQUEST ; "explicit_range_over_limit")]
    #[test_case("", 1, StatusCode::BAD_REQUEST ; "implicit_range_over_limit")]
    #[test_case("&provider=missing", 1, StatusCode::OK ; "no_matching_history")]
    fn hourly_range_limit_uses_matching_history(
        query: &str,
        extra_second: i64,
        expected: StatusCode,
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        UsageLedger::open(&server.state_dir)?.record_at(&covered_turn(), 0)?;
        let end = MAX_SERIES_POINTS * BUCKET_SECONDS as i64 + extra_second;
        let response = get(&server, &format!("{USAGE_PATH}?step=hour&to={end}{query}"));
        assert_eq!(response.status, expected, "{}", response.body);
        if expected == StatusCode::BAD_REQUEST {
            assert_eq!(
                serde_json::from_str::<Value>(&response.body)?["kind"],
                BAD_QUERY
            );
        }
        Ok(())
    }

    #[test_case(BERLIN, BERLIN ; "requested_zone")]
    #[test_case("Nowhere/Unknown",UTC ; "unknown_zone")]
    fn usage_report_returns_recorded_spend(
        zone: &str,
        expected_zone: &str,
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        UsageLedger::open(&server.state_dir)?.record_at(&covered_turn(), 0)?;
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
        assert_eq!(
            body["provider_names"],
            json!({PROVIDER: ProviderKind::Anthropic.display_name()})
        );
        Ok(())
    }

    #[test_case("", 1 ; "a_whole_report")]
    #[test_case("&provider=anthropic", 0 ; "a_filtered_report")]
    #[test_case("&from=0&to=1", 0 ; "an_earlier_period")]
    fn computer_spend_shows_only_where_the_totals_match_it(
        query: &str,
        rows: usize,
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start_with_access(Access {
            idle: true,
            ..Access::default()
        });
        let machine = Machine {
            host: NodeId::generate(),
            computer: ComputerId::generate(),
        };
        let maximum = Amounts {
            tokens: INPUT,
            cost_micros: 1,
        };
        let quota = Quota {
            maximum: maximum.clone(),
            attempts: 1,
            concurrent: 1,
        };
        let admission = UsageLedger::open(&server.state_dir)?.reserve_inference(
            &Reservation {
                id: Attempt {
                    machine: machine.clone(),
                    request: RequestId::generate(),
                    number: 1,
                },
                guest: NodeId::generate(),
                parent: CallId::generate(),
                provider: PROVIDER.into(),
                account: NESTED.into(),
                model: MODEL.into(),
                effort: None,
                purpose: LedgerPurpose::Chat,
                subscription: false,
                maximum,
            },
            &Limits {
                period: 0..i64::MAX as u64,
                computer: quota.clone(),
                parent: quota,
            },
        )?;
        assert_eq!(admission, Admission::Dispatch);

        let to = if query.contains("to=") {
            String::new()
        } else {
            format!("&to={}", i64::MAX)
        };
        let response = get(&server, &format!("{USAGE_PATH}?step=month{to}{query}"));

        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        let computers = body.get("computers").and_then(Value::as_array);
        assert_eq!(computers.map_or(0, Vec::len), rows);
        if let Some([row]) = computers.map(Vec::as_slice) {
            assert_eq!(row["host"], json!(machine.host));
            assert_eq!(row["computer"], json!(machine.computer));
            assert_eq!(row["active"], 1);
            assert_eq!(row["held"], json!({"tokens":INPUT,"cost_micros":1}));
        }
        Ok(())
    }

    #[test_case(None, USAGE_VERSION, &[] ; "for_a_client_that_names_no_version")]
    #[test_case(Some(NESTED_VERSION), NESTED_VERSION, &[] ; "for_a_client_that_reads_nesting")]
    #[test_case(Some(NO_ACCOUNT_VERSION), NO_ACCOUNT_VERSION, &[NO_ACCOUNT_LABEL] ; "for_a_client_that_reads_it")]
    #[test_case(Some(NO_ACCOUNT_VERSION + 1), NO_ACCOUNT_VERSION, &[NO_ACCOUNT_LABEL] ; "for_a_newer_client")]
    fn the_account_breakdown_counts_usage_with_no_account(
        requested: Option<u32>,
        version: u32,
        labels: &[&str],
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        UsageLedger::open(&server.state_dir)?.record_at(&covered_turn(), 0)?;

        let response = server.send(
            Method::GET,
            &self_path(&format!("{USAGE_PATH}?to=1")),
            |request| {
                let request = request.bearer_auth(server.server.secret().expose());
                match requested {
                    Some(requested) => request.header(VERSION_HEADER, requested),
                    None => request,
                }
            },
        );

        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["version"], version);
        let rows: Vec<Value> = body["breakdowns"]["provider_account"]["rows"]
            .as_array()
            .ok_or("no account rows")?
            .iter()
            .map(|row| row["label"].clone())
            .collect();
        let expected: Vec<Value> = labels.iter().map(|label| json!(label)).collect();
        assert_eq!(rows, expected);
        assert_eq!(body["stale"], json!({}), "{NOT_STALE}");
        Ok(())
    }

    /// A decision call of the endpoint [`ENDPOINT`], and a chat turn of
    /// [`PROVIDER`], answered for all time to a client that reads nesting.
    fn endpoint_report(server: &TestServer, query: &str) -> Result<Value, Box<dyn Error>> {
        let ledger = UsageLedger::open(&server.state_dir)?;
        ledger.record_at(&covered_turn(), 0)?;
        ledger.record_at(
            &TurnUsage {
                provider: UsageClass::Decisions.usage_provider(ENDPOINT),
                purpose: LedgerPurpose::Decision,
                ..covered_turn()
            },
            0,
        )?;
        let response = get_nested(server, &format!("{USAGE_PATH}?to=1{query}"));
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["version"], NESTED_VERSION);
        Ok(body)
    }

    #[test]
    fn a_client_that_names_no_version_reads_each_endpoint_as_its_own_row()
    -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let ledger = UsageLedger::open(&server.state_dir)?;
        let endpoint = UsageClass::Decisions.usage_provider(ENDPOINT);
        ledger.record_at(&covered_turn(), 0)?;
        ledger.record_at(
            &TurnUsage {
                provider: endpoint.clone(),
                ..covered_turn()
            },
            0,
        )?;

        let response = get(&server, &format!("{USAGE_PATH}?to=1"));

        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["version"], USAGE_VERSION, "{UNNESTED}");
        let labels: Vec<&Value> = body["breakdowns"]["provider"]["rows"]
            .as_array()
            .ok_or("no provider rows")?
            .iter()
            .map(|row| &row["label"])
            .collect();
        assert_eq!(labels.len(), 2, "{UNNESTED}: {labels:?}");
        assert!(labels.contains(&&json!(endpoint)), "{UNNESTED}: {labels:?}");
        Ok(())
    }

    #[test]
    fn usage_report_names_an_endpoint_by_its_name_and_class() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let endpoint = UsageClass::Decisions.usage_provider(ENDPOINT);
        let body = endpoint_report(&server, &format!("&provider={endpoint}"))?;
        let row = &body["breakdowns"]["provider"]["rows"][0];
        assert_eq!(row["label"], UNGROUPED);
        assert_eq!(row["endpoints"][0]["label"], endpoint);
        assert_eq!(
            body["provider_names"],
            json!({&endpoint: endpoint_label(&endpoint), UNGROUPED: UNGROUPED_NAME})
        );
        Ok(())
    }

    #[test]
    fn usage_report_nests_an_endpoint_under_its_usage_provider() -> Result<(), Box<dyn Error>> {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            in_own_config(
                &format!("{MODULE}usage_report_nests_an_endpoint_under_its_usage_provider"),
                &[],
            );
            return Ok(());
        }
        let path = config_dir_path()?.join(PROVIDERS_FILE);
        fs::create_dir_all(path.parent().ok_or("no config directory")?)?;
        fs::write(
            path,
            format!(
                "version = {}\n[decisions.{ENDPOINT}]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1\"\nusage_provider = \"{PROVIDER}\"\n",
                PROVIDERS_FORMAT.latest
            ),
        )?;
        let server = TestServer::start();

        let body = endpoint_report(&server, &format!("&provider={PROVIDER}"))?;

        let rows = &body["breakdowns"]["provider"]["rows"];
        assert_eq!(rows.as_array().map(Vec::len), Some(1), "{rows}");
        assert_eq!(rows[0]["label"], PROVIDER);
        assert_eq!(rows[0]["turns"], 2);
        assert_eq!(
            rows[0]["endpoints"][0]["label"],
            UsageClass::Decisions.usage_provider(ENDPOINT)
        );
        assert_eq!(body["totals"]["priced_turns"], 2);
        println!("{OWN_CONFIG_DONE}");
        Ok(())
    }

    fn covered_turn() -> TurnUsage {
        TurnUsage {
            provider: PROVIDER.into(),
            provider_account: String::new(),
            model: MODEL.into(),
            cwd: PROJECT.into(),
            purpose: LedgerPurpose::Chat,
            input: INPUT,
            output: OUTPUT,
            cache_creation: 0,
            cache_read: 0,
            cost: Some(COVERED),
            subscription: true,
        }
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

    /// A main checkout and a linked worktree, laid out as git writes them,
    /// each with a [`NESTED`] directory. Returns both roots.
    fn checkouts(base: &Path) -> (PathBuf, PathBuf) {
        let main = base.join(MAIN_DIR);
        let worktree = base.join(WORKTREE_DIR);
        let common = main.join(GIT_MARKER);
        let admin = common.join("worktrees").join(WORKTREE_DIR);
        for dir in [&admin, &main.join(NESTED), &worktree.join(NESTED)] {
            fs::create_dir_all(dir).unwrap();
        }
        for (file, text) in [
            (common.join("HEAD"), HEAD.to_owned()),
            (admin.join("HEAD"), HEAD.to_owned()),
            (admin.join("commondir"), format!("{}\n", common.display())),
            (
                admin.join("gitdir"),
                format!("{}\n", worktree.join(GIT_MARKER).display()),
            ),
            (
                worktree.join(GIT_MARKER),
                format!("gitdir: {}\n", admin.display()),
            ),
        ] {
            fs::write(file, text).unwrap();
        }
        (main, worktree)
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test_case(None, None, 3 ; "unfiltered")]
    #[test_case(Some(MAIN_DIR), None, 2 ; "project")]
    #[test_case(None, Some(WORKTREE_DIR), 1 ; "worktree")]
    fn usage_report_groups_worktrees_into_their_project(
        project: Option<&str>,
        worktree: Option<&str>,
        turns: u64,
    ) -> Result<(), Box<dyn Error>> {
        let temp = TempDir::new()?;
        let base = temp.path().canonicalize()?;
        let (main, linked) = checkouts(&base);
        let server = TestServer::start();
        let ledger = UsageLedger::open(&server.state_dir)?;
        for cwd in [main.join(NESTED), linked.join(NESTED)] {
            ledger.record_at(
                &TurnUsage {
                    cwd: text(&cwd),
                    ..covered_turn()
                },
                0,
            )?;
        }
        ledger.record_at(&covered_turn(), 0)?;
        let mut query = format!("{USAGE_PATH}?split=worktree&to=1");
        for (key, dir) in [("project", project), ("worktree", worktree)] {
            if let Some(dir) = dir {
                query.push_str(&format!("&{key}={}", text(&base.join(dir))));
            }
        }

        let response = get(&server, &query);

        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        assert_eq!(body["version"], USAGE_VERSION);
        assert_eq!(body["totals"]["priced_turns"], turns);
        let (main, linked) = (text(&main), text(&linked));
        let projects = &body["breakdowns"]["project"]["rows"];
        assert_eq!(projects[0]["label"], main);
        assert_eq!(projects[0].get("project"), None);
        let worktree_row = |label: &str| json!({"label":label,"project":main,"input":INPUT,"output":OUTPUT,"cache_creation":0,"cache_read":0,"cost":0.0,"subscription_cost":COVERED,"turns":1});
        let rows = &body["breakdowns"]["worktree"]["rows"];
        if worktree.is_some() {
            assert_eq!(rows, &json!([worktree_row(&linked)]));
        } else {
            assert!(
                rows.as_array()
                    .is_some_and(|rows| rows.contains(&worktree_row(&main))
                        && rows.contains(&worktree_row(&linked)))
            );
        }
        assert!(body["series"]["points"][0]["parts"].get(&linked).is_some());
        Ok(())
    }

    #[test_case(None, 3 ; "everywhere")]
    #[test_case(Some(("project", MAIN_DIR)), 2 ; "project")]
    #[test_case(Some(("worktree", WORKTREE_DIR)), 1 ; "worktree")]
    fn session_ranking_filters_by_place(
        filter: Option<(&str, &str)>,
        expected: usize,
    ) -> Result<(), Box<dyn Error>> {
        let temp = TempDir::new()?;
        let base = temp.path().canonicalize()?;
        let (main, linked) = checkouts(&base);
        let server = TestServer::start();
        for cwd in [text(&main.join(NESTED)), text(&linked), PROJECT.to_owned()] {
            let mut session = StoredSession::new(MODEL, &cwd);
            session.add_model_usage(
                MODEL,
                LedgerPurpose::Chat,
                StoredTokenUsage {
                    input: INPUT,
                    ..Default::default()
                },
            );
            session.save(&server.state_dir)?;
        }
        let mut path = format!("{SESSIONS_PATH}?to={}", i64::MAX);
        if let Some((key, dir)) = filter {
            path.push_str(&format!("&{key}={}", text(&base.join(dir))));
        }

        let response = get(&server, &path);

        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body)?;
        let sessions = body["sessions"].as_array().ok_or("no sessions")?;
        assert_eq!(sessions.len(), expected);
        let linked_row = sessions
            .iter()
            .find(|row| row["cwd"] == text(&linked))
            .ok_or("no session in the worktree")?;
        assert_eq!(linked_row["project"], text(&main));
        assert_eq!(linked_row["worktree"], text(&linked));
        Ok(())
    }
}
