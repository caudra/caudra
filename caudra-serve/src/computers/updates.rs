use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use caudra_computer::backend::{Cancel, Canceller};
use caudra_computer::registry::{
    Computers, FollowerRestart, NodeUpdateResult, RestartOutcome, UpdatePlan, UpdateProgress,
    UpdateReport, UpdateResult,
};
use caudra_storage::computers::ReviewedFollower;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::timeout;

use super::asker::Asker;
use super::service::lock;
use super::{ComputerRefusal, ComputerService, service, versioned};
use crate::node::NodeState;

pub(crate) const PATH: &str = "/computers/_updates";
pub(crate) const PROTOCOL: u32 = 1;
const HISTORY: Duration = Duration::from_secs(10 * 60);
const MAX_WAIT: u64 = 30;
const WRONG_PROTOCOL: &str = "update Caudra on both machines to update computers";
pub(super) const UNKNOWN_JOB: &str = "this update ended a while ago and is no longer listed";
const RUNNING: &str = "an update is running already. Wait for it to end or cancel it";
const LOG_UNREADABLE: &str = "this machine could not read the update's log";
const NAMES_OR_IDS: &str = "choose computers by name or by ID, not both";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Plan {
        names: Option<Vec<String>>,
        ids: Option<Vec<ComputerId>>,
    },
    Start {
        names: Option<Vec<String>>,
        ids: Option<Vec<ComputerId>>,
        #[serde(default)]
        restart_followers: bool,
        /// The followers here a person agreed to restart. Unset restarts every running one.
        followers: Option<Vec<ReviewedFollower>>,
        /// The followers on each mirror machine a person agreed to restart.
        #[serde(default)]
        mirrors: BTreeMap<String, Vec<ReviewedFollower>>,
    },
    List,
    Status {
        job: u64,
        #[serde(default)]
        wait: u64,
    },
    /// What the latest update of a computer printed, from offset `after` on.
    Log {
        id: ComputerId,
        #[serde(default)]
        after: u64,
    },
    Cancel {
        job: u64,
    },
    Restart {
        targets: Vec<RestartTarget>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartTarget {
    id: ComputerId,
    boot: u64,
}

/// The update jobs of this server, each kept a while after it ends.
#[derive(Default)]
pub(super) struct Updates {
    jobs: Mutex<BTreeMap<u64, Job>>,
    last: AtomicU64,
    /// The number of jobs that ended, which a waiter watches.
    ended: watch::Sender<u64>,
}

struct Job {
    plan: UpdatePlan,
    /// The session whose agent started it, or the space of an agent outside one. `None` for the
    /// user.
    by: Option<String>,
    items: Vec<Item>,
    nodes: Vec<Option<NodeUpdateResult>>,
    canceller: Canceller,
    finished: Option<Instant>,
}

#[derive(Clone, Default, Serialize)]
struct Item {
    progress: Option<UpdateProgress>,
    result: Option<UpdateResult>,
    warning: Option<String>,
    restarted: Vec<FollowerRestart>,
}

/// Which followers of a template an update publishes restart right away.
pub(super) enum Restarts {
    None,
    /// Every one running here once the version is published.
    Running,
    /// Only those a person reviewed, here and on its mirrors.
    Reviewed {
        local: Vec<ReviewedFollower>,
        mirrors: BTreeMap<String, Vec<ReviewedFollower>>,
    },
}

impl From<bool> for Restarts {
    fn from(restart: bool) -> Self {
        if restart { Self::Running } else { Self::None }
    }
}

impl Updates {
    fn prune(&self) {
        lock(&self.jobs)
            .retain(|_, job| job.finished.is_none_or(|ended| ended.elapsed() < HISTORY));
    }

    fn cancel(&self, id: u64) -> Result<(), ComputerRefusal> {
        let jobs = lock(&self.jobs);
        let job = jobs.get(&id).ok_or_else(unknown_job)?;
        job.canceller.cancel();
        Ok(())
    }

    /// Records `report` on item `index` of job `id`, and whether its phase or result changed.
    fn record(&self, id: u64, index: usize, report: UpdateReport) -> bool {
        let mut jobs = lock(&self.jobs);
        let Some(item) = jobs.get_mut(&id).and_then(|job| job.items.get_mut(index)) else {
            return false;
        };
        match report {
            UpdateReport::Progress(progress) => {
                let moved = item.progress.as_ref().map(|known| known.phase) != Some(progress.phase);
                item.progress = Some(progress);
                moved
            }
            UpdateReport::Warning(warning) => {
                item.warning = Some(warning);
                false
            }
            UpdateReport::Finished(result) => {
                item.result = Some(result);
                true
            }
        }
    }

    fn node_updated(&self, id: u64, index: usize, result: NodeUpdateResult) {
        if let Some(node) = lock(&self.jobs)
            .get_mut(&id)
            .and_then(|job| job.nodes.get_mut(index))
        {
            *node = Some(result);
        }
    }

    fn restarted(&self, id: u64, index: usize, restarted: Vec<FollowerRestart>) {
        if let Some(item) = lock(&self.jobs)
            .get_mut(&id)
            .and_then(|job| job.items.get_mut(index))
        {
            item.restarted = restarted;
        }
    }

    fn finish(&self, id: u64) {
        if let Some(job) = lock(&self.jobs).get_mut(&id) {
            job.finished = Some(Instant::now());
        }
        self.ended.send_modify(|ended| *ended += 1);
    }
}

fn unknown_job() -> ComputerRefusal {
    ComputerRefusal::Request {
        status: StatusCode::NOT_FOUND,
        message: UNKNOWN_JOB.to_owned(),
    }
}

pub(super) async fn apply(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, ComputerRefusal> {
    let Json(body) = body?;
    Ok(Json(request(service(&state)?, body).await?))
}

pub(super) async fn request(
    service: &Arc<ComputerService>,
    body: Value,
) -> Result<Value, ComputerRefusal> {
    let user = Asker::the_user();
    match versioned(body, PROTOCOL, WRONG_PROTOCOL)? {
        Action::Plan { names, ids } => Ok(json!(plan(service, names, ids).await?)),
        Action::Start {
            names,
            ids,
            restart_followers,
            followers,
            mirrors,
        } => {
            let plan = plan(service, names, ids).await?;
            let restarts = match followers {
                Some(local) if restart_followers => Restarts::Reviewed { local, mirrors },
                _ => restart_followers.into(),
            };
            let job = start(service, plan, restarts, None).await?;
            status(service, job, &user).await
        }
        Action::List => {
            let ids: Vec<u64> = lock(&service.updates.jobs).keys().copied().collect();
            let mut jobs = Vec::with_capacity(ids.len());
            for id in ids {
                if let Ok(job) = status(service, id, &user).await {
                    jobs.push(job);
                }
            }
            Ok(json!({"jobs": jobs}))
        }
        Action::Status { job, wait: seconds } => {
            let within = Duration::from_secs(seconds.min(MAX_WAIT));
            wait(service, job, within, &user).await
        }
        Action::Log { id, after } => match service.update_logs.read(id, after) {
            Ok(part) => Ok(json!(part)),
            Err(error) => {
                tracing::warn!(computer = %id, %error, "could not read the log of an update");
                Err(ComputerRefusal::Request {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: LOG_UNREADABLE.to_owned(),
                })
            }
        },
        Action::Cancel { job } => {
            service.updates.cancel(job)?;
            status(service, job, &user).await
        }
        Action::Restart { targets } => {
            service
                .mutate(move |computers| async move {
                    let mut results = Vec::with_capacity(targets.len());
                    for target in targets {
                        let result = computers.restart(target.id, target.boot).await;
                        results.push(json!({
                            "id": target.id,
                            "error": result.err().map(|error| error.to_string()),
                        }));
                    }
                    Ok(json!({"results": results}))
                })
                .await
        }
    }
}

async fn plan(
    service: &ComputerService,
    names: Option<Vec<String>>,
    ids: Option<Vec<ComputerId>>,
) -> Result<UpdatePlan, ComputerRefusal> {
    let computers = service.computers().await?;
    Ok(match (names, ids) {
        (Some(_), Some(_)) => {
            return Err(ComputerRefusal::Request {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                message: NAMES_OR_IDS.to_owned(),
            });
        }
        (None, Some(ids)) => computers.plan_update_ids(&ids).await?,
        (names, None) => computers.plan_update(names.as_deref()).await?,
    })
}

/// Starts updating as `plan` plans it, in a task of its own, for the session `by` names or the
/// user. Its job's id.
pub(super) async fn start(
    service: &Arc<ComputerService>,
    plan: UpdatePlan,
    restarts: Restarts,
    by: Option<String>,
) -> Result<u64, ComputerRefusal> {
    let computers = service.computers().await?;
    let known: Vec<_> = computers
        .list()
        .await?
        .iter()
        .map(|computer| computer.record.id)
        .collect();
    let (canceller, cancel) = Cancel::new();
    let id = {
        let mut jobs = lock(&service.updates.jobs);
        if jobs.values().any(|job| job.finished.is_none()) {
            return Err(ComputerRefusal::Request {
                status: StatusCode::CONFLICT,
                message: RUNNING.to_owned(),
            });
        }
        let id = service.updates.last.fetch_add(1, Ordering::Relaxed) + 1;
        jobs.insert(
            id,
            Job {
                items: vec![Item::default(); plan.targets.len()],
                nodes: vec![None; plan.nodes.len()],
                plan: plan.clone(),
                by,
                canceller,
                finished: None,
            },
        );
        id
    };
    let updated: Vec<_> = plan.targets.iter().map(|target| target.id).collect();
    if let Err(error) = service.update_logs.begin(&updated, &known) {
        tracing::warn!(%error, "could not start the logs of an update");
    }
    tokio::spawn(run(
        Arc::clone(service),
        computers,
        id,
        plan,
        cancel,
        restarts,
    ));
    Ok(id)
}

async fn run(
    service: Arc<ComputerService>,
    computers: Arc<Computers>,
    id: u64,
    plan: UpdatePlan,
    cancel: Cancel,
    restarts: Restarts,
) {
    let report = |index: usize, report| {
        if let UpdateReport::Progress(UpdateProgress {
            line: Some(line), ..
        }) = &report
        {
            service.update_logs.append(plan.targets[index].id, line);
        }
        if service.updates.record(id, index, report) {
            Arc::clone(&service).relist();
        }
    };
    let results = computers.update_all(&plan.targets, &report, &cancel).await;
    service.update_logs.end();
    for (index, (target, result)) in plan.targets.iter().zip(&results).enumerate() {
        let UpdateResult::Published { version } = *result else {
            continue;
        };
        let restarted = match &restarts {
            Restarts::None => continue,
            Restarts::Running => computers.restart_followers(target.id).await,
            Restarts::Reviewed { local, mirrors } => {
                if let Err(error) = computers
                    .restart_mirrors(target.id, version, mirrors.clone())
                    .await
                {
                    tracing::warn!(%error,template=%target.id,"could not queue mirror follower restarts");
                }
                computers.restart_reviewed(target.id, version, local).await
            }
        };
        let restarted = restarted.unwrap_or_else(|error| {
            vec![FollowerRestart {
                id: target.id,
                name: target.name.clone(),
                outcome: RestartOutcome::Failed {
                    error: error.to_string(),
                },
            }]
        });
        service.updates.restarted(id, index, restarted);
    }
    let report = |index, result: &NodeUpdateResult| {
        service.updates.node_updated(id, index, result.clone());
        Arc::clone(&service).relist();
    };
    computers.update_nodes(&plan.nodes, &report, &cancel).await;
    service.updates.finish(id);
    service.updates.prune();
    Arc::clone(&service).relist();
}

/// Refuses job `id` to session `by` unless it started the job, as though the job were unknown.
/// The user, `None`, sees every job.
pub(super) fn check_started_by(
    service: &ComputerService,
    id: u64,
    by: Option<&str>,
) -> Result<(), ComputerRefusal> {
    let jobs = lock(&service.updates.jobs);
    match (jobs.get(&id), by) {
        (Some(_), None) => Ok(()),
        (Some(job), Some(by)) if job.by.as_deref() == Some(by) => Ok(()),
        _ => Err(unknown_job()),
    }
}

/// Job `id` once it ends, or as it stands after `wait`, as `asker` may hear of it.
pub(super) async fn wait(
    service: &Arc<ComputerService>,
    id: u64,
    wait: Duration,
    asker: &Asker,
) -> Result<Value, ComputerRefusal> {
    let mut ended = service.updates.ended.subscribe();
    let done = || {
        lock(&service.updates.jobs)
            .get(&id)
            .is_none_or(|job| job.finished.is_some())
    };
    let _ = timeout(wait, async {
        while !done() {
            if ended.changed().await.is_err() {
                break;
            }
        }
    })
    .await;
    status(service, id, asker).await
}

/// Job `id` as it stands, with the followers of each template it published. A job about computers
/// `asker` sees none of is unknown to it.
async fn status(
    service: &Arc<ComputerService>,
    id: u64,
    asker: &Asker,
) -> Result<Value, ComputerRefusal> {
    let (plan, items, nodes, finished) = {
        let jobs = lock(&service.updates.jobs);
        let job = jobs.get(&id).ok_or_else(unknown_job)?;
        (
            job.plan.clone(),
            job.items.clone(),
            job.nodes.clone(),
            job.finished.is_some(),
        )
    };
    let sees = asker.sees()?;
    if !plan.targets.is_empty() && !plan.targets.iter().any(|target| sees(target.id)) {
        return Err(unknown_job());
    }
    let computers = service.computers().await?;
    let mut views = Vec::with_capacity(items.len());
    for (target, mut item) in plan.targets.iter().zip(items) {
        if !sees(target.id) {
            continue;
        }
        item.restarted.retain(|restart| sees(restart.id));
        let followers = match item.result {
            Some(UpdateResult::Published { .. }) => computers
                .followers(target.id)
                .await?
                .iter()
                .filter(|follower| sees(follower.record.id))
                .map(|follower| {
                    json!({
                        "id": follower.record.id,
                        "name": follower.record.name,
                        "boot": follower.lifecycle.boot,
                        "running": follower.state.is_some_and(|state| state.is_up()),
                    })
                })
                .collect(),
            _ => Vec::new(),
        };
        views.push(json!({
            "target": target,
            "progress": item.progress,
            "result": item.result,
            "warning": item.warning,
            "restarted": item.restarted,
            "followers": followers,
        }));
    }
    let nodes: Vec<_> = plan
        .nodes
        .iter()
        .zip(nodes)
        .map(|(target, result)| json!({"target": target, "result": result}))
        .collect();
    Ok(json!({
        "protocol": PROTOCOL,
        "job": id,
        "finished": finished,
        "logs": true,
        "items": views,
        "nodes": nodes,
        "skipped": plan.skipped,
    }))
}
