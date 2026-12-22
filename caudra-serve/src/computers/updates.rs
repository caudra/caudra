use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use caudra_computer::backend::{Cancel, Canceller};
use caudra_computer::registry::{
    Computers, UpdatePlan, UpdateProgress, UpdateReport, UpdateResult,
};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::timeout;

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

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Plan {
        names: Option<Vec<String>>,
    },
    Start {
        names: Option<Vec<String>>,
        #[serde(default)]
        restart_followers: bool,
    },
    List,
    Status {
        job: u64,
        #[serde(default)]
        wait: u64,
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
    /// The session whose agent started it, `None` for the user.
    by: Option<String>,
    items: Vec<Item>,
    canceller: Canceller,
    finished: Option<Instant>,
}

#[derive(Clone, Default, Serialize)]
struct Item {
    progress: Option<UpdateProgress>,
    result: Option<UpdateResult>,
    restarted: Vec<Restarted>,
}

#[derive(Clone, Serialize)]
struct Restarted {
    name: String,
    error: Option<String>,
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
            UpdateReport::Finished(result) => {
                item.result = Some(result);
                true
            }
        }
    }

    fn restarted(&self, id: u64, index: usize, restarted: Vec<Restarted>) {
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
    match versioned(body, PROTOCOL, WRONG_PROTOCOL)? {
        Action::Plan { names } => {
            let computers = service.computers().await?;
            Ok(json!(computers.plan_update(names.as_deref()).await?))
        }
        Action::Start {
            names,
            restart_followers,
        } => {
            let plan = service
                .computers()
                .await?
                .plan_update(names.as_deref())
                .await?;
            let job = start(service, plan, restart_followers, None).await?;
            status(service, job).await
        }
        Action::List => {
            let ids: Vec<u64> = lock(&service.updates.jobs).keys().copied().collect();
            let mut jobs = Vec::with_capacity(ids.len());
            for id in ids {
                if let Ok(job) = status(service, id).await {
                    jobs.push(job);
                }
            }
            Ok(json!({"jobs": jobs}))
        }
        Action::Status { job, wait: seconds } => {
            wait(service, job, Duration::from_secs(seconds.min(MAX_WAIT))).await
        }
        Action::Cancel { job } => {
            service.updates.cancel(job)?;
            status(service, job).await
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

/// Starts updating as `plan` plans it, in a task of its own, for the session `by` names or the
/// user. Its job's id.
pub(super) async fn start(
    service: &Arc<ComputerService>,
    plan: UpdatePlan,
    restart_followers: bool,
    by: Option<String>,
) -> Result<u64, ComputerRefusal> {
    let computers = service.computers().await?;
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
                plan: plan.clone(),
                by,
                canceller,
                finished: None,
            },
        );
        id
    };
    tokio::spawn(run(
        Arc::clone(service),
        computers,
        id,
        plan,
        cancel,
        restart_followers,
    ));
    Ok(id)
}

async fn run(
    service: Arc<ComputerService>,
    computers: Arc<Computers>,
    id: u64,
    plan: UpdatePlan,
    cancel: Cancel,
    restart_followers: bool,
) {
    let report = |index, report| {
        if service.updates.record(id, index, report) {
            Arc::clone(&service).relist();
        }
    };
    let results = computers.update_all(&plan.targets, &report, &cancel).await;
    if restart_followers {
        for (index, (target, result)) in plan.targets.iter().zip(&results).enumerate() {
            let UpdateResult::Published { version } = result else {
                continue;
            };
            if let Err(error) = computers.restart_mirrors(target.id, *version).await {
                tracing::warn!(%error,template=%target.id,"could not queue mirror follower restarts");
            }
            let restarted = match computers.restart_followers(target.id).await {
                Ok(restarted) => restarted
                    .into_iter()
                    .map(|(name, result)| Restarted {
                        name,
                        error: result.err().map(|error| error.to_string()),
                    })
                    .collect(),
                Err(error) => vec![Restarted {
                    name: target.name.clone(),
                    error: Some(error.to_string()),
                }],
            };
            service.updates.restarted(id, index, restarted);
        }
    }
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

/// Job `id` once it ends, or as it stands after `wait`.
pub(super) async fn wait(
    service: &Arc<ComputerService>,
    id: u64,
    wait: Duration,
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
    status(service, id).await
}

/// Job `id` as it stands, with the followers of each template it published.
pub(super) async fn status(
    service: &Arc<ComputerService>,
    id: u64,
) -> Result<Value, ComputerRefusal> {
    let (plan, items, finished) = {
        let jobs = lock(&service.updates.jobs);
        let job = jobs.get(&id).ok_or_else(unknown_job)?;
        (job.plan.clone(), job.items.clone(), job.finished.is_some())
    };
    let computers = service.computers().await?;
    let mut views = Vec::with_capacity(items.len());
    for (target, item) in plan.targets.iter().zip(items) {
        let followers = match item.result {
            Some(UpdateResult::Published { .. }) => computers
                .followers(target.id)
                .await?
                .iter()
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
            "restarted": item.restarted,
            "followers": followers,
        }));
    }
    Ok(json!({
        "protocol": PROTOCOL,
        "job": id,
        "finished": finished,
        "items": views,
        "skipped": plan.skipped,
    }))
}
