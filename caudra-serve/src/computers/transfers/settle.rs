//! Handoffs the hub could not finish. Each one retries on its own, outside the transfer
//! stream, so one unreachable machine never holds up another transfer or another
//! settlement. A person may abandon one, which leaves its source fenced.
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use caudra_storage::id::ComputerId;
use futures_util::future::join_all;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::sleep;

use super::{
    AppState, JOURNAL_VERSION, Journal, Outcome, Pending, Refusal, conflict, finish, person, text,
    write,
};
use crate::devices::DeviceId;

const FILE: &str = "computer-transfer-settlements.json";
const VERSION: u32 = 1;
const EVERY: Duration = Duration::from_secs(15);
const UNREADABLE: &str = "this version of Caudra cannot read the unfinished transfers";
pub(crate) const ATTENTION: &str = "Needs attention: Caudra could not confirm how this transfer ended and keeps trying. Last error:";
const ABANDONED: &str =
    "You stopped Caudra from finishing this transfer. The source computer stays locked.";
const NOT_LISTED: &str = "this unfinished transfer is no longer listed";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Settlement {
    pub job: ComputerId,
    pub index: usize,
    pub device: Option<DeviceId>,
    pub to: String,
    pub from: String,
    pub pending: Pending,
    /// What the item becomes once both machines confirm.
    pub outcome: Outcome,
    pub error: String,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    settlements: Vec<Settlement>,
}

#[derive(Default)]
pub(super) struct Settlements {
    list: watch::Sender<Vec<Settlement>>,
    write: Mutex<()>,
    wake: Notify,
}

impl Settlement {
    pub(super) fn attention(&self) -> Outcome {
        Outcome::Failed {
            error: format!("{ATTENTION} {}", self.error),
        }
    }

    fn view(&self) -> Value {
        json!({
            "job": self.job, "index": self.index, "from": self.from, "to": self.to,
            "name": self.pending.claim.source.name, "error": self.error,
        })
    }
}

impl Settlements {
    fn path(state: &AppState) -> PathBuf {
        state.state_dir.path().join(FILE)
    }

    pub(super) fn load(&self, state: &AppState) -> Result<(), String> {
        let data = match fs::read(Self::path(state)) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(text(e)),
        };
        let saved: Saved = serde_json::from_slice(&data).map_err(text)?;
        if saved.version != VERSION {
            return Err(UNREADABLE.into());
        }
        self.list.send_replace(saved.settlements);
        Ok(())
    }

    pub(super) fn views(&self) -> Vec<Value> {
        self.list.borrow().iter().map(Settlement::view).collect()
    }

    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Writes the list `edit` changed. False when `edit` changed nothing.
    async fn change(
        &self,
        state: &AppState,
        edit: impl FnOnce(&mut Vec<Settlement>) -> bool,
    ) -> Result<bool, String> {
        let _write = self.write.lock().await;
        let mut list = self.list.borrow().clone();
        if !edit(&mut list) {
            return Ok(false);
        }
        let saved = Saved {
            version: VERSION,
            settlements: list,
        };
        write(Self::path(state), serde_json::to_vec(&saved).map_err(text)?).await?;
        self.list.send_replace(saved.settlements);
        Ok(true)
    }

    pub(super) async fn add(
        &self,
        state: &AppState,
        settlement: &Settlement,
    ) -> Result<(), String> {
        self.change(state, |list| {
            list.retain(|s| (s.job, s.index) != (settlement.job, settlement.index));
            list.push(settlement.clone());
            true
        })
        .await?;
        self.wake();
        Ok(())
    }

    async fn remove(
        &self,
        state: &AppState,
        job: ComputerId,
        index: usize,
    ) -> Result<bool, String> {
        self.change(state, |list| {
            let before = list.len();
            list.retain(|s| (s.job, s.index) != (job, index));
            list.len() != before
        })
        .await
    }
}

/// Retries every settlement at once each [`EVERY`], or sooner when one is added. It leaves
/// alone those of the job still running, whose own loop may yet record them.
pub(crate) async fn worker(state: Arc<AppState>) {
    let transfers = &state.transfers;
    tokio::select! {
        () = state.stop.cancelled() => (),
        () = async {
            loop {
                let running = transfers
                    .current
                    .borrow()
                    .as_ref()
                    .filter(|job| !job.done)
                    .map(|job| job.job);
                let due: Vec<_> = transfers
                    .settlements
                    .list
                    .borrow()
                    .iter()
                    .filter(|s| Some(s.job) != running)
                    .cloned()
                    .collect();
                join_all(due.into_iter().map(|s| attempt(&state, s))).await;
                tokio::select! {
                    () = sleep(EVERY) => (),
                    () = transfers.settlements.wake.notified() => (),
                }
            }
        } => (),
    }
}

async fn attempt(state: &AppState, settlement: Settlement) {
    let settlements = &state.transfers.settlements;
    let caller = person(settlement.device.clone());
    let pending = &settlement.pending;
    match finish(state, &caller, &settlement.to, &settlement.from, pending).await {
        Err(error) => {
            tracing::info!(job = %settlement.job, %error, "a transfer is still unsettled");
            settlements.list.send_modify(|list| {
                for s in list
                    .iter_mut()
                    .filter(|s| (s.job, s.index) == (settlement.job, settlement.index))
                {
                    s.error.clone_from(&error);
                }
            });
        }
        Ok(()) => match settlements
            .remove(state, settlement.job, settlement.index)
            .await
        {
            Ok(true) => resolve(state, &settlement, settlement.outcome.clone()).await,
            Ok(false) => (),
            Err(error) => tracing::warn!(%error, "cannot record a settled transfer"),
        },
    }
}

/// Shows `outcome` on the finished job that `settlement` came from, if it is still shown.
async fn resolve(state: &AppState, settlement: &Settlement, outcome: Outcome) {
    let transfers = &state.transfers;
    let _admit = transfers.admit.lock().await;
    let mut shown = None;
    transfers.current.send_if_modified(|current| match current {
        Some(job) if job.job == settlement.job && job.done => {
            job.items[settlement.index].result = Some(outcome);
            job.seq += 1;
            shown = Some(job.clone());
            true
        }
        _ => false,
    });
    if let Some(job) = shown {
        let journal = Journal {
            version: JOURNAL_VERSION,
            device: settlement.device.clone(),
            job,
            pending: None,
        };
        if let Err(error) = journal.save(state).await {
            tracing::warn!(%error, "cannot record a settled transfer in its journal");
        }
    }
}

pub(super) async fn abandon(
    State(state): State<Arc<AppState>>,
    Path((job, index)): Path<(ComputerId, usize)>,
) -> Result<Json<Value>, Refusal> {
    let transfers = &state.transfers;
    let settlement = transfers
        .settlements
        .list
        .borrow()
        .iter()
        .find(|s| (s.job, s.index) == (job, index))
        .cloned()
        .ok_or_else(|| Refusal(StatusCode::NOT_FOUND, NOT_LISTED.into()))?;
    if !transfers
        .settlements
        .remove(&state, job, index)
        .await
        .map_err(conflict)?
    {
        return Err(Refusal(StatusCode::NOT_FOUND, NOT_LISTED.into()));
    }
    let abandoned = Outcome::Failed {
        error: ABANDONED.into(),
    };
    resolve(&state, &settlement, abandoned).await;
    Ok(Json(transfers.overview()))
}
