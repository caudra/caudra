//! The apps page: how each installed app is doing, its runs, its triggers' occurrences, its
//! revisions and their source, and what the user changes from it: pausing and resuming triggers,
//! rolling back to an earlier revision, and uninstalling.
//!
//! A rollback that reaches anything the active revision could not asks first, through a 409 the
//! page answers by sending the rollback again with the `approval` it was shown, as a call of a
//! tool that writes does. A deny of the user's global permission rules for `apps.rollback`
//! refuses it. A run's outcome and effects are read as the run recorded them, with every secret
//! the run resolved already hidden.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use caudra_agent::apps::health::Dependencies;
use caudra_agent::apps::held::SpaceConnections;
use caudra_agent::apps::{connections, mcp};
use caudra_agent::cancel::CancelToken;
use caudra_agent::code::apps::{RollbackPlan, plan_rollback, web_rollback_refusal};
use caudra_agent::code::names::is_reserved;
use caudra_apps::bindings::{MCP_SERVICE, SESSION_SERVICE};
use caudra_apps::health::{Assessment, Context, McpServers, assess};
use caudra_apps::invoke::holds;
use caudra_apps::store::StoreError;
use caudra_apps::triggers::definition;
use caudra_apps::{Apps, Installed, InvokeError, MAX_RUNS_PAGE, TriggerKind, trigger_views};
use caudra_config::load_global_permissions;
use caudra_config::spaces::SpaceContext;
use caudra_storage::apps::{
    AppActivity, AppBinding, AppError, OccurrenceCursor, OccurrenceKind, OccurrenceRecord,
    OccurrenceStatus, Principal as RunPrincipal, RunRecord, RunStatus, SessionUse, SessionUser,
};
use caudra_storage::id::AppRunId;
use caudra_storage::spaces::ItemKind;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AppFrames, Conflict, ConnectionView, NO_APP, NOT_A_BROWSER, ToolView, blocking, failed,
};
use crate::app_triggers::now_ms;
use crate::auth::Principal;
use crate::routes::AppState;

const APP_PATH: &str = "/api/apps/{name}";
const RUNS_PATH: &str = "/api/apps/{name}/runs";
const RUN_PATH: &str = "/api/apps/{name}/runs/{run}";
const DISMISS_PATH: &str = "/api/apps/{name}/runs/{run}/dismiss";
const OCCURRENCES_PATH: &str = "/api/apps/{name}/triggers/{trigger}/occurrences";
const PAUSE_PATH: &str = "/api/apps/{name}/triggers/{trigger}/pause";
const RESUME_PATH: &str = "/api/apps/{name}/triggers/{trigger}/resume";
const PAUSE_ALL_PATH: &str = "/api/apps/{name}/triggers/pause";
const RESUME_ALL_PATH: &str = "/api/apps/{name}/triggers/resume";
const ROLLBACK_PATH: &str = "/api/apps/{name}/rollback";
const SOURCE_PATH: &str = "/api/apps/{name}/revisions/{revision}/source";
const SESSIONS_PATH: &str = "/api/apps/{name}/sessions";
/// How many runs or occurrences a page holds when the request names no `limit`.
const DEFAULT_PAGE: usize = 50;
/// How many of the sessions that used an app `GET /api/apps/{name}/sessions` names.
const MAX_SESSION_USERS: usize = 20;
/// The largest file whose text a source answer carries.
const MAX_SOURCE_FILE_BYTES: usize = 512 * 1024;
/// How much text one source answer carries at most. Files take from it in path order, and a file
/// that no longer fits comes without its text while a smaller one after it may still fit.
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const NO_RUN: &str = "The app has no run with this id.\n";
pub(crate) const NO_TRIGGER: &str = "The app's active revision has no trigger with this name.\n";
pub(crate) const NO_REVISION: &str = "The app's history has no revision with this digest.\n";
pub(crate) const ALREADY_ACTIVE: &str = "This revision is the active one already.\n";
pub(crate) const NO_CURSOR: &str = "The page cursor names no place in the trigger's history.\n";
pub(crate) const RUN_FINISHED: &str = "The run finished already.\n";
pub(crate) const RUN_NOT_STALLED: &str =
    "The run may still be running. It has not passed its wall-time limit.\n";

/// The routes behind `/api`'s credential, which refuse a hub before they read the request.
pub(super) fn routes() -> Router<Arc<AppState>> {
    browsers_only(
        Router::new()
            .route(APP_PATH, get(detail).delete(uninstall))
            .route(RUNS_PATH, get(runs))
            .route(RUN_PATH, get(run))
            .route(DISMISS_PATH, post(dismiss))
            .route(OCCURRENCES_PATH, get(occurrences))
            .route(PAUSE_PATH, post(pause_one))
            .route(RESUME_PATH, post(resume_one))
            .route(PAUSE_ALL_PATH, post(pause_all))
            .route(RESUME_ALL_PATH, post(resume_all))
            .route(ROLLBACK_PATH, post(rollback))
            .route(SOURCE_PATH, get(source))
            .route(SESSIONS_PATH, get(sessions)),
    )
}

fn browsers_only<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router.route_layer(middleware::from_fn(refuse_hubs))
}

async fn refuse_hubs(request: Request, next: Next) -> Response {
    if matches!(
        request.extensions().get::<Principal>(),
        Some(Principal::Hub(_))
    ) {
        return (StatusCode::FORBIDDEN, NOT_A_BROWSER).into_response();
    }
    next.run(request).await
}

/// What `GET /api/apps` adds to each app: how it is doing, its newest runs, when a trigger
/// next fires and how many are paused.
#[derive(Serialize)]
pub(super) struct Summary {
    #[serde(flatten)]
    assessment: Assessment,
    /// The newest run that finished.
    last_run: Option<RunSummary>,
    /// The newest run still started, while within its stall limit.
    running: Option<RunSummary>,
    /// When the soonest schedule that is not paused next fires, unix milliseconds.
    next_fire: Option<u64>,
    paused_triggers: usize,
}

#[derive(Serialize)]
struct RunSummary {
    run: String,
    tool: String,
    status: RunStatus,
    principal: RunPrincipal,
    started_at: u64,
    finished_at: Option<u64>,
}

impl From<&RunRecord> for RunSummary {
    fn from(record: &RunRecord) -> Self {
        Self {
            run: record.id.to_string(),
            tool: record.tool.clone(),
            status: record.status,
            principal: record.principal,
            started_at: record.started_at,
            finished_at: record.finished_at,
        }
    }
}

/// A run with what it did, as `GET /api/apps/{name}/runs` lists it.
#[derive(Serialize)]
struct RunView {
    run: String,
    tool: String,
    revision: String,
    principal: RunPrincipal,
    principal_id: Option<String>,
    /// The key of the trigger occurrence the run is for.
    occurrence: Option<String>,
    status: RunStatus,
    input_digest: Option<String>,
    /// Its result's size and logs, or its error and logs.
    outcome: Option<Value>,
    /// The requests, connection calls, sessions and notifications it made, without bodies.
    effects: Option<Value>,
    started_at: u64,
    finished_at: Option<u64>,
}

/// A session that used the app, as `GET /api/apps/{name}/sessions` lists it.
#[derive(Serialize)]
struct SessionUserView {
    session_id: String,
    last_used_ms: u64,
    via: SessionUse,
}

impl From<SessionUser> for SessionUserView {
    fn from(user: SessionUser) -> Self {
        Self {
            session_id: user.session,
            last_used_ms: user.used_at,
            via: user.via,
        }
    }
}

impl From<RunRecord> for RunView {
    fn from(record: RunRecord) -> Self {
        Self {
            run: record.id.to_string(),
            tool: record.tool,
            revision: record.revision,
            principal: record.principal,
            principal_id: record.principal_id,
            occurrence: record.occurrence,
            status: record.status,
            input_digest: record.input_digest,
            outcome: record.outcome.as_deref().map(stored_json),
            effects: record.effects.as_deref().map(stored_json),
            started_at: record.started_at,
            finished_at: record.finished_at,
        }
    }
}

#[derive(Serialize)]
struct OccurrenceView {
    id: i64,
    key: String,
    kind: OccurrenceKind,
    scheduled_for: u64,
    status: OccurrenceStatus,
    detail: Option<String>,
    run: Option<String>,
    started_at: Option<u64>,
    created_at: u64,
    updated_at: u64,
}

impl From<OccurrenceRecord> for OccurrenceView {
    fn from(record: OccurrenceRecord) -> Self {
        Self {
            id: record.id,
            key: record.key,
            kind: record.kind,
            scheduled_for: record.scheduled_for,
            status: record.status,
            detail: record.detail,
            run: record.run.map(|run| run.to_string()),
            started_at: record.started_at,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

/// `GET /api/apps/{name}`.
#[derive(Serialize)]
struct AppDetail {
    name: String,
    description: String,
    revision: String,
    /// When the revision became active, unix milliseconds.
    activated_at: u64,
    ui: bool,
    shadowed: bool,
    #[serde(flatten)]
    assessment: Assessment,
    last_run: Option<RunSummary>,
    running: Option<RunSummary>,
    tools: Vec<ToolView>,
    triggers: Vec<TriggerDetail>,
    /// Newest first.
    revisions: Vec<RevisionView>,
    bindings: Vec<BindingView>,
    state: StateUsage,
}

#[derive(Serialize)]
struct TriggerDetail {
    name: String,
    #[serde(flatten)]
    definition: TriggerKind,
    /// When a schedule next fires, unix milliseconds; `None` for a webhook or while paused.
    next: Option<u64>,
    /// Since when its definition is active, unix milliseconds.
    active_since: u64,
    paused_at: Option<u64>,
    /// Its newest occurrence that left the queue.
    last: Option<OccurrenceView>,
}

#[derive(Serialize)]
struct RevisionView {
    revision: String,
    published_at: u64,
    state_version: u32,
    active: bool,
}

#[derive(Serialize)]
struct BindingView {
    #[serde(flatten)]
    connection: ConnectionView,
    granted_at: u64,
    status: BindingStatus,
}

/// Whether a binding's connection can serve the app's calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BindingStatus {
    Connected,
    /// The connection is no longer saved.
    Missing,
    /// The connection signs in as another user than the one the role was granted for.
    OtherUser,
    /// The binding was granted for another revision, whose roles differ from the active one's.
    Outdated,
    /// The MCP server is disabled.
    Disabled,
    /// The MCP server's definition is not the one the role was granted.
    Changed,
    /// The saved connections or the MCP config could not be read.
    Unknown,
}

#[derive(Serialize)]
struct StateUsage {
    bytes: u64,
    limit: u64,
}

#[derive(Deserialize)]
struct RunsPage {
    before: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct OccurrencesPage {
    before: Option<String>,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct RunsReply {
    runs: Vec<RunView>,
    /// What `before` continues the list from, while the page came back full.
    next: Option<String>,
}

#[derive(Serialize)]
struct OccurrencesReply {
    occurrences: Vec<OccurrenceView>,
    /// What `before` continues the list from, while the page came back full.
    next: Option<String>,
}

#[derive(Deserialize)]
struct RollbackRequest {
    /// The revision to make active again.
    revision: String,
    /// The revision the page shows as active.
    expected: String,
    /// The `approval` of the [`RollbackRefusal::Confirm`] the user answered.
    #[serde(default)]
    approval: Option<String>,
}

#[derive(Deserialize)]
struct UninstallRequest {
    /// The revision the page shows as active.
    revision: String,
}

/// `GET /api/apps/{name}/revisions/{revision}/source`.
#[derive(Serialize)]
struct SourceReply {
    revision: String,
    /// In path byte order.
    files: Vec<SourceFile>,
}

#[derive(Serialize)]
struct SourceFile {
    path: String,
    bytes: u64,
    /// Its content's object id, the same for two files exactly when their content is, which
    /// tells two revisions' files apart without their text.
    id: String,
    /// `None` when `omitted` says why.
    text: Option<String>,
    omitted: Option<Omitted>,
}

/// Why a source file comes without its text.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Omitted {
    Binary,
    /// Past [`MAX_SOURCE_FILE_BYTES`].
    TooLarge,
    /// The files before it in path order took what [`MAX_SOURCE_BYTES`] leaves.
    OverBudget,
}

/// Why a rollback did not run.
#[derive(Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum RollbackRefusal {
    /// The target reaches what the active revision could not: `context` says what, and a
    /// rollback sent again with `approval` runs while all of it stays the same.
    Confirm {
        revision: String,
        active: String,
        context: String,
        connections: Vec<ConnectionView>,
        approval: String,
    },
    /// The target keeps its state in an older layout than the app's state has now.
    StateVersion { message: String },
    /// Its roles cannot be bound: `message` says why.
    Unbindable { message: String },
    /// A rule of the user's denies it.
    Denied { message: String },
}

impl IntoResponse for RollbackRefusal {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Denied { .. } => StatusCode::FORBIDDEN,
            _ => StatusCode::CONFLICT,
        };
        (status, Json(self)).into_response()
    }
}

/// The app summary `GET /api/apps` lists `app` with, assessed in `context`.
pub(super) fn summary(app: &Installed, activity: &AppActivity, context: &Context) -> Summary {
    let assessment = assess(&app.meta, &app.revision, activity, context);
    let next_fire = trigger_views(&app.meta, context.now_ms)
        .into_iter()
        .filter(|trigger| !activity.paused.contains_key(&trigger.name))
        .filter_map(|trigger| trigger.next)
        .min();
    Summary {
        assessment,
        last_run: activity.finished.as_ref().map(RunSummary::from),
        running: activity
            .open
            .as_ref()
            .filter(|run| !context.stalled(run))
            .map(RunSummary::from),
        next_fire,
        paused_triggers: app
            .meta
            .triggers
            .iter()
            .filter(|trigger| activity.paused.contains_key(&trigger.name))
            .count(),
    }
}

/// Runs `work` off the runtime with the page's service, answering the refusal when the apps do
/// not open.
async fn with_page(
    state: &AppState,
    work: impl FnOnce(&AppFrames, &Apps) -> Response + Send + 'static,
) -> Response {
    let frames = Arc::clone(&state.apps);
    let apps = match frames.apps() {
        Ok(apps) => apps,
        Err(refusal) => return *refusal,
    };
    blocking(move || work(&frames, &apps)).await
}

/// `GET /api/apps/{name}`: the app's health, triggers, revisions, connections and state.
async fn detail(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    with_page(&state, move |frames, apps| {
        answered(detailed(frames, apps, &name).map(|detail| Json(detail).into_response()))
    })
    .await
}

fn detailed(frames: &AppFrames, apps: &Apps, name: &str) -> Result<AppDetail, InvokeError> {
    let active = apps
        .store()
        .activations(name)?
        .ok_or_else(|| InvokeError::NotInstalled(name.to_owned()))?;
    let meta = apps.meta(&active.revision)?;
    let now = now_ms();
    let activity = apps.activity(name, now)?;
    let dependencies = Dependencies::read(&frames.state_dir);
    let installed = Installed {
        revision: active.revision.clone(),
        meta: Arc::clone(&meta),
    };
    let Summary {
        assessment,
        last_run,
        running,
        ..
    } = summary(
        &installed,
        &activity,
        &dependencies.context(now, apps.stalled_after()),
    );
    let views: BTreeMap<String, Option<u64>> = trigger_views(&meta, now)
        .into_iter()
        .map(|view| (view.name, view.next))
        .collect();
    let mut latest = activity.latest;
    let triggers = meta
        .triggers
        .iter()
        .map(|trigger| {
            let paused_at = activity.paused.get(&trigger.name).copied();
            TriggerDetail {
                name: trigger.name.clone(),
                definition: trigger.kind.clone(),
                next: views
                    .get(&trigger.name)
                    .copied()
                    .flatten()
                    .filter(|_| paused_at.is_none()),
                active_since: active.since(&trigger.name, &definition(trigger)),
                paused_at,
                last: latest.remove(&trigger.name).map(OccurrenceView::from),
            }
        })
        .collect();
    let revisions = apps
        .store()
        .history(name)?
        .into_iter()
        .map(|revision| RevisionView {
            active: revision.digest == active.revision.digest,
            revision: revision.digest,
            published_at: revision.published_at,
            state_version: revision.state_version,
        })
        .collect();
    let bindings = activity
        .bindings
        .into_iter()
        .map(|binding| BindingView {
            status: binding_status(&binding, &installed, &dependencies),
            granted_at: binding.granted_at,
            connection: ConnectionView::from(binding),
        })
        .collect();
    Ok(AppDetail {
        name: meta.name.clone(),
        description: meta.description.clone(),
        ui: apps.has_ui(&active.revision)?,
        shadowed: is_reserved(&meta.name),
        activated_at: active.activated_at,
        assessment,
        last_run,
        running,
        tools: meta.tools.iter().map(ToolView::from).collect(),
        triggers,
        revisions,
        bindings,
        state: StateUsage {
            bytes: apps.state_usage(name)?,
            limit: apps.limits().state_bytes,
        },
        revision: active.revision.digest,
    })
}

/// Whether `binding` of `app` serves its calls, by the `dependencies` its health read.
fn binding_status(
    binding: &AppBinding,
    app: &Installed,
    dependencies: &Dependencies,
) -> BindingStatus {
    if !holds(binding, &app.revision, &app.meta) {
        return BindingStatus::Outdated;
    }
    match binding.service.as_str() {
        SESSION_SERVICE => return BindingStatus::Connected,
        MCP_SERVICE => return mcp_binding_status(binding, &dependencies.mcp),
        _ => {}
    }
    let Some(saved) = dependencies.available.as_deref() else {
        return BindingStatus::Unknown;
    };
    match saved.iter().find(|saved| saved.id == binding.connection) {
        None => BindingStatus::Missing,
        Some(saved) if saved.identity != binding.identity => BindingStatus::OtherUser,
        Some(_) => BindingStatus::Connected,
    }
}

/// Whether the user's MCP config still serves `binding` as it was granted.
fn mcp_binding_status(binding: &AppBinding, servers: &McpServers) -> BindingStatus {
    match servers
        .servers
        .iter()
        .find(|server| server.name == binding.connection)
    {
        None if servers.complete => BindingStatus::Missing,
        None => BindingStatus::Unknown,
        Some(server) if server.authority != binding.identity => BindingStatus::Changed,
        Some(server) if !server.enabled => BindingStatus::Disabled,
        Some(_) => BindingStatus::Connected,
    }
}

/// `GET /api/apps/{name}/runs?before=&limit=`: the app's runs, newest first.
async fn runs(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    query: Result<Query<RunsPage>, QueryRejection>,
) -> Response {
    let Query(page) = match query {
        Ok(query) => query,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let before = match page
        .before
        .as_deref()
        .map(str::parse::<AppRunId>)
        .transpose()
    {
        Ok(before) => before,
        Err(_) => return (StatusCode::BAD_REQUEST, NO_RUN).into_response(),
    };
    let limit = page_limit(page.limit);
    with_page(&state, move |_, apps| {
        answered(apps.runs(&name, before, limit).map(|runs| {
            let next = (runs.len() == limit)
                .then(|| runs.last().map(|run| run.id.to_string()))
                .flatten();
            Json(RunsReply {
                runs: runs.into_iter().map(RunView::from).collect(),
                next,
            })
            .into_response()
        }))
    })
    .await
}

/// `GET /api/apps/{name}/sessions`: the sessions that called the app's tools, checked it out or
/// published it, the one that did so last first.
async fn sessions(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    with_page(&state, move |_, apps| {
        answered(apps.session_users(&name, MAX_SESSION_USERS).map(|users| {
            let users: Vec<SessionUserView> =
                users.into_iter().map(SessionUserView::from).collect();
            Json(users).into_response()
        }))
    })
    .await
}

/// `GET /api/apps/{name}/runs/{run}`: one run with its outcome and effects.
async fn run(
    State(state): State<Arc<AppState>>,
    Path((name, run)): Path<(String, String)>,
) -> Response {
    let Ok(run) = run.parse::<AppRunId>() else {
        return (StatusCode::NOT_FOUND, NO_RUN).into_response();
    };
    with_page(&state, move |_, apps| {
        answered(apps.run_record(&name, run).map(|record| match record {
            Some(record) => Json(RunView::from(record)).into_response(),
            None => (StatusCode::NOT_FOUND, NO_RUN).into_response(),
        }))
    })
    .await
}

/// `POST /api/apps/{name}/runs/{run}/dismiss`: settles a run left started past its stall limit
/// as failed with its outcome unknown, so it no longer holds the app's health.
async fn dismiss(
    State(state): State<Arc<AppState>>,
    Path((name, run)): Path<(String, String)>,
) -> Response {
    let Ok(run) = run.parse::<AppRunId>() else {
        return (StatusCode::NOT_FOUND, NO_RUN).into_response();
    };
    with_page(&state, move |_, apps| {
        answered(apps.dismiss_run(&name, run, now_ms()).map(|()| {
            tracing::info!(app = %name, %run, "dismissed an app run left started");
            StatusCode::NO_CONTENT.into_response()
        }))
    })
    .await
}

/// `GET /api/apps/{name}/triggers/{trigger}/occurrences?before=&limit=`: the trigger's
/// occurrences, the latest first.
async fn occurrences(
    State(state): State<Arc<AppState>>,
    Path((name, trigger)): Path<(String, String)>,
    query: Result<Query<OccurrencesPage>, QueryRejection>,
) -> Response {
    let Query(page) = match query {
        Ok(query) => query,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let before = match page
        .before
        .as_deref()
        .map(str::parse::<OccurrenceCursor>)
        .transpose()
    {
        Ok(before) => before,
        Err(_) => return (StatusCode::BAD_REQUEST, NO_CURSOR).into_response(),
    };
    let limit = page_limit(page.limit);
    with_page(&state, move |_, apps| {
        let listed = apps.active(&name).and_then(|active| {
            let active = active.ok_or_else(|| InvokeError::NotInstalled(name.clone()))?;
            if active.meta.trigger(&trigger).is_none() {
                return Ok(None);
            }
            apps.occurrences(&name, &trigger, before, limit).map(Some)
        });
        answered(listed.map(|listed| match listed {
            None => (StatusCode::NOT_FOUND, NO_TRIGGER).into_response(),
            Some(occurrences) => {
                let next = (occurrences.len() == limit)
                    .then(|| {
                        occurrences
                            .last()
                            .map(|occurrence| OccurrenceCursor::from(occurrence).to_string())
                    })
                    .flatten();
                Json(OccurrencesReply {
                    occurrences: occurrences.into_iter().map(OccurrenceView::from).collect(),
                    next,
                })
                .into_response()
            }
        }))
    })
    .await
}

/// `POST /api/apps/{name}/triggers/{trigger}/pause`.
async fn pause_one(
    State(state): State<Arc<AppState>>,
    Path((name, trigger)): Path<(String, String)>,
) -> Response {
    paused(&state, name, Some(trigger), true).await
}

/// `POST /api/apps/{name}/triggers/{trigger}/resume`.
async fn resume_one(
    State(state): State<Arc<AppState>>,
    Path((name, trigger)): Path<(String, String)>,
) -> Response {
    paused(&state, name, Some(trigger), false).await
}

/// `POST /api/apps/{name}/triggers/pause`: pauses every trigger of the active revision.
async fn pause_all(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    paused(&state, name, None, true).await
}

/// `POST /api/apps/{name}/triggers/resume`: resumes every trigger of the active revision.
async fn resume_all(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    paused(&state, name, None, false).await
}

/// Pauses or resumes `trigger`, or every trigger, answering how many changed.
async fn paused(state: &AppState, name: String, trigger: Option<String>, pause: bool) -> Response {
    with_page(state, move |_, apps| {
        let trigger = trigger.as_deref();
        let changed = match pause {
            true => apps
                .pause(&name, trigger)
                .map(|paused| json!({ "paused": paused })),
            false => apps
                .resume(&name, trigger, now_ms())
                .map(|resumed| json!({ "resumed": resumed })),
        };
        answered(changed.map(|changed| Json(changed).into_response()))
    })
    .await
}

/// `POST /api/apps/{name}/rollback`: makes a revision of the app's history active again, if
/// the active one is still `expected`. One that reaches more asks first.
async fn rollback(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    body: Result<Json<RollbackRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match body {
        Ok(body) => body,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let (_cancel_when_dropped, cancel) = CancelToken::new();
    with_page(&state, move |frames, apps| {
        answered(rolled_back(frames, apps, &name, request, &cancel))
    })
    .await
}

/// Rolls `name` back as `request` asks, the servers its roles bind to listing their tools until
/// `cancel` fires, as when the request is dropped.
fn rolled_back(
    frames: &AppFrames,
    apps: &Apps,
    name: &str,
    request: RollbackRequest,
    cancel: &CancelToken,
) -> Result<Response, InvokeError> {
    let active = apps
        .active(name)?
        .ok_or_else(|| InvokeError::NotInstalled(name.to_owned()))?;
    if active.revision.digest != request.expected {
        return Ok(Conflict::RevisionChanged {
            revision: active.revision.digest,
        }
        .into_response());
    }
    if request.revision == request.expected {
        return Ok((StatusCode::BAD_REQUEST, ALREADY_ACTIVE).into_response());
    }
    let history = apps.store().history(name)?;
    if !history
        .iter()
        .any(|revision| revision.digest == request.revision)
    {
        return Ok((StatusCode::NOT_FOUND, NO_REVISION).into_response());
    }
    let servers = mcp::pool(&frames.state_dir);
    let planned = SpaceContext::enter_home(&frames.state_dir, ItemKind::App, name)
        .map_err(|refusal| refusal.to_string())
        .and_then(|space| {
            let reachable = SpaceConnections::new(connections(&frames.state_dir), space.clone());
            plan_rollback(
                apps,
                &space,
                Some(&reachable),
                Some(&servers),
                cancel,
                name,
                &request.revision,
            )
        });
    let plan = match planned {
        Ok(plan) => plan,
        Err(message) => return Ok(RollbackRefusal::Unbindable { message }.into_response()),
    };
    if plan.active != request.expected {
        return Ok(Conflict::RevisionChanged {
            revision: plan.active,
        }
        .into_response());
    }
    if let Some(message) = web_rollback_refusal(load_global_permissions(), name, &plan) {
        return Ok(RollbackRefusal::Denied { message }.into_response());
    }
    let approval = plan.approval(name);
    if plan.widens && request.approval.as_deref() != Some(approval.as_str()) {
        return Ok(confirmation(plan, approval).into_response());
    }
    match apps.rollback(
        name,
        &plan.target.digest,
        &plan.active,
        &plan.bindings,
        &plan.read,
    ) {
        Ok(published) => Ok(Json(json!({
            "revision": published.digest,
            "previous": published.previous,
        }))
        .into_response()),
        Err(error @ InvokeError::StateVersion { .. }) => Ok(RollbackRefusal::StateVersion {
            message: error.to_string(),
        }
        .into_response()),
        Err(error) => Err(error),
    }
}

fn confirmation(plan: RollbackPlan, approval: String) -> RollbackRefusal {
    RollbackRefusal::Confirm {
        revision: plan.target.digest,
        active: plan.active,
        context: plan.context,
        connections: plan
            .bindings
            .into_iter()
            .map(ConnectionView::from)
            .collect(),
        approval,
    }
}

/// `DELETE /api/apps/{name}?revision=`: uninstalls the app, if its active revision is still
/// `revision`: its revisions, state, runs, occurrences, connections and pauses go with it.
async fn uninstall(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    query: Result<Query<UninstallRequest>, QueryRejection>,
) -> Response {
    let Query(request) = match query {
        Ok(query) => query,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    with_page(&state, move |frames, apps| {
        answered(apps.uninstall(&name, &request.revision).map(|()| {
            frames.forget(&name);
            tracing::info!(
                app = %name,
                revision = %request.revision,
                "uninstalled an app from the web UI"
            );
            StatusCode::NO_CONTENT.into_response()
        }))
    })
    .await
}

/// `GET /api/apps/{name}/revisions/{revision}/source`: every file of a revision in the app's
/// history, with the text of each text file that fits, read one file at a time and checked
/// against its object id.
async fn source(
    State(state): State<Arc<AppState>>,
    Path((name, revision)): Path<(String, String)>,
) -> Response {
    with_page(&state, move |_, apps| {
        answered(source_files(apps, &name, &revision).map(|reply| Json(reply).into_response()))
    })
    .await
}

fn source_files(apps: &Apps, name: &str, digest: &str) -> Result<SourceReply, InvokeError> {
    let store = apps.store();
    if store.active(name)?.is_none() {
        return Err(InvokeError::NotInstalled(name.to_owned()));
    }
    let revision = store.revision(name, Some(digest))?;
    let mut budget = MAX_SOURCE_BYTES;
    let files = store
        .files(&revision)?
        .into_iter()
        .map(|file| {
            let (text, omitted) =
                match source_text(file.bytes, &mut budget, || store.read_file(&file))? {
                    Ok(text) => (Some(text), None),
                    Err(why) => (None, Some(why)),
                };
            Ok(SourceFile {
                id: file.id(),
                path: file.path,
                bytes: file.bytes,
                text,
                omitted,
            })
        })
        .collect::<Result<_, StoreError>>()?;
    Ok(SourceReply {
        revision: revision.digest,
        files,
    })
}

/// The text of a file of `bytes` bytes, taken out of `budget`, or why a source answer carries
/// none. `read` runs only for a file that fits.
fn source_text<E>(
    bytes: u64,
    budget: &mut usize,
    read: impl FnOnce() -> Result<Vec<u8>, E>,
) -> Result<Result<String, Omitted>, E> {
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    if bytes > MAX_SOURCE_FILE_BYTES {
        return Ok(Err(Omitted::TooLarge));
    }
    if bytes > *budget {
        return Ok(Err(Omitted::OverBudget));
    }
    match String::from_utf8(read()?) {
        Ok(text) if !text.contains('\0') => {
            *budget -= bytes;
            Ok(Ok(text))
        }
        _ => Ok(Err(Omitted::Binary)),
    }
}

/// `answer`, or the response its error comes to.
fn answered(answer: Result<Response, InvokeError>) -> Response {
    match answer {
        Ok(response) => response,
        Err(
            InvokeError::NotInstalled(_)
            | InvokeError::Store(StoreError::NotPublished(_) | StoreError::InvalidName(_)),
        ) => (StatusCode::NOT_FOUND, NO_APP).into_response(),
        Err(InvokeError::UnknownTrigger { .. }) => {
            (StatusCode::NOT_FOUND, NO_TRIGGER).into_response()
        }
        Err(InvokeError::Store(StoreError::UnknownRevision { .. })) => {
            (StatusCode::NOT_FOUND, NO_REVISION).into_response()
        }
        Err(InvokeError::Store(StoreError::Conflict {
            found: Some(found), ..
        })) => Conflict::RevisionChanged { revision: found }.into_response(),
        Err(InvokeError::Store(StoreError::Conflict { found: None, .. })) => {
            (StatusCode::NOT_FOUND, NO_APP).into_response()
        }
        Err(InvokeError::Storage(AppError::RunNotFound(_))) => {
            (StatusCode::NOT_FOUND, NO_RUN).into_response()
        }
        Err(InvokeError::Storage(AppError::AlreadyFinished { .. })) => {
            (StatusCode::CONFLICT, RUN_FINISHED).into_response()
        }
        Err(InvokeError::NotStalled { .. }) => {
            (StatusCode::CONFLICT, RUN_NOT_STALLED).into_response()
        }
        Err(error) => failed(&error),
    }
}

fn page_limit(asked: Option<usize>) -> usize {
    asked.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_RUNS_PAGE)
}

/// JSON the ledger stored, or its text when it does not parse.
fn stored_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::convert::Infallible;
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use axum::body::Body;
    use axum::extract::{Path as Captured, Query, Request};
    use axum::routing::any;
    use axum::{Json, Router};
    use caudra_agent::apps::home_host;
    use caudra_agent::cancel::CancelToken;
    use caudra_apps::bundle::APP_SOURCE;
    use caudra_apps::triggers::PAUSED;
    use caudra_apps::{Apps, Bundle, Caller};
    use caudra_config::global_config_dir;
    use caudra_storage::apps::{
        AppBinding, Budget, NewOccurrence, OccurrenceKind, OccurrenceStatus,
        Principal as RunPrincipal, RunStart, SourceUse,
    };
    use caudra_storage::sessions::{SESSIONS_DB_FILE, SessionDatabase};
    use futures_lite::future;
    use http::{Method, StatusCode};
    use hyper::service::Service;
    use hyper_util::service::TowerToHyperService;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        ALREADY_ACTIVE, BindingStatus, MAX_SOURCE_BYTES, MAX_SOURCE_FILE_BYTES, McpServers, NO_APP,
        NO_REVISION, NO_RUN, NO_TRIGGER, Omitted, RUN_FINISHED, RUN_NOT_STALLED,
        mcp_binding_status, source_text,
    };
    use crate::app_triggers::now_ms;
    use crate::apps::shared;
    use crate::auth::{HubCaller, Principal};
    use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config};
    use caudra_apps::bindings::MCP_SERVICE;
    use caudra_apps::health::McpServerState;

    const MCP_SERVER: &str = "linear";
    const GRANTED: &str = "granted-authority";
    const REDEFINED: &str = "redefined-authority";

    const STANDUP: &str = "../caudra-apps/tests/examples/standup";
    const TRIAGE: &str = "../caudra-apps/tests/examples/triage";
    const APP: &str = "standup";
    const TRIAGE_APP: &str = "triage";
    const DAILY: &str = "daily";
    const PUSHED: &str = "pushed";
    const MISSING: &str = "missing";
    const ADD_NOTE: &str = "add_note";
    const NOTES: &str = "notes";
    const NOTE: &str = "shipped the apps page";
    const USES: &str = r#"uses: { http: ["https://status.example.com"] },"#;
    const TRIGGERS: &str = r#"triggers: {
    daily: { schedule: { cron: "0 9 * * *", timezone: "UTC" } },
    pushed: { webhook: { secret: "HOOK_SECRET" } },
  },
  uses: { http: ["https://status.example.com"] },"#;
    const HANDLERS: &str = "
export async function on_daily(_event: ScheduleEvent, _ctx: AppContext) {}
export async function on_pushed(_event: WebhookEvent, _ctx: AppContext) {}
";
    const WIDER_USES: &str =
        r#"uses: { http: ["https://status.example.com", "https://wider.example.com"] },"#;
    const WIDER_ORIGIN: &str = "+ http https://wider.example.com";
    const TRACKER: &str = "tracker";
    const JIRA: &str = "jira";
    const CONNECTION_ID: &str = "jira-1";
    const CONNECTION_LABEL: &str = "alice on acme.atlassian.net";
    const POST: &str = "POST";
    const OCCURRENCE_KEYS: [&str; 2] = ["delivery-1", "delivery-2"];
    const DEFINITION: &str = "{}";
    const HOUR_MS: u64 = 3_600_000;
    const RUNS_PER_HOUR: u32 = 60;
    const PAGE_OF_ONE: usize = 1;
    const CONFIRM: &str = "confirm";
    const REVISION_CHANGED: &str = "revision_changed";
    const DENIED: &str = "denied";
    const STALE_REVISION: &str = "0000";
    const NOT_A_RUN: &str = "not-a-run";
    const PERMISSIONS_FILE: &str = "permissions.toml";
    const RULES_VERSION: &str = "version = 4\n\n";
    const LONG_AGO: u64 = 1;
    const HUB: &str = "hub";
    const CALLER: &str = "01j2jxsb4pex5vsjsg42ctg1bz";
    const PUBLISHER: &str = "01j2jxsb4pex5vsjsg42ctg1c0";
    const LOGO_BYTES: &[u8] = &[0x89, b'P', b'N', b'G', 0, 0xff];
    const UNREAD: &str = "a file that does not fit is never read";

    struct Rig {
        server: TestServer,
        token: String,
    }

    impl Rig {
        fn start() -> Self {
            let server = TestServer::start();
            let token = server.device_token();
            Self { server, token }
        }

        fn apps(&self) -> Arc<Apps> {
            shared(&self.server.state_dir).unwrap()
        }

        fn publish(&self, bundle: &Bundle) -> String {
            let apps = self.apps();
            let active = apps.active(APP).unwrap().map(|app| app.revision.digest);
            apps.publish(bundle, active.as_deref(), &[]).unwrap().digest
        }

        fn invoke(&self, tool: &str, input: Value) {
            let apps = self.apps();
            let revision = apps.active(APP).unwrap().unwrap().revision.digest;
            let host = home_host(&self.server.state_dir, APP, CancelToken::none()).unwrap();
            let caller = Caller {
                principal: RunPrincipal::Session,
                id: None,
            };
            apps.invoke(APP, tool, input, &revision, caller, &host)
                .unwrap();
        }

        fn send(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
            let token = self.token.clone();
            self.server.send(method, path, |request| {
                let request = request.bearer_auth(token);
                match body {
                    Some(body) => request.json(&body),
                    None => request,
                }
            })
        }

        fn get(&self, path: &str) -> Value {
            let reply = self.send(Method::GET, path, None);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            serde_json::from_str(&reply.body).unwrap()
        }

        fn listed(&self) -> Value {
            self.get(super::super::APPS_PATH)["apps"][0].clone()
        }

        fn rollback(&self, revision: &str, expected: &str, approval: Option<&Value>) -> Reply {
            self.send(
                Method::POST,
                &format!("/api/apps/{APP}/rollback"),
                Some(json!({ "revision": revision, "expected": expected, "approval": approval })),
            )
        }
    }

    fn standup() -> Bundle {
        Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(STANDUP)).unwrap()
    }

    fn rewritten(edit: impl FnOnce(String) -> String) -> Bundle {
        let mut files = standup().files().to_vec();
        let (_, source) = files
            .iter_mut()
            .find(|(path, _)| path == APP_SOURCE)
            .unwrap();
        *source = edit(String::from_utf8(source.clone()).unwrap()).into_bytes();
        Bundle::new(files).unwrap()
    }

    fn with_triggers() -> Bundle {
        rewritten(|source| source.replacen(USES, TRIGGERS, 1) + HANDLERS)
    }

    fn wider() -> Bundle {
        rewritten(|source| source.replacen(USES, WIDER_USES, 1))
    }

    fn body(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap()
    }

    fn deliver(rig: &Rig, key: &str, at: u64) {
        let database = SessionDatabase::open_state(&rig.server.state_dir).unwrap();
        let app = database.app_installation(APP).unwrap().unwrap().id;
        database
            .admit_app_delivery(
                NewOccurrence {
                    installation: app,
                    trigger: PUSHED,
                    kind: OccurrenceKind::Webhook,
                    definition: DEFINITION,
                    key,
                    scheduled_for: at,
                    status: OccurrenceStatus::Pending,
                    event: None,
                    detail: None,
                },
                &Budget {
                    now: at,
                    window_ms: HOUR_MS,
                    runs: RUNS_PER_HOUR,
                },
                PAUSED,
            )
            .unwrap();
    }

    #[test]
    fn the_list_tells_each_apps_health_and_its_newest_run() {
        let rig = Rig::start();
        rig.publish(&standup());
        rig.invoke(NOTES, json!({}));

        let app = rig.listed();

        assert_eq!(app["health"], "ok", "{app}");
        assert_eq!(app["reasons"], json!([]));
        assert_eq!(app["last_run"]["tool"], NOTES);
        assert_eq!(app["last_run"]["status"], "completed");
        assert_eq!(app["running"], Value::Null);
        assert_eq!(app["next_fire"], Value::Null);
        assert_eq!(app["paused_triggers"], 0);
    }

    #[test]
    fn a_paused_trigger_is_a_note_until_it_resumes() {
        let rig = Rig::start();
        rig.publish(&with_triggers());

        let paused = rig.send(
            Method::POST,
            &format!("/api/apps/{APP}/triggers/{DAILY}/pause"),
            None,
        );
        let listed = rig.listed();
        let detail = rig.get(&format!("/api/apps/{APP}"));
        let resumed = rig.send(
            Method::POST,
            &format!("/api/apps/{APP}/triggers/resume"),
            None,
        );

        assert_eq!(body(&paused), json!({ "paused": 1 }));
        assert_eq!(
            listed["health"], "ok",
            "one of two triggers paused: {listed}"
        );
        assert_eq!(listed["paused_triggers"], 1);
        assert_eq!(listed["next_fire"], Value::Null);
        assert_eq!(listed["reasons"][0]["kind"], "trigger_paused");
        let daily = &detail["triggers"][0];
        assert_eq!(daily["name"], DAILY);
        assert_eq!(daily["kind"], "schedule");
        assert!(daily["paused_at"].is_u64(), "{daily}");
        assert_eq!(daily["next"], Value::Null);
        assert_eq!(body(&resumed), json!({ "resumed": 1 }));
        assert_eq!(rig.listed()["health"], "ok");
        assert!(rig.listed()["next_fire"].is_u64());
    }

    #[test]
    fn pausing_every_trigger_pauses_each() {
        let rig = Rig::start();
        rig.publish(&with_triggers());

        let paused = rig.send(
            Method::POST,
            &format!("/api/apps/{APP}/triggers/pause"),
            None,
        );

        assert_eq!(body(&paused), json!({ "paused": 2 }));
        let listed = rig.listed();
        assert_eq!(listed["paused_triggers"], 2);
        assert_eq!(listed["health"], "paused", "{listed}");
    }

    #[test_case(APP, MISSING, NO_TRIGGER ; "an_unknown_trigger")]
    #[test_case(MISSING, DAILY, NO_APP ; "an_unknown_app")]
    fn pausing_what_does_not_exist_is_not_found(app: &str, trigger: &str, told: &str) {
        let rig = Rig::start();
        rig.publish(&with_triggers());

        let reply = rig.send(
            Method::POST,
            &format!("/api/apps/{app}/triggers/{trigger}/pause"),
            None,
        );

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, told);
    }

    #[test]
    fn a_run_reads_with_its_outcome_and_effects() {
        let rig = Rig::start();
        rig.publish(&standup());
        rig.invoke(ADD_NOTE, json!({ "text": NOTE }));

        let runs = rig.get(&format!("/api/apps/{APP}/runs"));
        let listed = &runs["runs"][0];
        let one = rig.get(&format!(
            "/api/apps/{APP}/runs/{}",
            listed["run"].as_str().unwrap()
        ));

        assert_eq!(listed["tool"], ADD_NOTE);
        assert_eq!(listed["status"], "completed");
        assert!(listed["outcome"]["logs"].is_array(), "{listed}");
        assert!(listed["effects"].is_array(), "{listed}");
        assert_eq!(runs["next"], Value::Null);
        assert_eq!(&one, listed);
    }

    #[test_case(NOT_A_RUN ; "not_a_run_id")]
    #[test_case("aprun_01j2jxsb4pex5vsjsg42ctg1c0" ; "another_apps_or_none")]
    fn a_run_the_app_lacks_is_not_found(run: &str) {
        let rig = Rig::start();
        rig.publish(&standup());

        let reply = rig.send(Method::GET, &format!("/api/apps/{APP}/runs/{run}"), None);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, NO_RUN);
    }

    #[test]
    fn runs_page_from_the_newest_back() {
        let rig = Rig::start();
        rig.publish(&standup());
        rig.invoke(NOTES, json!({}));
        rig.invoke(ADD_NOTE, json!({ "text": NOTE }));

        let first = rig.get(&format!("/api/apps/{APP}/runs?limit={PAGE_OF_ONE}"));
        let next = first["next"].as_str().unwrap();
        let second = rig.get(&format!(
            "/api/apps/{APP}/runs?limit={PAGE_OF_ONE}&before={next}"
        ));

        assert_eq!(first["runs"][0]["tool"], ADD_NOTE);
        assert_eq!(second["runs"][0]["tool"], NOTES);
    }

    #[test]
    fn a_triggers_occurrences_page_from_the_latest_back() {
        let rig = Rig::start();
        rig.publish(&with_triggers());
        for (at, key) in OCCURRENCE_KEYS.iter().enumerate() {
            deliver(&rig, key, u64::try_from(at).unwrap() + 1);
        }
        let path = format!("/api/apps/{APP}/triggers/{PUSHED}/occurrences");

        let first = rig.get(&format!("{path}?limit={PAGE_OF_ONE}"));
        let next = first["next"].as_str().unwrap();
        let second = rig.get(&format!("{path}?limit={PAGE_OF_ONE}&before={next}"));
        let other = rig.send(
            Method::GET,
            &format!("/api/apps/{APP}/triggers/{MISSING}/occurrences"),
            None,
        );

        assert_eq!(first["occurrences"][0]["key"], OCCURRENCE_KEYS[1]);
        assert_eq!(first["occurrences"][0]["status"], "pending");
        assert_eq!(second["occurrences"][0]["key"], OCCURRENCE_KEYS[0]);
        assert_eq!(other.status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn the_detail_names_revisions_state_and_connections() {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let second = rig.publish(&wider());
        rig.invoke(ADD_NOTE, json!({ "text": NOTE }));

        let detail = rig.get(&format!("/api/apps/{APP}"));

        assert_eq!(detail["revision"], second);
        assert_eq!(
            detail["revisions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|revision| (revision["revision"].clone(), revision["active"].clone()))
                .collect::<Vec<_>>(),
            [(json!(second), json!(true)), (json!(first), json!(false))]
        );
        assert!(detail["activated_at"].is_u64());
        assert!(detail["state"]["bytes"].as_u64().unwrap() > 0, "{detail}");
        assert!(detail["state"]["limit"].as_u64().unwrap() > 0);
        assert_eq!(detail["last_run"]["tool"], ADD_NOTE);
    }

    #[test]
    fn a_binding_whose_connection_is_gone_needs_a_connection() {
        let rig = Rig::start();
        let triage = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(TRIAGE)).unwrap();
        rig.apps()
            .publish(
                &triage,
                None,
                &[AppBinding {
                    role: TRACKER.to_owned(),
                    service: JIRA.to_owned(),
                    connection: CONNECTION_ID.to_owned(),
                    label: CONNECTION_LABEL.to_owned(),
                    identity: String::new(),
                    methods: vec![POST.to_owned()],
                    revision: String::new(),
                    granted_at: 0,
                }],
            )
            .unwrap();

        let detail = rig.get(&format!("/api/apps/{TRIAGE_APP}"));

        assert_eq!(detail["health"], "needs_setup", "{detail}");
        assert_eq!(detail["reasons"][0]["kind"], "connection_gone");
        assert_eq!(detail["bindings"][0]["connection"], CONNECTION_ID);
        assert_eq!(detail["bindings"][0]["status"], "missing");
    }

    #[test]
    fn a_rollback_that_reaches_more_asks_and_runs_with_the_approval_shown() {
        let rig = Rig::start();
        let wide = rig.publish(&wider());
        let narrow = rig.publish(&standup());

        let asked = rig.rollback(&wide, &narrow, None);
        let asked_body = body(&asked);
        let wrong = rig.rollback(&wide, &narrow, Some(&json!(STALE_REVISION)));
        let rolled = rig.rollback(&wide, &narrow, Some(&asked_body["approval"]));

        assert_eq!(asked.status, StatusCode::CONFLICT);
        assert_eq!(asked_body["reason"], CONFIRM);
        assert_eq!(asked_body["revision"], wide);
        assert_eq!(asked_body["active"], narrow);
        assert!(
            asked_body["context"]
                .as_str()
                .unwrap()
                .contains(WIDER_ORIGIN),
            "{asked_body}"
        );
        assert_eq!(body(&wrong)["reason"], CONFIRM);
        assert_eq!(rolled.status, StatusCode::OK, "{}", rolled.body);
        assert_eq!(
            body(&rolled),
            json!({ "revision": wide, "previous": narrow })
        );
        assert_eq!(rig.listed()["revision"], wide);
    }

    #[test]
    fn a_rollback_that_reaches_no_more_runs_at_once() {
        let rig = Rig::start();
        let narrow = rig.publish(&standup());
        let wide = rig.publish(&wider());

        let rolled = rig.rollback(&narrow, &wide, None);

        assert_eq!(rolled.status, StatusCode::OK, "{}", rolled.body);
        assert_eq!(rig.listed()["revision"], narrow);
    }

    #[test_case(STALE_REVISION, StatusCode::CONFLICT, Some(REVISION_CHANGED), "" ; "after_the_active_revision_moved")]
    #[test_case("active", StatusCode::BAD_REQUEST, None, ALREADY_ACTIVE ; "to_the_active_revision")]
    #[test_case("unknown", StatusCode::NOT_FOUND, None, NO_REVISION ; "to_a_revision_outside_the_history")]
    fn a_rollback_that_cannot_run_says_why(
        case: &str,
        status: StatusCode,
        reason: Option<&str>,
        told: &str,
    ) {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let active = rig.publish(&wider());
        let (revision, expected) = match case {
            STALE_REVISION => (first.as_str(), STALE_REVISION),
            "active" => (active.as_str(), active.as_str()),
            _ => (STALE_REVISION, active.as_str()),
        };

        let reply = rig.rollback(revision, expected, None);

        assert_eq!(reply.status, status, "{}", reply.body);
        match reason {
            Some(reason) => {
                assert_eq!(body(&reply)["reason"], reason);
                assert_eq!(body(&reply)["revision"], active);
            }
            None => assert_eq!(reply.body, told),
        }
    }

    #[test]
    fn a_permission_rule_refuses_a_rollback() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(
                "apps::page::tests::a_permission_rule_refuses_a_rollback",
                &[],
            );
        }
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let active = rig.publish(&wider());
        fs::write(
            global_config_dir().unwrap().join(PERMISSIONS_FILE),
            format!("{RULES_VERSION}[code]\ndeny = [\"{APP}\"]\n"),
        )
        .unwrap();

        let reply = rig.rollback(&first, &active, None);

        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
        assert_eq!(body(&reply)["reason"], DENIED);
        assert_eq!(rig.listed()["revision"], active);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn an_uninstall_needs_the_active_revision() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let path = format!("/api/apps/{APP}");

        let stale = rig.send(
            Method::DELETE,
            &format!("{path}?revision={STALE_REVISION}"),
            None,
        );
        let removed = rig.send(Method::DELETE, &format!("{path}?revision={revision}"), None);
        let gone = rig.send(Method::GET, &path, None);

        assert_eq!(stale.status, StatusCode::CONFLICT);
        assert_eq!(body(&stale)["reason"], REVISION_CHANGED);
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
        assert_eq!(gone.status, StatusCode::NOT_FOUND);
        assert_eq!(gone.body, NO_APP);
        assert_eq!(rig.get(super::super::APPS_PATH)["apps"], json!([]));
    }

    #[test]
    fn a_revisions_source_lists_every_file_in_path_order() {
        let rig = Rig::start();
        let bundle = standup();
        let first = rig.publish(&bundle);
        rig.publish(&wider());

        let source = rig.get(&format!("/api/apps/{APP}/revisions/{first}/source"));

        assert_eq!(source["revision"], first);
        let files = source["files"].as_array().unwrap();
        assert_eq!(
            files
                .iter()
                .map(|file| file["path"].clone())
                .collect::<Vec<_>>(),
            bundle
                .files()
                .iter()
                .map(|(path, _)| json!(path))
                .collect::<Vec<_>>()
        );
        let app = files
            .iter()
            .find(|file| file["path"] == APP_SOURCE)
            .unwrap();
        assert_eq!(app["text"], bundle.source().unwrap());
        assert_eq!(app["omitted"], Value::Null);
        assert_eq!(app["bytes"], bundle.source().unwrap().len());
    }

    #[test]
    fn two_revisions_files_share_an_id_exactly_when_their_content_is_the_same() {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let second = rig.publish(&wider());
        let files = |revision: &str| {
            rig.get(&format!("/api/apps/{APP}/revisions/{revision}/source"))["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|file| {
                    (
                        file["path"].as_str().unwrap().to_owned(),
                        file["id"].clone(),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };

        let (before, after) = (files(&first), files(&second));

        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>()
        );
        for (path, id) in &before {
            assert_eq!(*id == after[path], path != APP_SOURCE, "{path}");
        }
    }

    #[test_case(LOGO_BYTES.to_vec(), Omitted::Binary ; "bytes_that_are_not_utf8")]
    #[test_case(b"a\0b".to_vec(), Omitted::Binary ; "text_holding_a_nul")]
    fn a_file_read_as_binary_comes_without_text(content: Vec<u8>, why: Omitted) {
        let mut budget = MAX_SOURCE_BYTES;

        let text = source_text(content.len() as u64, &mut budget, || {
            Ok::<_, Infallible>(content.clone())
        });

        assert_eq!(text, Ok(Err(why)));
        assert_eq!(budget, MAX_SOURCE_BYTES);
    }

    #[test_case(MAX_SOURCE_FILE_BYTES + 1, MAX_SOURCE_BYTES, Omitted::TooLarge ; "a_file_over_the_file_cap")]
    #[test_case(MAX_SOURCE_FILE_BYTES, MAX_SOURCE_FILE_BYTES - 1, Omitted::OverBudget ; "a_file_past_what_the_answer_has_left")]
    fn a_file_that_does_not_fit_is_never_read(bytes: usize, left: usize, why: Omitted) {
        let mut budget = left;

        let text = source_text(
            bytes as u64,
            &mut budget,
            || -> Result<Vec<u8>, Infallible> { panic!("{UNREAD}") },
        );

        assert_eq!(text, Ok(Err(why)));
        assert_eq!(budget, left);
    }

    #[test]
    fn a_smaller_file_after_one_past_the_budget_still_fits() {
        let large = "a".repeat(MAX_SOURCE_FILE_BYTES);
        let small = "b";
        let mut budget = MAX_SOURCE_FILE_BYTES + small.len();
        let mut next = |text: &str| {
            source_text(text.len() as u64, &mut budget, || {
                Ok::<_, Infallible>(text.as_bytes().to_vec())
            })
        };

        let taken = [next(&large), next(&large), next(small)];

        assert_eq!(
            taken,
            [
                Ok(Ok(large.clone())),
                Ok(Err(Omitted::OverBudget)),
                Ok(Ok(small.to_owned()))
            ]
        );
        assert_eq!(budget, 0);
    }

    #[test_case(APP, Some(STALE_REVISION), NO_REVISION ; "a_revision_outside_the_history")]
    #[test_case(APP, None, NO_REVISION ; "a_revision_of_another_app")]
    #[test_case(MISSING, Some(STALE_REVISION), NO_APP ; "an_unknown_app")]
    fn source_of_what_does_not_exist_is_not_found(app: &str, revision: Option<&str>, told: &str) {
        let rig = Rig::start();
        rig.publish(&standup());
        let renamed = rewritten(|source| {
            source.replacen(
                &format!("name: {APP:?}"),
                &format!("name: {TRIAGE_APP:?}"),
                1,
            )
        });
        let other = rig.apps().publish(&renamed, None, &[]).unwrap().digest;
        let revision = revision.unwrap_or(&other);

        let reply = rig.send(
            Method::GET,
            &format!("/api/apps/{app}/revisions/{revision}/source"),
            None,
        );

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, told);
    }

    #[test]
    fn a_hub_is_refused_a_revisions_source_by_the_page_routes() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let request = Request::builder()
            .uri(format!("/api/apps/{APP}/revisions/{revision}/source"))
            .extension(Principal::Hub(HubCaller {
                hub: HUB.to_owned(),
                on_behalf_of: None,
            }))
            .body(Body::empty())
            .unwrap();
        let router = super::routes().with_state(rig.server.server.state());

        let reply = rig
            .server
            .block_on(TowerToHyperService::new(router).call(request))
            .unwrap();

        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    }

    /// Begins a run of the app as the session `caller` would, started `started_at`.
    fn begin_run(rig: &Rig, caller: Option<&str>, started_at: u64) -> String {
        let database = SessionDatabase::open_state(&rig.server.state_dir).unwrap();
        let installation = database.app_installation(APP).unwrap().unwrap().id;
        let run = database
            .begin_app_run(RunStart {
                installation,
                revision: STALE_REVISION,
                tool: NOTES,
                principal: RunPrincipal::Session,
                principal_id: caller,
                input_digest: None,
            })
            .unwrap();
        rusqlite::Connection::open(rig.server.state_dir.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .execute(
                "UPDATE app_runs SET started_at = ?2 WHERE id = ?1",
                rusqlite::params![
                    run.as_bytes().as_slice(),
                    i64::try_from(started_at).unwrap()
                ],
            )
            .unwrap();
        run.to_string()
    }

    fn dismiss(rig: &Rig, run: &str) -> Reply {
        rig.send(
            Method::POST,
            &format!("/api/apps/{APP}/runs/{run}/dismiss"),
            None,
        )
    }

    #[test]
    fn a_run_left_started_past_its_limit_is_unknown_until_dismissed() {
        let rig = Rig::start();
        rig.publish(&standup());
        let run = begin_run(&rig, None, LONG_AGO);
        let stalled = rig.listed();

        let dismissed = dismiss(&rig, &run);
        let again = dismiss(&rig, &run);

        assert_eq!(stalled["health"], "unknown", "{stalled}");
        assert_eq!(stalled["reasons"][0]["kind"], "run_stalled");
        assert_eq!(stalled["running"], Value::Null, "{stalled}");
        assert_eq!(
            dismissed.status,
            StatusCode::NO_CONTENT,
            "{}",
            dismissed.body
        );
        let listed = rig.listed();
        assert_eq!(listed["health"], "ok", "{listed}");
        assert_eq!(listed["last_run"]["status"], "failed");
        let record = rig.get(&format!("/api/apps/{APP}/runs/{run}"));
        assert_eq!(record["outcome"]["error"]["kind"], "unknown_outcome");
        assert_eq!(
            (again.status, again.body.as_str()),
            (StatusCode::CONFLICT, RUN_FINISHED)
        );
    }

    #[test]
    fn a_run_within_its_limit_is_running_and_not_dismissed() {
        let rig = Rig::start();
        rig.publish(&standup());
        let run = begin_run(&rig, None, now_ms());

        let refused = dismiss(&rig, &run);

        assert_eq!(
            (refused.status, refused.body.as_str()),
            (StatusCode::CONFLICT, RUN_NOT_STALLED)
        );
        let listed = rig.listed();
        assert_eq!(listed["running"]["run"], run.as_str(), "{listed}");
        assert!(listed["changes_at"].is_u64(), "{listed}");
    }

    #[test]
    fn the_sessions_that_used_an_app_list_by_their_newest_use() {
        let rig = Rig::start();
        rig.publish(&standup());
        begin_run(&rig, Some(CALLER), LONG_AGO);
        begin_run(&rig, None, LONG_AGO);
        rig.apps()
            .record_session_use(APP, PUBLISHER, SourceUse::Publish)
            .unwrap();

        let users = rig.get(&format!("/api/apps/{APP}/sessions"));
        let missing = rig.send(Method::GET, &format!("/api/apps/{MISSING}/sessions"), None);

        let used: Vec<(&str, &str)> = users
            .as_array()
            .unwrap()
            .iter()
            .map(|user| {
                (
                    user["session_id"].as_str().unwrap(),
                    user["via"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(used, [(PUBLISHER, "publish"), (CALLER, "run")], "{users}");
        assert_eq!(users[1]["last_used_ms"], LONG_AGO);
        assert_eq!(
            (missing.status, missing.body.as_str()),
            (StatusCode::NOT_FOUND, NO_APP)
        );
    }

    /// A hub is refused before a route reads its path, query or body, so a malformed request
    /// tells it nothing either.
    #[test_case(Method::GET, "/api/apps/standup" ; "detail")]
    #[test_case(Method::DELETE, "/api/apps/standup?revision" ; "uninstall_without_a_revision")]
    #[test_case(Method::GET, "/api/apps/standup/runs?limit=many" ; "runs_with_a_bad_limit")]
    #[test_case(Method::GET, "/api/apps/standup/runs/not-a-run" ; "a_run")]
    #[test_case(Method::POST, "/api/apps/standup/runs/not-a-run/dismiss" ; "dismiss")]
    #[test_case(Method::GET, "/api/apps/standup/triggers/daily/occurrences?before=x" ; "occurrences_with_a_bad_cursor")]
    #[test_case(Method::POST, "/api/apps/standup/triggers/daily/pause" ; "pause_one")]
    #[test_case(Method::POST, "/api/apps/standup/triggers/daily/resume" ; "resume_one")]
    #[test_case(Method::POST, "/api/apps/standup/triggers/pause" ; "pause_all")]
    #[test_case(Method::POST, "/api/apps/standup/triggers/resume" ; "resume_all")]
    #[test_case(Method::POST, "/api/apps/standup/rollback" ; "rollback_without_a_body")]
    #[test_case(Method::GET, "/api/apps/standup/revisions/not-a-digest/source" ; "source_of_an_unknown_revision")]
    #[test_case(Method::GET, "/api/apps/standup/sessions" ; "sessions")]
    fn a_hub_is_refused_before_the_request_is_read(method: Method, path: &str) {
        let router = super::browsers_only(page_stand_ins());
        let request = Request::builder()
            .method(method)
            .uri(path)
            .extension(Principal::Hub(HubCaller {
                hub: HUB.to_owned(),
                on_behalf_of: None,
            }))
            .body(Body::empty())
            .unwrap();

        let reply = future::block_on(TowerToHyperService::new(router).call(request)).unwrap();

        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    }

    /// Every page route, each reading what its handler reads and answering only once it did.
    fn page_stand_ins() -> Router {
        let read =
            |_: Captured<Vec<String>>, _: Query<Value>, _: Json<Value>| async { StatusCode::OK };
        [
            super::APP_PATH,
            super::RUNS_PATH,
            super::RUN_PATH,
            super::DISMISS_PATH,
            super::OCCURRENCES_PATH,
            super::PAUSE_PATH,
            super::RESUME_PATH,
            super::PAUSE_ALL_PATH,
            super::RESUME_ALL_PATH,
            super::ROLLBACK_PATH,
            super::SOURCE_PATH,
            super::SESSIONS_PATH,
        ]
        .into_iter()
        .fold(Router::new(), |router, path| router.route(path, any(read)))
    }

    enum Defined {
        Not,
        As(&'static str, bool),
    }

    #[test_case(Defined::As(GRANTED, true), true => BindingStatus::Connected ; "as_granted")]
    #[test_case(Defined::As(GRANTED, false), true => BindingStatus::Disabled ; "disabled")]
    #[test_case(Defined::As(REDEFINED, true), true => BindingStatus::Changed ; "redefined")]
    #[test_case(Defined::Not, true => BindingStatus::Missing ; "removed")]
    #[test_case(Defined::Not, false => BindingStatus::Unknown ; "in_a_config_that_did_not_read")]
    fn an_mcp_bindings_row_says_what_the_health_read_of_its_server(
        defined: Defined,
        complete: bool,
    ) -> BindingStatus {
        let servers = match defined {
            Defined::Not => Vec::new(),
            Defined::As(authority, enabled) => vec![McpServerState {
                name: MCP_SERVER.to_owned(),
                authority: authority.to_owned(),
                enabled,
                observed: None,
            }],
        };
        let binding = AppBinding {
            role: MCP_SERVER.to_owned(),
            service: MCP_SERVICE.to_owned(),
            connection: MCP_SERVER.to_owned(),
            label: MCP_SERVER.to_owned(),
            identity: GRANTED.to_owned(),
            methods: Vec::new(),
            revision: String::new(),
            granted_at: 0,
        };

        mcp_binding_status(&binding, &McpServers { servers, complete })
    }
}
