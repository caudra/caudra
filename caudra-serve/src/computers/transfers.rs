//! Hub-owned transfers. Before the durable handoff we undo the target first; after
//! it we only roll forward. No timeout or missing link is evidence of a stopped VM.

mod calls;
mod fleet;
mod plan;
pub(crate) mod settle;
pub(crate) mod sync;

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::ops::Not;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use caudra_agent::tools::native::computer::wire::TransferMode as Mode;
use caudra_computer::registry::TRANSFER_PROTOCOL;
use caudra_computer::registry::transfer::{
    ExportClaim, ExportManifest, ExportTicket, ImportTicket, Inventory,
};
use caudra_config::limits;
use caudra_storage::atomic_write;
use caudra_storage::id::ComputerId;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::ItemKind;
use http::header::CONTENT_TYPE;
use http::{Method, Request as HttpRequest, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, Notify, watch};
use tokio::task::spawn_blocking;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

pub(super) use self::calls::request;
use self::plan::{Choice, MirrorPlan, Plan, Planned};
#[cfg(test)]
pub(crate) use self::plan::{detached_there, independent_there};
use self::settle::{Settlement, Settlements};
use super::relay::Relay;
use super::transfer::{EXPORTS, IMPORTS, SETTLE, STOP};
use crate::access::{Action, Requester, Resource};
use crate::auth::{self, Principal};
use crate::devices::DeviceId;
use crate::link::Selection;
use crate::node::{Caller, Node};
use crate::routes::{AppState, reach};

pub(crate) const PATH: &str = "/api/computers/_transfers";
pub(crate) const PLAN: &str = "/api/computers/_transfers/plan";
pub(crate) const MIRRORS: &str = "/api/computers/_mirrors";
pub(crate) const UPDATES: &str = "/api/computers/_updates";
pub(crate) const HUB_ONLY: &str = "Run transfers on the hub, not through another linked machine.";
const JOB: &str = "/api/computers/_transfers/{job}";
const ITEM: &str = "/api/computers/_transfers/{job}/items/{index}";
pub(crate) const SETTLEMENT: &str = "/api/computers/_transfers/settlements/{job}/{index}";
const JOURNAL: &str = "computer-transfer.json";
const JOURNAL_VERSION: u32 = 2;
const JSON: &str = "application/json";
const FAILED: &str = "transfer failed";
const MAX_REPLY: usize = 2 * 1024 * 1024;
const MAX_WAIT: u64 = 30;
const RETRY: Duration = Duration::from_secs(3);
const BUSY: &str = "a transfer is running already; wait for it to finish or cancel it";
const CHANGED: &str = "the transfer plan changed; review it again";
const UNKNOWN: &str = "this transfer is no longer listed";
const NO_ITEM: &str = "this transfer has no such item";
const INTERRUPTED: &str = "the hub restarted during the transfer";
const CANCELLED: &str = "transfer cancelled";
const ONLY_PERSON: &str = "only a person can transfer computers";
const UNREADABLE: &str = "this version of Caudra cannot read the transfer journal";
const UNREACHABLE: &str = "cannot reach computers on";
const NOT_ALLOWED: &str = "does not let this hub manage its computers";
#[cfg(test)]
pub(crate) const REFUSED_SETTLE: &str = "the test refused to settle";

#[derive(Default)]
pub(crate) struct Transfers {
    stream: Mutex<()>,
    /// Held while a job is admitted or a finished job's journal is rewritten.
    admit: Mutex<()>,
    current: watch::Sender<Option<Job>>,
    settlements: Settlements,
    /// The mirror results the sync worker last saw.
    mirrors: watch::Sender<Value>,
    wake_sync: Notify,
    blocked: OnceLock<String>,
    #[cfg(test)]
    pub(crate) pause_send: OnceLock<Arc<Notify>>,
    #[cfg(test)]
    pub(crate) interrupt: OnceLock<(bool, Notify)>,
    #[cfg(test)]
    pub(crate) refuse_settle: AtomicBool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    job: ComputerId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    to: String,
    mode: Mode,
    items: Vec<Item>,
    done: bool,
    recovering: Option<String>,
    /// Rises with every change a reader can see, so `?since=` wakes on progress.
    seq: u64,
    #[serde(skip)]
    cancel: CancellationToken,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    node: String,
    id: ComputerId,
    name: String,
    proposed_name: String,
    /// A template mirror that computers later in the job need first.
    dependency: bool,
    /// The item is a template and not a computer.
    #[serde(default, skip_serializing_if = "Not::not")]
    template: bool,
    #[serde(flatten)]
    phase: Phase,
    result: Option<Outcome>,
    #[serde(skip)]
    cancel: CancellationToken,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Phase {
    Preparing,
    Stopping,
    Capturing,
    Sending { bytes: u64, total: u64, rate: u64 },
    Verifying,
    Registering,
    Starting,
    RemovingSource,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Copied { id: ComputerId },
    Moved { id: ComputerId },
    Skipped { reason: String },
    Failed { error: String },
    Cancelled,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    version: u32,
    device: Option<DeviceId>,
    job: Job,
    pending: Option<Pending>,
}

/// The hub names both stages before it asks for them, and records each step that a node
/// may have taken before the reply arrives.
#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    index: usize,
    claim: ExportClaim,
    /// STOP may have fenced the source, which only SETTLE releases.
    stop_sent: bool,
    export: ComputerId,
    import: ComputerId,
    manifest: Option<ExportManifest>,
    imported: bool,
    /// Adopt may have registered the copy, so delivery cannot resume.
    adopting: bool,
    commit: bool,
}

#[derive(Deserialize)]
struct Start {
    #[serde(flatten)]
    choice: Choice,
    plan: Plan,
    #[serde(default)]
    names: BTreeMap<ComputerId, String>,
}

#[derive(Deserialize)]
struct Wait {
    #[serde(default)]
    wait: u64,
    since: Option<u64>,
}

struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

impl From<limits::Refusal> for Refusal {
    fn from(refusal: limits::Refusal) -> Self {
        Self(StatusCode::FORBIDDEN, refusal.to_string())
    }
}

fn conflict(message: impl Into<String>) -> Refusal {
    Refusal(StatusCode::CONFLICT, message.into())
}

fn text(error: impl ToString) -> String {
    error.to_string()
}

async fn write(path: PathBuf, bytes: Vec<u8>) -> Result<(), String> {
    spawn_blocking(move || atomic_write(&path, &bytes))
        .await
        .map_err(text)?
        .map_err(text)
}

fn person(device: Option<DeviceId>) -> Caller {
    Caller {
        principal: Some(device.map_or(Principal::Cli, Principal::Device)),
        same_origin: true,
        session: None,
    }
}

pub(crate) fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(PLAN, post(review))
        .route(MIRRORS, post(sync::apply))
        .route(UPDATES, post(fleet::apply))
        .route(PATH, get(overview).post(start))
        .route(JOB, get(status).delete(cancel))
        .route(ITEM, delete(cancel_item))
        .route(SETTLEMENT, delete(settle::abandon))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(state),
            only_person,
        ))
}

async fn only_person(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Refusal> {
    let caller = auth::caller(&state, &request);
    if caller.session.is_some()
        || !caller.same_origin
        || !matches!(
            caller.principal,
            Some(Principal::Cli | Principal::Device(_))
        )
    {
        return Err(Refusal(StatusCode::FORBIDDEN, ONLY_PERSON.into()));
    }
    request.extensions_mut().insert(caller);
    Ok(next.run(request).await)
}

async fn review(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(choice): Json<Choice>,
) -> Result<Json<Plan>, Refusal> {
    let (plan, _) = choice.review(&state, &caller).await?;
    Ok(Json(plan))
}

async fn start(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<Start>,
) -> Result<Json<Job>, Refusal> {
    begin(state, caller, body, None).await.map(Json)
}

/// Rows follow the plan: its computers, then every mirror they or the person chose, then
/// what the plan skipped.
async fn begin(
    state: Arc<AppState>,
    caller: Caller,
    body: Start,
    by: Option<String>,
) -> Result<Job, Refusal> {
    let transfers = &state.transfers;
    if let Some(reason) = transfers.blocked.get() {
        return Err(conflict(reason));
    }
    if transfers.running() {
        return Err(conflict(BUSY));
    }
    let (mut plan, occupied) = body.choice.review(&state, &caller).await?;
    if !plan.same_as(body.plan) {
        return Err(conflict(CHANGED));
    }
    plan.rename(body.names, occupied)?;
    let cancel = CancellationToken::new();
    let row = |node: &str, id, name: &str, proposed_name: &str, dependency| Item {
        node: node.into(),
        id,
        name: name.into(),
        proposed_name: proposed_name.into(),
        dependency,
        template: false,
        phase: Phase::Preparing,
        result: None,
        cancel: cancel.child_token(),
    };
    let mut items: Vec<_> = plan
        .items
        .iter()
        .map(|p| {
            row(
                &p.node,
                p.source.id,
                &p.source.name,
                &p.proposed_name,
                false,
            )
        })
        .collect();
    items.extend(plan.mirrors.iter().map(|m| Item {
        template: true,
        ..row(&m.home, m.template, &m.name, &m.name, !m.explicit)
    }));
    items.extend(plan.skipped.iter().map(|skip| Item {
        result: Some(Outcome::Skipped {
            reason: skip.reason.clone(),
        }),
        ..row(&skip.node, skip.id, &skip.name, "", false)
    }));
    let job = Job {
        job: ComputerId::generate(),
        by,
        mode: plan.mode,
        to: plan.to,
        items,
        done: false,
        recovering: None,
        seq: 0,
        cancel,
    };
    let device = match caller.principal {
        Some(Principal::Device(id)) => Some(id),
        _ => None,
    };
    let journal = Journal {
        version: JOURNAL_VERSION,
        device,
        job: job.clone(),
        pending: None,
    };
    {
        let _admit = transfers.admit.lock().await;
        if transfers.running() {
            return Err(conflict(BUSY));
        }
        journal.save(&state).await.map_err(conflict)?;
        transfers.current.send_replace(Some(job.clone()));
    }
    tokio::spawn(journal.run(state, plan.items, plan.mirrors));
    Ok(job)
}

async fn overview(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(state.transfers.overview())
}

async fn status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ComputerId>,
    Query(query): Query<Wait>,
) -> Result<Json<Job>, Refusal> {
    state
        .transfers
        .wait(
            id,
            Duration::from_secs(query.wait.min(MAX_WAIT)),
            query.since,
        )
        .await
        .map(Json)
}

async fn cancel(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ComputerId>,
) -> Result<Json<Job>, Refusal> {
    let job = state.transfers.lookup(id)?;
    job.cancel.cancel();
    Ok(Json(job))
}

async fn cancel_item(
    State(state): State<Arc<AppState>>,
    Path((id, index)): Path<(ComputerId, usize)>,
) -> Result<Json<Job>, Refusal> {
    let job = state.transfers.lookup(id)?;
    job.items
        .get(index)
        .ok_or_else(|| Refusal(StatusCode::NOT_FOUND, NO_ITEM.into()))?
        .cancel
        .cancel();
    Ok(Json(job))
}

/// Shows a progress change without the job's own copy, for callbacks that cannot reach it.
fn report(current: &watch::Sender<Option<Job>>, job: ComputerId, index: usize, phase: Phase) {
    current.send_if_modified(|current| match current {
        Some(shown) if shown.job == job => {
            shown.items[index].phase = phase;
            shown.seq += 1;
            true
        }
        _ => false,
    });
}

impl Job {
    /// Cancel tokens are not journaled; a recovered job gets fresh ones.
    fn arm(&mut self) {
        for item in &mut self.items {
            item.cancel = self.cancel.child_token();
        }
    }
}

impl Transfers {
    fn running(&self) -> bool {
        self.current.borrow().as_ref().is_some_and(|job| !job.done)
    }

    fn overview(&self) -> Value {
        json!({
            "job": *self.current.borrow(),
            "settlements": self.settlements.views(),
        })
    }

    async fn wait(
        &self,
        id: ComputerId,
        within: Duration,
        since: Option<u64>,
    ) -> Result<Job, Refusal> {
        let mut watch = self.current.subscribe();
        let _ = timeout(
            within,
            watch.wait_for(|job| {
                job.as_ref().is_none_or(|job| {
                    job.job != id || since.map_or(job.done, |seen| job.seq > seen)
                })
            }),
        )
        .await;
        self.lookup(id)
    }

    fn lookup(&self, id: ComputerId) -> Result<Job, Refusal> {
        self.current
            .borrow()
            .as_ref()
            .filter(|job| job.job == id)
            .cloned()
            .ok_or_else(|| Refusal(StatusCode::NOT_FOUND, UNKNOWN.into()))
    }

    pub(crate) fn recover(&self, state: &Arc<AppState>, runtime: &Handle) {
        let recovered = self
            .settlements
            .load(state)
            .and_then(|()| Journal::read(state));
        match recovered {
            Ok(Some(mut journal)) => {
                journal.job.arm();
                self.current.send_replace(Some(journal.job.clone()));
                if !journal.job.done {
                    runtime.spawn(journal.run(Arc::clone(state), Vec::new(), Vec::new()));
                }
            }
            Ok(None) => (),
            Err(error) => {
                tracing::error!(%error, "cannot recover computer transfers");
                let _ = self.blocked.set(error);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn retry_settlements(&self) {
        self.settlements.wake();
    }
}

struct Remote<'a> {
    node: Arc<dyn Node>,
    caller: &'a Caller,
    /// What people call the machine, for messages.
    label: String,
}

impl<'a> Remote<'a> {
    async fn connect(state: &AppState, caller: &'a Caller, id: &str) -> Result<Self, String> {
        let selection = Selection::default()
            .for_http(EXPORTS, true)
            .ok_or_else(|| UNKNOWN.to_owned())?;
        let label = calls::machine_name(state, id).await;
        let node = reach(
            &state.nodes,
            id,
            &selection,
            caller.principal.as_ref().map(Requester::of),
            Resource::Routes(selection.service),
            Action::Change,
        )
        .await
        .map_err(|reply| match reply.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => format!("{label} {NOT_ALLOWED}"),
            _ => format!("{UNREACHABLE} {label}"),
        })?;
        Ok(Self {
            node,
            caller,
            label,
        })
    }

    async fn send(&self, method: Method, path: &str, data: Value) -> Result<Value, String> {
        let request = HttpRequest::builder()
            .method(method)
            .uri(path)
            .extension(self.caller.clone())
            .header(CONTENT_TYPE, JSON)
            .body(if data.is_null() {
                Body::empty()
            } else {
                Body::from(data.to_string())
            })
            .map_err(text)?;
        let reply = self.node.http(request).await;
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), MAX_REPLY).await.map_err(text)?;
        if status == StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        let value = serde_json::from_slice::<Value>(&bytes);
        if !status.is_success() {
            // An older node has no such route. A node that has it explains its refusal.
            if path == EXPORTS
                && matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                )
            {
                return Err(upgrade(&self.label));
            }
            let reason = value
                .as_ref()
                .ok()
                .and_then(|v| v["error"].as_str())
                .unwrap_or_else(|| status.canonical_reason().unwrap_or(FAILED));
            return Err(format!("On {}: {reason}", self.label));
        }
        value.map_err(text)
    }

    async fn read<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let value = self.send(Method::GET, path, Value::Null).await?;
        if value["protocol"] != TRANSFER_PROTOCOL {
            return Err(upgrade(&self.label));
        }
        serde_json::from_value(value).map_err(text)
    }

    async fn post(&self, path: &str, data: Value) -> Result<Value, String> {
        self.send(Method::POST, path, data).await
    }

    async fn delete(&self, path: &str) -> Result<(), String> {
        self.send(Method::DELETE, path, Value::Null).await.map(drop)
    }
}

fn upgrade(machine: &str) -> String {
    format!("Update Caudra on {machine} to move computers there")
}

fn total(manifest: &ExportManifest) -> Result<u64, String> {
    manifest
        .parts
        .iter()
        .try_fold(0u64, |sum, part| sum.checked_add(part.size))
        .ok_or_else(|| CHANGED.to_owned())
}

/// What the item became once both machines confirm `pending`'s end.
fn settled(pending: &Pending, cancelled: bool, error: Option<String>) -> Outcome {
    let id = pending.import;
    match (pending.commit, pending.claim.moving) {
        (true, true) => Outcome::Moved { id },
        (true, false) => Outcome::Copied { id },
        _ if cancelled => Outcome::Cancelled,
        _ => Outcome::Failed {
            error: error.unwrap_or_else(|| INTERRUPTED.into()),
        },
    }
}

/// Gives the copy the space that has the source now, and a moved one its shares too.
async fn hand_on(state: &AppState, pending: &Pending) -> Result<(), String> {
    let state_dir = state.state_dir.clone();
    let source = pending.claim.source.id.to_string();
    let copy = pending.import.to_string();
    let moved = pending.claim.moving;
    spawn_blocking(move || {
        let database = SessionDatabase::open_state(&state_dir)?;
        database
            .spaces()
            .hand_on(ItemKind::Computer, &source, &copy, moved)
    })
    .await
    .map_err(text)?
    .map_err(text)
}

/// Commits or discards the target's copy, deletes the source's export, which stops a capture
/// still under way, then releases the source. Every step repeats safely, and none runs for a
/// step the journal shows never started. The copy gets its space before the source goes, whose
/// space nothing tells afterwards.
async fn finish(
    state: &AppState,
    caller: &Caller,
    to: &str,
    from: &str,
    pending: &Pending,
) -> Result<(), String> {
    if pending.manifest.is_some() {
        let target = Remote::connect(state, caller, to).await?;
        let path = format!("{IMPORTS}/{}", pending.import);
        if pending.commit {
            let start = pending.claim.source.running;
            target
                .post(
                    &format!("{path}/commit"),
                    json!({"start":start,"job":pending.claim.job}),
                )
                .await?;
            hand_on(state, pending).await?;
        } else {
            target.delete(&path).await?;
        }
    }
    #[cfg(test)]
    if state.transfers.refuse_settle.load(Ordering::Relaxed) {
        return Err(REFUSED_SETTLE.into());
    }
    if pending.stop_sent {
        let source = Remote::connect(state, caller, from).await?;
        let remove = pending.commit && pending.claim.moving;
        source
            .delete(&format!("{EXPORTS}/{}", pending.export))
            .await?;
        source
            .post(SETTLE, json!({"claim":pending.claim,"remove":remove}))
            .await?;
    }
    Ok(())
}

impl Journal {
    fn path(state: &AppState) -> PathBuf {
        state.state_dir.path().join(JOURNAL)
    }

    fn read(state: &AppState) -> Result<Option<Self>, String> {
        let data = match fs::read(Self::path(state)) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(text(e)),
        };
        let journal: Self = serde_json::from_slice(&data).map_err(text)?;
        if journal.version != JOURNAL_VERSION
            || journal.pending.as_ref().is_some_and(|p| {
                p.index >= journal.job.items.len() || p.claim.job != journal.job.job
            })
        {
            return Err(UNREADABLE.into());
        }
        Ok(Some(journal))
    }

    async fn save(&self, state: &AppState) -> Result<(), String> {
        write(Self::path(state), serde_json::to_vec(self).map_err(text)?).await
    }

    fn show(&mut self, state: &AppState) {
        let job = &mut self.job;
        state.transfers.current.send_modify(|current| {
            let seen = current
                .as_ref()
                .filter(|shown| shown.job == job.job)
                .map_or(0, |shown| shown.seq);
            job.seq = job.seq.max(seen) + 1;
            *current = Some(job.clone());
        });
    }

    async fn persist(&mut self, state: &AppState) {
        self.job.recovering = None;
        while let Err(error) = self.save(state).await {
            let done = self.job.done;
            self.job.done = false;
            self.job.recovering = Some(error);
            self.show(state);
            self.job.done = done;
            self.job.recovering = None;
            sleep(RETRY).await;
        }
    }

    async fn run(mut self, state: Arc<AppState>, items: Vec<Planned>, mirrors: Vec<MirrorPlan>) {
        let caller = person(self.device.clone());
        tokio::select! {
            () = state.stop.cancelled() => (),
            () = self.process(&state, &caller, items, mirrors) => (),
        }
    }

    async fn process(
        &mut self,
        state: &AppState,
        caller: &Caller,
        items: Vec<Planned>,
        mirrors: Vec<MirrorPlan>,
    ) {
        let _stream = state.transfers.stream.lock().await;
        if let Some(pending) = &self.pending {
            let index = pending.index;
            let resumable = pending.imported
                && pending.manifest.is_some()
                && !pending.adopting
                && !pending.commit;
            let result = if resumable {
                self.resume(state, caller, index).await
            } else {
                Err(INTERRUPTED.into())
            };
            if result.is_ok()
                && !self.job.items[index].cancel.is_cancelled()
                && !self.commit(state).await
            {
                return;
            }
            self.conclude(state, caller, result.err()).await;
        }
        let mut failed = BTreeMap::new();
        for (offset, mirror) in mirrors.iter().enumerate() {
            let index = items.len() + offset;
            let cancel = self.job.items[index].cancel.clone();
            if cancel.is_cancelled() {
                failed.insert(mirror.template, Outcome::Cancelled);
                continue;
            }
            let id = mirror.template;
            let _ = self.phase(state, index, Phase::Capturing);
            let progress = (self.job.job, index);
            let result =
                sync::subscribe(state, caller, &self.job.to, progress, mirror, &cancel).await;
            let outcome = match result {
                Ok(()) => Outcome::Copied { id },
                Err(_) if cancel.is_cancelled() => Outcome::Cancelled,
                Err(error) => Outcome::Failed { error },
            };
            if !matches!(outcome, Outcome::Copied { .. }) {
                failed.insert(id, outcome.clone());
            }
            self.job.items[index].result = Some(outcome);
            self.persist(state).await;
            self.show(state);
        }
        for (index, item) in items.into_iter().enumerate() {
            let cancel = self.job.items[index].cancel.clone();
            if cancel.is_cancelled() {
                continue;
            }
            if let Some(outcome) = item.source.template.and_then(|id| failed.get(&id)) {
                self.job.items[index].result = Some(outcome.clone());
                continue;
            }
            let claim = ExportClaim {
                job: self.job.job,
                to: self.job.to.clone(),
                source: item.source,
                moving: self.job.mode == Mode::Move,
            };
            self.pending = Some(Pending {
                index,
                claim,
                stop_sent: false,
                export: ComputerId::generate(),
                import: ComputerId::generate(),
                manifest: None,
                imported: false,
                adopting: false,
                commit: false,
            });
            self.persist(state).await;
            let result = self.transfer(state, caller, index).await;
            if result.is_ok() && !cancel.is_cancelled() && !self.commit(state).await {
                return;
            }
            self.conclude(state, caller, result.err()).await;
        }
        for item in &mut self.job.items {
            item.result.get_or_insert(Outcome::Cancelled);
        }
        self.job.done = true;
        self.persist(state).await;
        self.show(state);
    }

    /// Records the durable decision to keep the copy. False when a test stops the hub here.
    async fn commit(&mut self, state: &AppState) -> bool {
        #[cfg(test)]
        if let Some((false, interrupted)) = state.transfers.interrupt.get() {
            interrupted.notify_one();
            return false;
        }
        if let Some(pending) = &mut self.pending {
            pending.commit = true;
        }
        self.persist(state).await;
        #[cfg(test)]
        if let Some((true, interrupted)) = state.transfers.interrupt.get() {
            interrupted.notify_one();
            return false;
        }
        true
    }

    fn phase(&mut self, state: &AppState, index: usize, phase: Phase) -> Result<(), String> {
        if self.job.items[index].cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        self.job.items[index].phase = phase;
        self.show(state);
        Ok(())
    }

    fn pending(&mut self) -> Result<&mut Pending, String> {
        self.pending.as_mut().ok_or_else(|| UNKNOWN.to_owned())
    }

    async fn transfer(
        &mut self,
        state: &AppState,
        caller: &Caller,
        index: usize,
    ) -> Result<(), String> {
        let item = self.job.items[index].clone();
        let to = self.job.to.clone();
        let source = Remote::connect(state, caller, &item.node).await?;
        let target = Remote::connect(state, caller, &to).await?;
        let holds = target.read::<Inventory>(IMPORTS).await?.target_holds;
        self.phase(state, index, Phase::Stopping)?;
        let pending = self.pending()?;
        pending.stop_sent = true;
        let claim = json!(pending.claim);
        let stage = pending.export;
        self.persist(state).await;
        source.post(STOP, claim).await?;
        self.phase(state, index, Phase::Capturing)?;
        let capture = json!({
            "protocol": TRANSFER_PROTOCOL, "job": self.job.job, "stage": stage,
            "computer": item.id, "target_holds": holds,
        });
        let cancel = self.job.items[index].cancel.clone();
        let reply = tokio::select! {
            reply = source.post(EXPORTS, capture) => reply?,
            () = cancel.cancelled() => return Err(CANCELLED.into()),
        };
        let export: ExportTicket = serde_json::from_value(reply).map_err(text)?;
        if export.export != stage {
            return Err(CHANGED.into());
        }
        let total = total(&export.manifest)?;
        let pending = self.pending()?;
        pending.manifest = Some(export.manifest.clone());
        let import = pending.import;
        self.persist(state).await;
        self.phase(
            state,
            index,
            Phase::Sending {
                bytes: 0,
                total,
                rate: 0,
            },
        )?;
        let request = json!({"manifest":export.manifest,"job":self.job.job,"stage":import});
        let ticket: ImportTicket =
            serde_json::from_value(target.post(IMPORTS, request).await?).map_err(text)?;
        if ticket.import != import {
            return Err(CHANGED.into());
        }
        self.pending()?.imported = true;
        self.persist(state).await;
        self.deliver(state, caller, index, &source, &target).await
    }

    async fn resume(
        &mut self,
        state: &AppState,
        caller: &Caller,
        index: usize,
    ) -> Result<(), String> {
        let from = self.job.items[index].node.clone();
        let to = self.job.to.clone();
        let source = Remote::connect(state, caller, &from).await?;
        let target = Remote::connect(state, caller, &to).await?;
        self.deliver(state, caller, index, &source, &target).await
    }

    /// Streams what the target lacks, then registers and starts the copy.
    async fn deliver(
        &mut self,
        state: &AppState,
        caller: &Caller,
        index: usize,
        source: &Remote<'_>,
        target: &Remote<'_>,
    ) -> Result<(), String> {
        let pending = self.pending()?;
        let manifest = pending.manifest.clone().ok_or(UNKNOWN)?;
        let (export, import) = (pending.export, pending.import);
        let start = pending.claim.source.running;
        let cancel = self.job.items[index].cancel.clone();
        let total = total(&manifest)?;
        let relay = Relay {
            source: source.node.as_ref(),
            export,
            target: target.node.as_ref(),
            import,
            caller,
            #[cfg(test)]
            pause_send: state.transfers.pause_send.get().cloned(),
            #[cfg(test)]
            truncate: None,
        };
        let mut previous = 0;
        for part in &manifest.parts {
            let current = state.transfers.current.clone();
            let job = self.job.job;
            relay
                .copy_part(part, &cancel, move |bytes, rate| {
                    let bytes = previous + bytes;
                    report(&current, job, index, Phase::Sending { bytes, total, rate });
                })
                .await
                .map_err(text)?;
            previous += part.size;
        }
        let path = format!("{IMPORTS}/{import}");
        self.phase(state, index, Phase::Verifying)?;
        target.post(&format!("{path}/verify"), Value::Null).await?;
        self.phase(state, index, Phase::Registering)?;
        self.pending()?.adopting = true;
        self.persist(state).await;
        let name = self.job.items[index].proposed_name.clone();
        target
            .post(
                &format!("{path}/adopt"),
                json!({"name":name,"job":self.job.job}),
            )
            .await?;
        if start {
            self.phase(state, index, Phase::Starting)?;
        }
        target
            .post(
                &format!("{path}/activate"),
                json!({"start":start,"job":self.job.job}),
            )
            .await?;
        Ok(())
    }

    /// Ends the pending item. A handoff the machines cannot confirm now moves to the
    /// settlement list, so the next item and the next job do not wait for it.
    async fn conclude(&mut self, state: &AppState, caller: &Caller, error: Option<String>) {
        let Some(pending) = self.pending.clone() else {
            return;
        };
        let index = pending.index;
        let from = self.job.items[index].node.clone();
        let cancelled = self.job.items[index].cancel.is_cancelled();
        let outcome = settled(&pending, cancelled, error);
        if pending.commit && pending.claim.moving {
            self.job.items[index].phase = Phase::RemovingSource;
            self.show(state);
        }
        let result = finish(state, caller, &self.job.to, &from, &pending).await;
        self.job.items[index].result = Some(match result {
            Ok(()) => outcome,
            Err(error) => {
                let settlement = Settlement {
                    job: self.job.job,
                    index,
                    device: self.device.clone(),
                    to: self.job.to.clone(),
                    from,
                    pending,
                    outcome,
                    error,
                };
                let attention = settlement.attention();
                while let Err(failure) = state.transfers.settlements.add(state, &settlement).await {
                    self.job.recovering = Some(failure);
                    self.show(state);
                    sleep(RETRY).await;
                }
                attention
            }
        });
        self.pending = None;
        self.persist(state).await;
        self.show(state);
    }
}
