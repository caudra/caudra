use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path as FilePath;
use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_agent::efficiency::tasks::capabilities;
use caudra_config::config_file::load_global_config;
use caudra_config::decisions::DecisionThresholds;
use caudra_storage::efficiency::{
    Efficiency, FILES_WRITTEN, JudgeSpend, StoredTask, TaskKind, TaskRange, TaskRecord,
};
use caudra_storage::sessions::{SessionError, private_sessions};
use caudra_storage::usage_place::place;
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::{self, JoinError};

use crate::node::NodeState;
use crate::precondition::refused;

pub(super) const READ_OPERATION: &str = "efficiency.read";
pub(super) const EFFICIENCY_PATH: &str = "/manage/efficiency";
/// The shape of every answer under `manage/efficiency`. Raised when a field
/// changes meaning or goes; a new field is only added.
const EFFICIENCY_VERSION: u32 = 1;
/// Newest tasks one answer carries; the browser aggregates them, so a range
/// holding more says it was cut short.
const MAX_TASK_ROWS: usize = 20_000;
const MS_PER_SECOND: i64 = 1_000;
const BAD_QUERY: &str = "bad_efficiency_query";
const UNREADABLE: &str = "efficiency_unreadable";

#[derive(Debug, Error)]
enum EfficiencyError {
    #[error("{0}")]
    Query(String),
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Worker(#[from] JoinError),
}

impl IntoResponse for EfficiencyError {
    fn into_response(self) -> Response {
        match self {
            Self::Query(message) => refused(StatusCode::BAD_REQUEST, &message, BAD_QUERY),
            Self::Storage(_) | Self::Worker(_) => {
                tracing::error!(error = %self, "could not read task efficiency");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not read task efficiency on this node",
                    UNREADABLE,
                )
            }
        }
    }
}

/// `from` and `to` are Unix seconds, as for usage.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    from: Option<i64>,
    to: Option<i64>,
    kind: Option<TaskKind>,
    project: Option<String>,
}

#[derive(Serialize)]
struct Report {
    version: u32,
    from: Option<i64>,
    to: i64,
    /// Newest first.
    tasks: Vec<Row>,
    /// The range held more than [`MAX_TASK_ROWS`] tasks, and the oldest are
    /// left out.
    truncated: bool,
    judge: Judge,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    task: StoredTask,
    project: String,
    /// Whether the task needed each capability, `null` when the judge was
    /// unsure.
    capabilities: BTreeMap<&'static str, Option<bool>>,
    /// Some turn of the task called a tool that writes files.
    wrote_files: bool,
}

#[derive(Serialize, Default)]
struct Judge {
    /// Since `from`.
    #[serde(flatten)]
    spend: JudgeSpend,
    awaiting: u64,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new().route(EFFICIENCY_PATH, get(report))
}

async fn report(
    State(state): State<Arc<NodeState>>,
    query: Result<Query<Params>, QueryRejection>,
) -> Result<Json<Report>, EfficiencyError> {
    let Query(params) = query.map_err(|error| EfficiencyError::Query(error.body_text()))?;
    let to = params.to.unwrap_or_else(|| Timestamp::now().as_second());
    let from_ms = millis(params.from.unwrap_or_default())?;
    let to_ms = millis(to)?;
    if from_ms >= to_ms {
        return Err(EfficiencyError::Query(
            "from must be earlier than to".into(),
        ));
    }
    let range = TaskRange {
        from_ms,
        to_ms,
        kind: params.kind,
    };
    task::spawn_blocking(move || {
        let Some(store) = Efficiency::open_read_only(&state.state_dir)? else {
            return Ok(Json(Report {
                version: EFFICIENCY_VERSION,
                from: params.from,
                to,
                tasks: Vec::new(),
                truncated: false,
                judge: Judge::default(),
            }));
        };
        let private = private_sessions(&state.state_dir)?;
        let shown = |task: &TaskRecord| {
            !private.contains(&task.session_id)
                && params
                    .project
                    .as_deref()
                    .is_none_or(|project| place(&task.cwd).project == project)
        };
        let confident = confident(state.config_path.as_deref());
        let mut stored = store.tasks(&range, MAX_TASK_ROWS + 1, shown)?;
        let truncated = stored.len() > MAX_TASK_ROWS;
        stored.truncate(MAX_TASK_ROWS);
        let tasks = stored
            .into_iter()
            .map(|task| {
                let labels = store.task_labels(task.id)?;
                Ok(Row {
                    project: place(&task.task.cwd).project.clone(),
                    capabilities: capabilities(&labels, confident),
                    wrote_files: labels.iter().any(|label| label.question == FILES_WRITTEN),
                    task,
                })
            })
            .collect::<Result<_, EfficiencyError>>()?;
        Ok(Json(Report {
            version: EFFICIENCY_VERSION,
            from: params.from,
            to,
            tasks,
            truncated,
            judge: Judge {
                spend: store.judge_spend(from_ms, to_ms)?,
                awaiting: store.awaiting_judge()?,
            },
        }))
    })
    .await?
}

/// The probability below which a capability label is unknown, the default
/// when the global config is absent or unreadable.
fn confident(config_path: Option<&FilePath>) -> f64 {
    let configured = || -> Result<f64, Box<dyn Error>> {
        let thresholds = match config_path {
            Some(path) => {
                load_global_config(path)?
                    .settings
                    .decisions
                    .resolve()?
                    .thresholds
            }
            None => DecisionThresholds::default(),
        };
        Ok(thresholds.task_outcome_confidence)
    };
    configured().unwrap_or_else(|error| {
        tracing::warn!(%error, "decision thresholds unreadable; using the defaults");
        DecisionThresholds::default().task_outcome_confidence
    })
}

fn millis(seconds: i64) -> Result<u64, EfficiencyError> {
    seconds
        .checked_mul(MS_PER_SECOND)
        .and_then(|ms| u64::try_from(ms).ok())
        .ok_or_else(|| EfficiencyError::Query(format!("{seconds} is out of range")))
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use caudra_agent::efficiency::tasks::{CODE_CHANGES, LONG_CONTEXT, WRITING};
    use caudra_storage::efficiency::{
        CloseReason, Efficiency, Label, NO, OutcomeSource, Settlement, TaskKind, TaskOutcome,
        TaskRecord, TaskType, TurnEnd, TurnOrigin, TurnRecord, YES,
    };
    use caudra_storage::id::{MessageId, SessionId};
    use caudra_storage::sessions::{SESSIONS_DB_FILE, SessionLease};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{BAD_QUERY, EFFICIENCY_PATH, EFFICIENCY_VERSION, MS_PER_SECOND};
    use crate::Access;
    use crate::test_server::{Reply, TestServer, self_path};

    const PROVIDER: &str = "anthropic";
    const MODEL: &str = "opus";
    const EFFORT: &str = "high";
    const CWD: &str = "/nowhere/project";
    const OTHER_CWD: &str = "/nowhere/other";
    const FROM: i64 = 1_000;
    const TO: i64 = 2_000;
    const COST: f64 = 0.5;
    const SURE: f64 = 0.9;
    const UNSURE: f64 = 0.6;
    const ROW_FIELDS: [&str; 37] = [
        "id",
        "session_id",
        "kind",
        "started_at_ms",
        "closed_at_ms",
        "close_reason",
        "outcome",
        "outcome_source",
        "confirmed",
        "uncertain",
        "turns",
        "corrections",
        "provider",
        "model",
        "effort",
        "mixed",
        "task_type",
        "size",
        "cwd",
        "project",
        "steps",
        "tool_calls",
        "tool_errors",
        "input",
        "cache_read",
        "cache_write",
        "output",
        "reasoning",
        "reasoning_estimated",
        "cost",
        "unpriced",
        "subscription",
        "subagent_cost",
        "compaction_cost",
        "duration_ms",
        "capabilities",
        "wrote_files",
    ];

    fn request(server: &TestServer, path: &str) -> Reply {
        server.send(Method::GET, &self_path(path), |request| {
            request.bearer_auth(server.server.secret().expose())
        })
    }

    fn send(server: &TestServer, path: &str) -> Result<Value, Box<dyn Error>> {
        let Reply { status, body, .. } = request(server, path);
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(serde_json::from_str(&body)?)
    }

    fn task(kind: TaskKind, closed_at_s: i64, cwd: &str) -> Settlement {
        let closed_at_ms = u64::try_from(closed_at_s * MS_PER_SECOND).unwrap();
        Settlement::Task {
            task: Box::new(TaskRecord {
                session_id: SessionId::generate(),
                kind,
                started_at_ms: closed_at_ms,
                closed_at_ms,
                close_reason: CloseReason::Quiet,
                outcome: TaskOutcome::Succeeded,
                outcome_source: OutcomeSource::Judge,
                confirmed: false,
                uncertain: false,
                turns: 1,
                corrections: 0,
                provider: PROVIDER.into(),
                model: MODEL.into(),
                effort: EFFORT.into(),
                mixed: false,
                task_type: Some(TaskType::Feature),
                size: Some(3),
                cwd: cwd.into(),
                steps: 4,
                tool_calls: 6,
                tool_errors: 0,
                input: 100,
                cache_read: 1_000,
                cache_write: 10,
                output: 300,
                reasoning: 50,
                reasoning_estimated: Some(true),
                cost: COST,
                unpriced: 0,
                subscription: false,
                subagent_cost: 0.0,
                compaction_cost: 0.0,
                duration_ms: 60_000,
            }),
            turns: Vec::new(),
        }
    }

    fn closed(report: &Value) -> Vec<i64> {
        report["tasks"]
            .as_array()
            .map(|tasks| {
                tasks
                    .iter()
                    .filter_map(|task| task["closed_at_ms"].as_i64())
                    .map(|ms| ms / MS_PER_SECOND)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_node_without_a_database_reports_no_tasks_and_creates_none() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start_with_access(Access {
            idle: true,
            ..Access::default()
        });

        let report = send(&server, &format!("{EFFICIENCY_PATH}?from={FROM}&to={TO}"))?;

        assert_eq!(
            report,
            json!({
                "version": EFFICIENCY_VERSION,
                "from": FROM,
                "to": TO,
                "tasks": [],
                "truncated": false,
                "judge": {"turns": 0, "cost": 0.0, "tokens": 0, "unpriced": 0, "awaiting": 0},
            })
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

    #[test_case("", vec![FROM + 3, FROM + 2, FROM + 1] ; "every_task_in_range")]
    #[test_case("&kind=subagent", vec![FROM + 2] ; "one_kind")]
    #[test_case(&format!("&project={OTHER_CWD}"), vec![FROM + 3] ; "one_project")]
    fn tasks_in_the_range_come_newest_first_with_their_project(
        filter: &str,
        expected: Vec<i64>,
    ) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        Efficiency::open(&server.state_dir)?.settle(
            &[
                task(TaskKind::Main, FROM - 1, CWD),
                task(TaskKind::Main, FROM + 1, CWD),
                task(TaskKind::Subagent, FROM + 2, CWD),
                task(TaskKind::Main, FROM + 3, OTHER_CWD),
                task(TaskKind::Main, TO, CWD),
            ],
            0,
        )?;

        let report = send(
            &server,
            &format!("{EFFICIENCY_PATH}?from={FROM}&to={TO}{filter}"),
        )?;

        assert_eq!(closed(&report), expected);
        assert_eq!(report["truncated"], false);
        let row = &report["tasks"][0];
        let mut fields: Vec<&str> = row
            .as_object()
            .ok_or("no row")?
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        let mut expected_fields = ROW_FIELDS;
        expected_fields.sort_unstable();
        assert_eq!(fields, expected_fields);
        assert_eq!(row["project"], row["cwd"]);
        Ok(())
    }

    #[test]
    fn a_task_of_a_session_a_private_lease_holds_is_left_out() -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let hidden = task(TaskKind::Main, FROM + 1, CWD);
        let Settlement::Task { task: record, .. } = &hidden else {
            return Err("no task".into());
        };
        let _lease = SessionLease::acquire_private(&server.state_dir, record.session_id, true)?;
        Efficiency::open(&server.state_dir)?
            .settle(&[hidden, task(TaskKind::Main, FROM + 2, CWD)], 0)?;

        let report = send(&server, &format!("{EFFICIENCY_PATH}?from={FROM}&to={TO}"))?;

        assert_eq!(closed(&report), vec![FROM + 2]);
        Ok(())
    }

    #[test]
    fn a_task_reports_what_its_turns_needed_and_whether_they_wrote_files()
    -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();
        let store = Efficiency::open(&server.state_dir)?;
        let settlement = task(TaskKind::Main, FROM + 1, CWD);
        let Settlement::Task { task: record, .. } = &settlement else {
            return Err("no task".into());
        };
        let at = u64::try_from(FROM * MS_PER_SECOND)?;
        store.append(&TurnRecord {
            session_id: record.session_id,
            prompt_id: MessageId::generate(),
            invocation_id: None,
            parent_prompt: None,
            started_at_ms: at,
            ended_at_ms: at,
            cwd: CWD.into(),
            origin: TurnOrigin::User,
            end: TurnEnd::Finished,
            tool_calls: 1,
            tool_errors: 0,
            wrote_files: true,
            models: Vec::new(),
        })?;
        let turn = store.unsettled()?[0].id;
        let label = |question: &str, label: &str, probability| Label {
            question: question.into(),
            label: label.into(),
            probability,
        };
        store.record_judgement(
            turn,
            &[
                label(CODE_CHANGES, YES, SURE),
                label(LONG_CONTEXT, NO, UNSURE),
                label(WRITING, NO, SURE),
            ],
            None,
            0,
            at,
        )?;
        let Settlement::Task { task: record, .. } = settlement else {
            return Err("no task".into());
        };
        store.settle(
            &[Settlement::Task {
                task: record,
                turns: vec![turn],
            }],
            at,
        )?;

        let report = send(&server, &format!("{EFFICIENCY_PATH}?from={FROM}&to={TO}"))?;

        let row = &report["tasks"][0];
        assert_eq!(row["wrote_files"], true);
        assert_eq!(row["capabilities"][CODE_CHANGES], true);
        assert_eq!(row["capabilities"][WRITING], false);
        assert_eq!(row["capabilities"][LONG_CONTEXT], Value::Null);
        Ok(())
    }

    #[test_case("?from=2000&to=1000" ; "from_after_to")]
    #[test_case("?kind=everything" ; "unknown_kind")]
    #[test_case("?since=1" ; "unknown_parameter")]
    fn a_malformed_query_is_refused(query: &str) -> Result<(), Box<dyn Error>> {
        let server = TestServer::start();

        let reply = request(&server, &format!("{EFFICIENCY_PATH}{query}"));

        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body)?["kind"],
            BAD_QUERY
        );
        Ok(())
    }
}
