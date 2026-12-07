//! The apps page: how each installed app is doing, its runs, its triggers' occurrences and its
//! revisions, and what the user changes from it: pausing and resuming triggers, rolling back to
//! an earlier revision, and uninstalling.
//!
//! A rollback that reaches anything the active revision could not asks first, through a 409 the
//! page answers by sending the rollback again with the `approval` it was shown, as a call of a
//! tool that writes does. A deny of the user's global permission rules for `apps.rollback`
//! refuses it. A run's outcome and effects are read as the run recorded them, with every secret
//! the run resolved already hidden.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_agent::apps::connections;
use caudra_agent::code::apps::{RollbackPlan, plan_rollback, web_rollback_refusal};
use caudra_agent::code::names::is_reserved;
use caudra_apps::bindings::{Available, SESSION_SERVICE};
use caudra_apps::health::{Assessment, Context, assess};
use caudra_apps::invoke::holds;
use caudra_apps::store::StoreError;
use caudra_apps::triggers::definition;
use caudra_apps::{Apps, Installed, InvokeError, MAX_RUNS_PAGE, TriggerKind, trigger_views};
use caudra_config::load_global_permissions;
use caudra_storage::apps::{
    AppActivity, AppBinding, OccurrenceKind, OccurrenceRecord, OccurrenceStatus,
    Principal as RunPrincipal, RunRecord, RunStatus,
};
use caudra_storage::id::AppRunId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AppFrames, Conflict, ConnectionView, NO_APP, NOT_A_BROWSER, ToolView, blocking, failed, frames,
};
use crate::app_triggers::now_ms;
use crate::auth::Principal;
use crate::routes::AppState;

const APP_PATH: &str = "/api/apps/{name}";
const RUNS_PATH: &str = "/api/apps/{name}/runs";
const RUN_PATH: &str = "/api/apps/{name}/runs/{run}";
const OCCURRENCES_PATH: &str = "/api/apps/{name}/triggers/{trigger}/occurrences";
const PAUSE_PATH: &str = "/api/apps/{name}/triggers/{trigger}/pause";
const RESUME_PATH: &str = "/api/apps/{name}/triggers/{trigger}/resume";
const PAUSE_ALL_PATH: &str = "/api/apps/{name}/triggers/pause";
const RESUME_ALL_PATH: &str = "/api/apps/{name}/triggers/resume";
const ROLLBACK_PATH: &str = "/api/apps/{name}/rollback";
/// How many runs or occurrences a page holds when the request names no `limit`.
const DEFAULT_PAGE: usize = 50;
pub(crate) const NO_RUN: &str = "The app has no run with this id.\n";
pub(crate) const NO_TRIGGER: &str = "The app's active revision has no trigger with this name.\n";
pub(crate) const NO_REVISION: &str = "The app's history has no revision with this digest.\n";
pub(crate) const ALREADY_ACTIVE: &str = "This revision is the active one already.\n";

/// The routes behind `/api`'s credential.
pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(APP_PATH, get(detail).delete(uninstall))
        .route(RUNS_PATH, get(runs))
        .route(RUN_PATH, get(run))
        .route(OCCURRENCES_PATH, get(occurrences))
        .route(PAUSE_PATH, post(pause_one))
        .route(RESUME_PATH, post(resume_one))
        .route(PAUSE_ALL_PATH, post(pause_all))
        .route(RESUME_ALL_PATH, post(resume_all))
        .route(ROLLBACK_PATH, post(rollback))
}

/// What `GET /api/apps` adds to each app: how it is doing, its newest runs, when a trigger
/// next fires and how many are paused.
#[derive(Serialize)]
pub(super) struct Summary {
    #[serde(flatten)]
    assessment: Assessment,
    /// The newest run that finished.
    last_run: Option<RunSummary>,
    /// The newest run still started.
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
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum BindingStatus {
    Connected,
    /// The connection is no longer saved.
    Missing,
    /// The binding was granted for another revision, whose roles differ from the active one's.
    Outdated,
    /// The saved connections could not be read.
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
    before: Option<i64>,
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
    next: Option<i64>,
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

/// The app summary `GET /api/apps` lists `app` with.
pub(super) fn summary(
    app: &Installed,
    activity: &AppActivity,
    available: Option<&[Available]>,
    apps: &Apps,
    now: u64,
) -> Summary {
    let assessment = assess(
        &app.meta,
        &app.revision,
        activity,
        &Context {
            available,
            now_ms: now,
            stalled_after: apps.stalled_after(),
        },
    );
    let next_fire = trigger_views(&app.meta, now)
        .into_iter()
        .filter(|trigger| !activity.paused.contains_key(&trigger.name))
        .filter_map(|trigger| trigger.next)
        .min();
    Summary {
        assessment,
        last_run: activity.finished.as_ref().map(RunSummary::from),
        running: activity.open.as_ref().map(RunSummary::from),
        next_fire,
        paused_triggers: app
            .meta
            .triggers
            .iter()
            .filter(|trigger| activity.paused.contains_key(&trigger.name))
            .count(),
    }
}

/// The saved connections, or `None` with the reason logged when they do not read.
pub(super) fn saved_connections(frames: &AppFrames) -> Option<Vec<Available>> {
    connections(&frames.state_dir)
        .available()
        .inspect_err(|error| tracing::warn!(%error, "the apps page did not read the connections"))
        .ok()
}

/// The apps page's service for a browser or the command line, or the refusal to answer with.
fn page(state: &AppState, principal: &Principal) -> Result<Arc<AppFrames>, Box<Response>> {
    if matches!(principal, Principal::Hub(_)) {
        return Err(Box::new(
            (StatusCode::FORBIDDEN, NOT_A_BROWSER).into_response(),
        ));
    }
    frames(state).cloned()
}

/// Runs `work` off the runtime with the page's service, answering the refusal when there is
/// none.
async fn with_page(
    state: &AppState,
    principal: &Principal,
    work: impl FnOnce(&AppFrames, &Apps) -> Response + Send + 'static,
) -> Response {
    let frames = match page(state, principal) {
        Ok(frames) => frames,
        Err(refusal) => return *refusal,
    };
    let apps = match frames.apps() {
        Ok(apps) => apps,
        Err(refusal) => return *refusal,
    };
    blocking(move || work(&frames, &apps)).await
}

/// `GET /api/apps/{name}`: the app's health, triggers, revisions, connections and state.
async fn detail(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
) -> Response {
    with_page(&state, &principal, move |frames, apps| {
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
    let available = saved_connections(frames);
    let installed = Installed {
        revision: active.revision.clone(),
        meta: Arc::clone(&meta),
    };
    let Summary {
        assessment,
        last_run,
        running,
        ..
    } = summary(&installed, &activity, available.as_deref(), apps, now);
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
            status: binding_status(&binding, &installed, available.as_deref()),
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

fn binding_status(
    binding: &AppBinding,
    app: &Installed,
    available: Option<&[Available]>,
) -> BindingStatus {
    if !holds(binding, &app.revision, &app.meta) {
        return BindingStatus::Outdated;
    }
    if binding.service == SESSION_SERVICE {
        return BindingStatus::Connected;
    }
    match available {
        None => BindingStatus::Unknown,
        Some(saved) if saved.iter().any(|saved| saved.id == binding.connection) => {
            BindingStatus::Connected
        }
        Some(_) => BindingStatus::Missing,
    }
}

/// `GET /api/apps/{name}/runs?before=&limit=`: the app's runs, newest first.
async fn runs(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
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
    with_page(&state, &principal, move |_, apps| {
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

/// `GET /api/apps/{name}/runs/{run}`: one run with its outcome and effects.
async fn run(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path((name, run)): Path<(String, String)>,
) -> Response {
    let Ok(run) = run.parse::<AppRunId>() else {
        return (StatusCode::NOT_FOUND, NO_RUN).into_response();
    };
    with_page(&state, &principal, move |_, apps| {
        answered(apps.run_record(&name, run).map(|record| match record {
            Some(record) => Json(RunView::from(record)).into_response(),
            None => (StatusCode::NOT_FOUND, NO_RUN).into_response(),
        }))
    })
    .await
}

/// `GET /api/apps/{name}/triggers/{trigger}/occurrences?before=&limit=`: the trigger's
/// occurrences, the latest first.
async fn occurrences(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path((name, trigger)): Path<(String, String)>,
    query: Result<Query<OccurrencesPage>, QueryRejection>,
) -> Response {
    let Query(page) = match query {
        Ok(query) => query,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let limit = page_limit(page.limit);
    with_page(&state, &principal, move |_, apps| {
        let listed = apps.active(&name).and_then(|active| {
            let active = active.ok_or_else(|| InvokeError::NotInstalled(name.clone()))?;
            if active.meta.trigger(&trigger).is_none() {
                return Ok(None);
            }
            apps.occurrences(&name, &trigger, page.before, limit)
                .map(Some)
        });
        answered(listed.map(|listed| match listed {
            None => (StatusCode::NOT_FOUND, NO_TRIGGER).into_response(),
            Some(occurrences) => {
                let next = (occurrences.len() == limit)
                    .then(|| occurrences.last().map(|occurrence| occurrence.id))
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
    Extension(principal): Extension<Principal>,
    Path((name, trigger)): Path<(String, String)>,
) -> Response {
    paused(&state, &principal, name, Some(trigger), true).await
}

/// `POST /api/apps/{name}/triggers/{trigger}/resume`.
async fn resume_one(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path((name, trigger)): Path<(String, String)>,
) -> Response {
    paused(&state, &principal, name, Some(trigger), false).await
}

/// `POST /api/apps/{name}/triggers/pause`: pauses every trigger of the active revision.
async fn pause_all(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
) -> Response {
    paused(&state, &principal, name, None, true).await
}

/// `POST /api/apps/{name}/triggers/resume`: resumes every trigger of the active revision.
async fn resume_all(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
) -> Response {
    paused(&state, &principal, name, None, false).await
}

/// Pauses or resumes `trigger`, or every trigger, answering how many changed.
async fn paused(
    state: &AppState,
    principal: &Principal,
    name: String,
    trigger: Option<String>,
    pause: bool,
) -> Response {
    with_page(state, principal, move |_, apps| {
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
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
    body: Result<Json<RollbackRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match body {
        Ok(body) => body,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    with_page(&state, &principal, move |frames, apps| {
        answered(rolled_back(frames, apps, &name, request))
    })
    .await
}

fn rolled_back(
    frames: &AppFrames,
    apps: &Apps,
    name: &str,
    request: RollbackRequest,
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
    let reachable = connections(&frames.state_dir);
    let plan = match plan_rollback(apps, Some(reachable.as_ref()), name, &request.revision) {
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
    match apps.rollback(name, &plan.target.digest, &plan.active, &plan.bindings) {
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
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
    query: Result<Query<UninstallRequest>, QueryRejection>,
) -> Response {
    let Query(request) = match query {
        Ok(query) => query,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    with_page(&state, &principal, move |frames, apps| {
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
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use caudra_agent::apps::host::{AgentAppHost, SecretSources};
    use caudra_agent::cancel::CancelToken;
    use caudra_apps::bundle::APP_SOURCE;
    use caudra_apps::triggers::PAUSED;
    use caudra_apps::{Apps, Bundle, Caller};
    use caudra_config::global_config_dir;
    use caudra_storage::apps::{
        AppBinding, Budget, NewOccurrence, OccurrenceKind, OccurrenceStatus,
        Principal as RunPrincipal,
    };
    use caudra_storage::sessions::SessionDatabase;
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{ALREADY_ACTIVE, NO_APP, NO_REVISION, NO_RUN, NO_TRIGGER};
    use crate::Access;
    use crate::apps::shared;
    use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config};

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

    struct Rig {
        server: TestServer,
        token: String,
    }

    impl Rig {
        fn start() -> Self {
            let server = TestServer::start_with_access(Access {
                apps: true,
                ..Access::default()
            });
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
            let host = AgentAppHost::new(SecretSources::default(), None, CancelToken::none());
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
    fn a_paused_trigger_shows_paused_until_it_resumes() {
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
        assert_eq!(listed["health"], "paused", "{listed}");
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
        assert_eq!(rig.listed()["paused_triggers"], 2);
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
        let next = first["next"].as_i64().unwrap();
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

        assert_eq!(detail["health"], "needs_connection", "{detail}");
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
}
