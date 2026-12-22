//! Hub-owned transfers. Before the durable handoff we undo the target first; after
//! it we only roll forward. No timeout or missing link is evidence of a stopped VM.

mod calls;
mod fleet;
mod plan;
pub(crate) mod sync;

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_agent::tools::native::computer::wire::TransferMode as Mode;
use caudra_computer::registry::TRANSFER_PROTOCOL;
use caudra_computer::registry::transfer::{ExportClaim, ExportTicket, ImportTicket, Inventory};
use caudra_storage::atomic_write;
use caudra_storage::id::ComputerId;
use http::header::CONTENT_TYPE;
use http::{Method, Request as HttpRequest, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::runtime::Handle;
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::{Mutex, watch};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

pub(super) use self::calls::request;
use self::plan::{Choice, MirrorPlan, Plan, Planned};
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
const JOURNAL: &str = "computer-transfer.json";
const JOURNAL_VERSION: u32 = 1;
const MAX_REPLY: usize = 2 * 1024 * 1024;
const MAX_WAIT: u64 = 30;
const RETRY: Duration = Duration::from_secs(3);
const BUSY: &str = "a transfer is running already; wait for it to finish or cancel it";
const CHANGED: &str = "the transfer plan changed; review it again";
const UNKNOWN: &str = "this transfer is no longer listed";
const INTERRUPTED: &str = "the hub restarted during the transfer";
const CANCELLED: &str = "transfer cancelled";
const ONLY_PERSON: &str = "only a person can transfer computers";

#[derive(Default)]
pub(crate) struct Transfers {
    stream: Mutex<()>,
    current: watch::Sender<Option<Job>>,
    blocked: OnceLock<String>,
    #[cfg(test)]
    pub(crate) pause_send: OnceLock<Arc<Notify>>,
    #[cfg(test)]
    pub(crate) interrupt: OnceLock<(bool, Notify)>,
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
    #[serde(skip)]
    cancel: CancellationToken,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    node: String,
    id: ComputerId,
    name: String,
    proposed_name: String,
    #[serde(flatten)]
    phase: Phase,
    result: Option<Outcome>,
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

#[derive(Serialize, Deserialize)]
struct Pending {
    index: usize,
    claim: ExportClaim,
    export: Option<ComputerId>,
    import: Option<ComputerId>,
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
}

struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

fn conflict(message: impl Into<String>) -> Refusal {
    Refusal(StatusCode::CONFLICT, message.into())
}

pub(crate) fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(PLAN, post(review))
        .route(MIRRORS, post(sync::apply))
        .route(UPDATES, post(fleet::apply))
        .route(PATH, post(start))
        .route(JOB, get(status).delete(cancel))
        .route_layer(middleware::from_fn_with_state(Arc::clone(state), person))
}

async fn person(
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
    if transfers
        .current
        .borrow()
        .as_ref()
        .is_some_and(|job| !job.done)
    {
        return Err(conflict(BUSY));
    }
    let (mut plan, occupied) = body.choice.review(&state, &caller).await?;
    if !plan.same_as(body.plan) {
        return Err(conflict(CHANGED));
    }
    plan.rename(body.names, occupied)?;
    let mut items: Vec<_> = plan
        .items
        .iter()
        .map(|planned| Item {
            node: planned.node.clone(),
            id: planned.source.id,
            name: planned.source.name.clone(),
            proposed_name: planned.proposed_name.clone(),
            phase: Phase::Preparing,
            result: None,
        })
        .collect();
    items.extend(plan.mirrors.iter().filter(|m| m.explicit).map(|m| Item {
        node: m.home.clone(),
        id: m.template,
        name: m.name.clone(),
        proposed_name: m.name.clone(),
        phase: Phase::Preparing,
        result: None,
    }));
    items.extend(plan.skipped.into_iter().map(|skip| Item {
        node: skip.node,
        id: skip.id,
        name: skip.name,
        proposed_name: String::new(),
        phase: Phase::Preparing,
        result: Some(Outcome::Skipped {
            reason: skip.reason,
        }),
    }));
    let job = Job {
        job: ComputerId::generate(),
        by,
        mode: plan.mode,
        to: plan.to,
        items,
        done: false,
        recovering: None,
        cancel: CancellationToken::new(),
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
    let mut error = None;
    if !transfers.current.send_if_modified(|current| {
        if current.as_ref().is_some_and(|job| !job.done) {
            return false;
        }
        if let Err(failure) = journal.save(&state) {
            error = Some(failure);
            return false;
        }
        *current = Some(job.clone());
        true
    }) {
        return Err(conflict(error.unwrap_or_else(|| BUSY.into())));
    }
    tokio::spawn(journal.run(state, plan.items, plan.mirrors));
    Ok(job)
}

async fn status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<ComputerId>,
    Query(query): Query<Wait>,
) -> Result<Json<Job>, Refusal> {
    state
        .transfers
        .wait(id, Duration::from_secs(query.wait.min(MAX_WAIT)))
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

impl Transfers {
    async fn wait(&self, id: ComputerId, within: Duration) -> Result<Job, Refusal> {
        let mut watch = self.current.subscribe();
        let _ = timeout(
            within,
            watch.wait_for(|job| job.as_ref().is_none_or(|job| job.job != id || job.done)),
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
        match Journal::read(state) {
            Ok(Some(journal)) => {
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
}

struct Remote<'a> {
    node: Arc<dyn Node>,
    caller: &'a Caller,
    id: &'a str,
}

impl<'a> Remote<'a> {
    async fn connect(state: &AppState, caller: &'a Caller, id: &'a str) -> Result<Self, String> {
        let selection = Selection::default()
            .for_http(EXPORTS, true)
            .ok_or_else(|| UNKNOWN.to_owned())?;
        let node = reach(
            &state.nodes,
            id,
            &selection,
            caller.principal.as_ref().map(Requester::of),
            Resource::Routes(selection.service),
            Action::Change,
        )
        .await
        .map_err(|reply| format!("cannot reach computers on {id}: {}", reply.status()))?;
        Ok(Self { node, caller, id })
    }

    async fn send(&self, method: Method, path: &str, data: Value) -> Result<Value, String> {
        let request = HttpRequest::builder()
            .method(method)
            .uri(path)
            .extension(self.caller.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(if data.is_null() {
                Body::empty()
            } else {
                Body::from(data.to_string())
            })
            .map_err(|e| e.to_string())?;
        let reply = self.node.http(request).await;
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), MAX_REPLY)
            .await
            .map_err(|e| e.to_string())?;
        if status == StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        let value = serde_json::from_slice::<Value>(&bytes);
        if !status.is_success() {
            if path == EXPORTS
                && matches!(
                    status,
                    StatusCode::NOT_FOUND
                        | StatusCode::METHOD_NOT_ALLOWED
                        | StatusCode::BAD_REQUEST
                )
            {
                return Err(upgrade(self.id));
            }
            let reason = value
                .as_ref()
                .ok()
                .and_then(|v| v["error"].as_str())
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("transfer failed"));
            return Err(format!("{}: {reason}", self.id));
        }
        value.map_err(|e| e.to_string())
    }

    async fn read<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let value = self.send(Method::GET, path, Value::Null).await?;
        if value["protocol"] != TRANSFER_PROTOCOL {
            return Err(upgrade(self.id));
        }
        serde_json::from_value(value).map_err(|e| e.to_string())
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

impl Journal {
    fn path(state: &AppState) -> PathBuf {
        state.state_dir.path().join(JOURNAL)
    }

    fn read(state: &AppState) -> Result<Option<Self>, String> {
        let data = match fs::read(Self::path(state)) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let journal: Self = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if journal.version != JOURNAL_VERSION
            || journal.pending.as_ref().is_some_and(|p| {
                p.index >= journal.job.items.len()
                    || p.claim.job != journal.job.job
                    || p.commit && p.import.is_none()
            })
        {
            return Err("this version of Caudra cannot read the transfer journal".into());
        }
        Ok(Some(journal))
    }

    fn save(&self, state: &AppState) -> Result<(), String> {
        atomic_write(
            &Self::path(state),
            &serde_json::to_vec(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }

    fn show(&self, state: &AppState) {
        state.transfers.current.send_replace(Some(self.job.clone()));
    }

    async fn persist(&mut self, state: &AppState) {
        self.job.recovering = None;
        while let Err(error) = self.save(state) {
            let mut stalled = self.job.clone();
            stalled.done = false;
            stalled.recovering = Some(error);
            state.transfers.current.send_replace(Some(stalled));
            sleep(RETRY).await;
        }
    }

    async fn run(mut self, state: Arc<AppState>, items: Vec<Planned>, mirrors: Vec<MirrorPlan>) {
        let caller = Caller {
            principal: Some(
                self.device
                    .clone()
                    .map_or(Principal::Cli, Principal::Device),
            ),
            same_origin: true,
            session: None,
        };
        tokio::select! {
            () = state.stop.cancelled() => (),
            () = self.process(&state, &caller, items,mirrors) => (),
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
        if self.pending.is_some() {
            self.resolve(state, caller, Some(INTERRUPTED.into())).await;
        }
        let mut failed = BTreeMap::new();
        let mut explicit = items.len();
        for mirror in mirrors {
            if self.job.cancel.is_cancelled() {
                break;
            }
            let id = mirror.template;
            let index = if mirror.explicit {
                explicit
            } else {
                items
                    .iter()
                    .position(|p| p.source.template == Some(id))
                    .unwrap_or_default()
            };
            let _ = self.phase(state, index, Phase::Capturing);
            let result = sync::subscribe(state, caller, &self.job, index, &mirror).await;
            if let Err(error) = &result {
                failed.insert(id, error.clone());
            }
            if mirror.explicit {
                self.job.items[explicit].result = Some(match result {
                    Ok(()) => Outcome::Copied { id },
                    Err(_) if self.job.cancel.is_cancelled() => Outcome::Cancelled,
                    Err(error) => Outcome::Failed { error },
                });
                explicit += 1;
            }
            self.persist(state).await;
            self.show(state);
        }
        for (index, item) in items.into_iter().enumerate() {
            if self.job.cancel.is_cancelled() {
                break;
            }
            if let Some(error) = item.source.template.and_then(|id| failed.get(&id)) {
                self.job.items[index].result = Some(Outcome::Failed {
                    error: error.clone(),
                });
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
                export: None,
                import: None,
                commit: false,
            });
            self.persist(state).await;
            let result = self.transfer(state, caller, index).await;
            if result.is_ok() && !self.job.cancel.is_cancelled() {
                #[cfg(test)]
                if let Some((false, interrupted)) = state.transfers.interrupt.get() {
                    interrupted.notify_one();
                    return;
                }
                if let Some(pending) = &mut self.pending {
                    pending.commit = true;
                }
                self.persist(state).await;
                #[cfg(test)]
                if let Some((true, interrupted)) = state.transfers.interrupt.get() {
                    interrupted.notify_one();
                    return;
                }
            }
            self.resolve(state, caller, result.err()).await;
        }
        for item in &mut self.job.items {
            item.result.get_or_insert(Outcome::Cancelled);
        }
        self.job.done = true;
        self.persist(state).await;
        self.show(state);
    }

    fn phase(&mut self, state: &AppState, index: usize, phase: Phase) -> Result<(), String> {
        if self.job.cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        self.job.items[index].phase = phase;
        self.show(state);
        Ok(())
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
        let inventory: Inventory = target.read(IMPORTS).await?;
        self.phase(state, index, Phase::Stopping)?;
        let claim = &self.pending.as_ref().ok_or(UNKNOWN)?.claim;
        source.post(STOP, json!(claim)).await?;
        self.phase(state, index, Phase::Capturing)?;
        let capture = json!({
            "protocol": TRANSFER_PROTOCOL, "job": self.job.job,
            "computer": item.id, "target_holds": inventory.target_holds,
        });
        let export: ExportTicket = serde_json::from_value(source.post(EXPORTS, capture).await?)
            .map_err(|e| e.to_string())?;
        self.pending.as_mut().ok_or(UNKNOWN)?.export = Some(export.export);
        self.save(state)?;
        let total = export
            .manifest
            .parts
            .iter()
            .try_fold(0u64, |sum, part| sum.checked_add(part.size))
            .ok_or(CHANGED)?;
        self.phase(
            state,
            index,
            Phase::Sending {
                bytes: 0,
                total,
                rate: 0,
            },
        )?;
        let ticket: ImportTicket =
            serde_json::from_value(target.post(IMPORTS, json!(export.manifest)).await?)
                .map_err(|e| e.to_string())?;
        self.pending.as_mut().ok_or(UNKNOWN)?.import = Some(ticket.import);
        self.save(state)?;
        let relay = Relay {
            source: source.node.as_ref(),
            export: export.export,
            target: target.node.as_ref(),
            import: ticket.import,
            caller,
            #[cfg(test)]
            pause_send: state.transfers.pause_send.get().cloned(),
        };
        let mut previous = 0;
        for part in &export.manifest.parts {
            let progress = state.transfers.current.clone();
            let job = self.job.job;
            relay
                .copy_part(part, &self.job.cancel, move |bytes, rate| {
                    progress.send_modify(|current| {
                        if let Some(current) = current
                            && current.job == job
                        {
                            current.items[index].phase = Phase::Sending {
                                bytes: previous + bytes,
                                total,
                                rate,
                            };
                        }
                    });
                })
                .await
                .map_err(|e| e.to_string())?;
            previous += part.size;
        }
        let path = format!("{IMPORTS}/{}", ticket.import);
        self.phase(state, index, Phase::Verifying)?;
        target.post(&format!("{path}/verify"), Value::Null).await?;
        self.phase(state, index, Phase::Registering)?;
        target
            .post(&format!("{path}/adopt"), json!({"name":item.proposed_name}))
            .await?;
        let start = self.pending.as_ref().ok_or(UNKNOWN)?.claim.source.running;
        if start {
            self.phase(state, index, Phase::Starting)?;
        }
        target
            .post(&format!("{path}/activate"), json!({"start":start}))
            .await?;
        Ok(())
    }

    async fn resolve(&mut self, state: &AppState, caller: &Caller, error: Option<String>) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        let index = pending.index;
        let from = self.job.items[index].node.clone();
        let remove = pending.commit && pending.claim.moving;
        let finish = || async {
            if let Some(id) = pending.import {
                let target = Remote::connect(state, caller, &self.job.to).await?;
                let path = format!("{IMPORTS}/{id}");
                if pending.commit {
                    target
                        .post(
                            &format!("{path}/commit"),
                            json!({"start":pending.claim.source.running}),
                        )
                        .await?;
                } else {
                    target.delete(&path).await?;
                }
            }
            let source = Remote::connect(state, caller, &from).await?;
            source
                .post(SETTLE, json!({"claim":pending.claim,"remove":remove}))
                .await?;
            Ok::<(), String>(())
        };
        if remove {
            self.job.items[index].phase = Phase::RemovingSource;
            self.show(state);
        }
        while let Err(error) = finish().await {
            self.job.recovering = Some(error);
            self.show(state);
            sleep(RETRY).await;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let outcome = match pending.import.filter(|_| pending.commit) {
            Some(id) if remove => Outcome::Moved { id },
            Some(id) => Outcome::Copied { id },
            None if self.job.cancel.is_cancelled() => Outcome::Cancelled,
            None => Outcome::Failed {
                error: error.unwrap_or_else(|| INTERRUPTED.into()),
            },
        };
        self.job.items[index].result = Some(outcome);
        self.job.recovering = None;
        self.persist(state).await;
        self.show(state);
        if let Some(id) = pending.export
            && let Ok(source) = Remote::connect(state, caller, &from).await
        {
            let _ = source.delete(&format!("{EXPORTS}/{id}")).await;
        }
        if pending.commit
            && let Some(id) = pending.import
            && let Ok(target) = Remote::connect(state, caller, &self.job.to).await
        {
            let _ = target.delete(&format!("{IMPORTS}/{id}")).await;
        }
    }
}
