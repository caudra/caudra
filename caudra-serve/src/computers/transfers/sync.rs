//! Only a reviewed transfer may create a subscription. A home can queue new
//! versions for one, but cannot nominate another machine or another template.
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use caudra_computer::registry::transfer::{
    ExportManifest, ExportTicket, ImportTicket, Inventory, Review,
};
use caudra_computer::registry::{FollowerRestart, TRANSFER_PROTOCOL};
use caudra_storage::atomic_write;
use caudra_storage::computers::{Mirror, MirrorStatus, TemplateSource};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use super::{
    AppState, CANCELLED, CHANGED, Caller, EXPORTS, IMPORTS, MirrorPlan, Phase, Principal, Refusal,
    Relay, Remote, conflict, report, upgrade,
};
use crate::computers::relay::RelayError;
use crate::computers::transfer::MIRRORS;
use crate::devices::DeviceId;
use crate::node::SELF_NODE;

const DIRECTORY: &str = "computer-mirrors";
const JOURNAL_VERSION: u32 = 2;
const INTERVAL: Duration = Duration::from_secs(15);
const OFFLINE: &str = "The mirror machine is offline.";
const UNLINKED: &str = "This template is no longer mirrored here.";
const DETACH: &str = "detach";
const FORGET: &str = "forget";
const SAVE: &str = "save";
const INSTALL: &str = "install";
const RECONCILE: &str = "reconcile";
const RESTART: &str = "restart";

#[derive(Serialize, Deserialize)]
struct Subscription {
    version: u32,
    id: ComputerId,
    device: Option<DeviceId>,
    home: String,
    to: String,
    template: ComputerId,
    name: String,
    requested: Vec<u32>,
    pending: Option<Pending>,
    stopping: bool,
    managed: bool,
    /// What the last reviewed restart did to each follower on the mirror machine.
    restarted: Vec<FollowerRestart>,
    #[serde(skip)]
    progress: Option<(ComputerId, usize)>,
}

/// The hub names both stages before asking for them, so a lost reply leaves nothing it
/// cannot find and delete.
#[derive(Serialize, Deserialize)]
struct Pending {
    version: u32,
    export: ComputerId,
    import: ComputerId,
    manifest: Option<ExportManifest>,
    imported: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Action {
    Sync,
    Stop {
        home: String,
        template: ComputerId,
        node: String,
    },
}

fn text(error: impl ToString) -> String {
    error.to_string()
}

fn subscriptions(state: &AppState) -> Result<Vec<Subscription>, String> {
    let files = match fs::read_dir(state.state_dir.path().join(DIRECTORY)) {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(text(e)),
    };
    let mut list = Vec::new();
    for file in files {
        let file = file.map_err(text)?;
        let Ok(id) = file.file_name().to_string_lossy().parse::<ComputerId>() else {
            continue;
        };
        let sub: Subscription =
            serde_json::from_slice(&fs::read(file.path()).map_err(text)?).map_err(text)?;
        if sub.id != id || sub.version != JOURNAL_VERSION {
            return Err("This version of Caudra cannot read the mirror journal.".into());
        }
        list.push(sub);
    }
    Ok(list)
}

pub(super) async fn apply(
    State(state): State<Arc<AppState>>,
    Json(action): Json<Action>,
) -> Result<Json<Value>, Refusal> {
    run(&state, action).await.map(Json).map_err(conflict)
}

/// Synchronizes every [`INTERVAL`], or sooner when [`wake`] asks, and keeps the last
/// results for status readers that must not wait on a slow machine.
pub(crate) async fn worker(state: Arc<AppState>) {
    let transfers = &state.transfers;
    tokio::select! {
        () = state.stop.cancelled() => (),
        () = async {
            loop {
                match run(&state, Action::Sync).await {
                    Ok(mut results) => {
                        transfers.mirrors.send_replace(results["mirrors"].take());
                    }
                    Err(error) => tracing::warn!(%error, "cannot synchronize template mirrors"),
                }
                tokio::select! {
                    () = sleep(INTERVAL) => (),
                    () = transfers.wake_sync.notified() => (),
                }
            }
        } => (),
    }
}

pub(super) fn wake(state: &AppState) -> Value {
    state.transfers.wake_sync.notify_one();
    state.transfers.mirrors.borrow().clone()
}

pub(super) fn routes(state: &AppState) -> Result<Vec<(String, ComputerId, String)>, String> {
    Ok(subscriptions(state)?
        .into_iter()
        .filter(|s| !s.stopping)
        .map(|s| (s.home, s.template, s.to))
        .collect())
}

pub(super) async fn run(state: &AppState, action: Action) -> Result<Value, String> {
    let _stream = state.transfers.stream.lock().await;
    let mut results = Vec::new();
    for mut sub in subscriptions(state)? {
        if let Action::Stop {
            home,
            template,
            node,
        } = &action
        {
            if home != &sub.home || *template != sub.template || node != &sub.to {
                continue;
            }
            sub.stopping = true;
            sub.save(state)?;
        }
        let result = sub.sync(state, &state.stop).await;
        results.push(json!({
            "home":sub.home,"node":sub.to,"template":sub.template,
            "restarted":sub.restarted,"error":result.err(),
        }));
    }
    Ok(json!({"mirrors":results}))
}

/// `progress` names the job and the row that shows this mirror's install.
pub(super) async fn subscribe(
    state: &AppState,
    caller: &Caller,
    to: &str,
    progress: (ComputerId, usize),
    plan: &MirrorPlan,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut sub = subscriptions(state)?
        .into_iter()
        .find(|s| s.home == plan.home && s.to == to && s.template == plan.template)
        .unwrap_or_else(|| Subscription {
            version: JOURNAL_VERSION,
            id: ComputerId::generate(),
            device: match &caller.principal {
                Some(Principal::Device(id)) => Some(id.clone()),
                _ => None,
            },
            home: plan.home.clone(),
            to: to.into(),
            template: plan.template,
            name: plan.name.clone(),
            requested: Vec::new(),
            pending: None,
            stopping: false,
            managed: false,
            restarted: Vec::new(),
            progress: None,
        });
    sub.progress = Some(progress);
    sub.requested.extend(&plan.versions);
    sub.requested.sort_unstable();
    sub.requested.dedup();
    fs::create_dir_all(state.state_dir.path().join(DIRECTORY)).map_err(text)?;
    sub.save(state)?;
    let result = sub.sync(state, cancel).await;
    if cancel.is_cancelled() && !plan.existing {
        sub.stopping = true;
        sub.save(state)?;
        let _ = sub.sync(state, &state.stop).await;
    }
    result
}

impl Subscription {
    fn path(&self, state: &AppState) -> PathBuf {
        state
            .state_dir
            .path()
            .join(DIRECTORY)
            .join(self.id.to_string())
    }
    fn save(&self, state: &AppState) -> Result<(), String> {
        atomic_write(&self.path(state), &serde_json::to_vec(self).map_err(text)?).map_err(text)
    }

    async fn sync(&mut self, state: &AppState, cancel: &CancellationToken) -> Result<(), String> {
        let caller = Caller {
            principal: Some(
                self.device
                    .clone()
                    .map_or(Principal::Cli, Principal::Device),
            ),
            same_origin: true,
            session: None,
        };
        let links = state
            .nodes
            .links()
            .map_err(|_| OFFLINE)?
            .views()
            .await
            .map_err(text)?;
        let view = |id: &str| links.iter().find(|v| v.id == id && v.revoked_at.is_none());
        let gone = |id: &str| id != SELF_NODE && view(id).is_none();
        let home_gone = gone(&self.home);
        let target_gone = gone(&self.to);
        if let Some(target) = view(&self.to)
            && target.online
        {
            if self.managed && !target.managed {
                self.stopping = true;
            }
            if target.managed && !self.managed {
                self.managed = true;
                self.save(state)?;
            }
        }
        let from = self.home.clone();
        let to = self.to.clone();
        let home = Remote::connect(state, &caller, &from).await;
        let target = Remote::connect(state, &caller, &to).await;
        let review = if home_gone {
            None
        } else {
            Some(
                home.as_ref()
                    .map_err(Clone::clone)?
                    .read::<Review>(EXPORTS)
                    .await?,
            )
        };
        if review
            .as_ref()
            .is_some_and(|r| r.mirror_protocol != TRANSFER_PROTOCOL)
        {
            return Err(upgrade(
                home.as_ref().map_or(from.as_str(), |h| h.label.as_str()),
            ));
        }
        let series = review.as_ref().and_then(|r| {
            r.templates
                .iter()
                .find(|t| t.id == self.template && t.source == TemplateSource::Local)
        });
        let previous = review
            .as_ref()
            .and_then(|r| r.mirrors.get(&self.template))
            .and_then(|list| list.iter().find(|m| m.node == self.to));
        if self.stopping || series.is_none() || target_gone || previous.is_some_and(|m| m.stopping)
        {
            self.stopping = true;
            self.save(state)?;
            if !target_gone {
                let target = target?;
                if let Ok(home) = &home {
                    self.discard(state, home, &target).await?;
                }
                target
                    .post(MIRRORS, json!({"action":DETACH,"template":self.template}))
                    .await?;
            }
            if !home_gone {
                home?
                    .post(
                        MIRRORS,
                        json!({"action":FORGET,"template":self.template,"node":self.to}),
                    )
                    .await?;
            }
            fs::remove_file(self.path(state)).map_err(text)?;
            return Ok(());
        }
        let home = home?;
        let source = review.as_ref().ok_or(UNLINKED)?;
        let series = series.ok_or(UNLINKED)?;
        let mut mirror = previous.cloned().unwrap_or_else(|| Mirror {
            node: self.to.clone(),
            versions: Vec::new(),
            synced: None,
            status: MirrorStatus::Syncing,
            pending: Vec::new(),
            stopping: false,
            restart: None,
        });
        let save = |mirror: Mirror| {
            home.post(
                MIRRORS,
                json!({
                    "action":SAVE,"template":series.id,"revision":series.revision,"mirror":mirror,
                }),
            )
        };
        if previous.is_none() {
            save(mirror.clone()).await?;
        }
        if target.is_ok()
            && mirror.status == MirrorStatus::Synced
            && self.requested.is_empty()
            && self.pending.is_none()
            && mirror.versions.iter().all(|version| {
                source
                    .versions
                    .iter()
                    .any(|s| s.template == self.template && s.version == *version)
            })
        {
            return Ok(());
        }
        let online = to == SELF_NODE || view(&to).is_some_and(|v| v.online);
        let result = match target {
            Err(_) if !online => {
                mirror.status = MirrorStatus::Offline;
                Err(OFFLINE.into())
            }
            Err(error) => {
                mirror.status = MirrorStatus::Failed {
                    error: error.clone(),
                };
                Err(error)
            }
            Ok(target) => {
                if mirror.status != MirrorStatus::Syncing {
                    mirror.status = MirrorStatus::Syncing;
                    save(mirror.clone()).await?;
                }
                let result = self
                    .install(state, &home, &target, source, &mut mirror, cancel)
                    .await;
                mirror.status = match &result {
                    Ok(()) => MirrorStatus::Synced,
                    Err(error) => MirrorStatus::Failed {
                        error: error.clone(),
                    },
                };
                result
            }
        };
        if previous != Some(&mirror) {
            save(mirror).await?;
        }
        if result.is_ok() && !self.requested.is_empty() {
            self.requested.clear();
            self.save(state)?;
        }
        result
    }

    async fn install(
        &mut self,
        state: &AppState,
        home: &Remote<'_>,
        target: &Remote<'_>,
        source: &Review,
        mirror: &mut Mirror,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let template = self.template;
        let current = source
            .templates
            .iter()
            .find(|t| t.id == template)
            .and_then(|t| t.current);
        let published: Vec<_> = source
            .versions
            .iter()
            .filter(|s| s.template == template)
            .map(|s| s.version)
            .collect();
        let mut wanted = self.requested.clone();
        wanted.extend(mirror.pending.iter().filter(|v| published.contains(v)));
        wanted.sort_unstable();
        wanted.dedup();
        let mut review: Review = target.read(EXPORTS).await?;
        if review.mirror_protocol != TRANSFER_PROTOCOL {
            return Err(upgrade(&target.label));
        }
        if let Some(pending) = &self.pending
            && (!wanted.contains(&pending.version)
                || pending.manifest.is_none()
                || review
                    .versions
                    .iter()
                    .any(|s| s.template == template && s.version == pending.version))
        {
            self.discard(state, home, target).await?;
        }
        for version in wanted {
            if !published.contains(&version) {
                return Err(CHANGED.into());
            }
            if review
                .versions
                .iter()
                .any(|v| v.template == template && v.version == version)
            {
                continue;
            }
            if self.pending.as_ref().is_some_and(|p| p.version != version) {
                self.discard(state, home, target).await?;
            }
            if self.pending.is_none() {
                self.pending = Some(Pending {
                    version,
                    export: ComputerId::generate(),
                    import: ComputerId::generate(),
                    manifest: None,
                    imported: false,
                });
                self.save(state)?;
                let holds = target.read::<Inventory>(IMPORTS).await?.target_holds;
                let stage = self.pending.as_ref().ok_or(CHANGED)?.export;
                let capture = json!({
                    "protocol":TRANSFER_PROTOCOL,"template":template,"version":version,
                    "target_holds":holds,"stage":stage,
                });
                let reply = tokio::select! {
                    reply = home.post(EXPORTS, capture) => reply?,
                    () = cancel.cancelled() => {
                        self.discard(state, home, target).await?;
                        return Err(CANCELLED.into());
                    }
                };
                let export: ExportTicket = serde_json::from_value(reply).map_err(text)?;
                self.pending.as_mut().ok_or(CHANGED)?.manifest = Some(export.manifest);
                self.save(state)?;
            }
            let pending = self.pending.as_mut().ok_or(CHANGED)?;
            let manifest = pending.manifest.clone().ok_or(CHANGED)?;
            if !pending.imported {
                target
                    .delete(&format!("{IMPORTS}/{}", pending.import))
                    .await?;
                let ticket: ImportTicket = serde_json::from_value(
                    target
                        .post(IMPORTS, json!({"manifest":manifest,"stage":pending.import}))
                        .await?,
                )
                .map_err(text)?;
                if ticket.import != pending.import {
                    return Err(CHANGED.into());
                }
                pending.imported = true;
                self.save(state)?;
            }
            let pending = self.pending.as_ref().ok_or(CHANGED)?;
            let relay = Relay {
                source: home.node.as_ref(),
                export: pending.export,
                target: target.node.as_ref(),
                import: pending.import,
                caller: home.caller,
                #[cfg(test)]
                pause_send: None,
                #[cfg(test)]
                truncate: None,
            };
            let total = manifest.parts.iter().map(|part| part.size).sum::<u64>();
            let mut previous = 0;
            for part in &manifest.parts {
                let current = state.transfers.current.clone();
                let progress = self.progress;
                let result = relay
                    .copy_part(part, cancel, move |bytes, rate| {
                        if let Some((job, index)) = progress {
                            let bytes = previous + bytes;
                            report(&current, job, index, Phase::Sending { bytes, total, rate });
                        }
                    })
                    .await;
                if let Err(error) = result {
                    // The node expires an unregistered stage after a day. Keep offsets
                    // on a lost link, but recapture if a node has discarded its files.
                    if matches!(
                        error,
                        RelayError::Source(StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
                            | RelayError::Target(StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
                    ) {
                        self.discard(state, home, target).await?;
                    }
                    return Err(text(error));
                }
                previous += part.size;
            }
            let import = format!("{IMPORTS}/{}", pending.import);
            target
                .post(&format!("{import}/verify"), Value::Null)
                .await?;
            target
                .post(
                    MIRRORS,
                    json!({
                        "action":INSTALL,"import":pending.import,"home":self.home,
                        "home_label":home.label,"name":self.name,"template":template,"version":version,
                    }),
                )
                .await?;
            self.discard(state, home, target).await?;
            review = target.read(EXPORTS).await?;
        }
        target
            .post(
                MIRRORS,
                json!({
                    "action":RECONCILE,"template":template,"current":current,"published":published,
                }),
            )
            .await?;
        if let Some(restart) = &mirror.restart
            && published.contains(&restart.version)
        {
            let reply = target
                .post(
                    MIRRORS,
                    json!({
                        "action":RESTART,"template":template,"version":restart.version,
                        "followers":restart.followers,
                    }),
                )
                .await?;
            self.restarted = serde_json::from_value(reply["restarted"].clone()).map_err(text)?;
            self.save(state)?;
        }
        let actual: Review = target.read(EXPORTS).await?;
        mirror.versions = actual
            .versions
            .iter()
            .filter(|s| s.template == template)
            .map(|s| s.version)
            .collect();
        mirror.versions.sort_unstable();
        mirror.synced = mirror.versions.last().copied();
        mirror.pending.clear();
        mirror.restart = None;
        Ok(())
    }

    /// Deletes both stages before forgetting them, so nothing is left for expiry to find.
    async fn discard(
        &mut self,
        state: &AppState,
        home: &Remote<'_>,
        target: &Remote<'_>,
    ) -> Result<(), String> {
        let Some(pending) = &self.pending else {
            return Ok(());
        };
        target
            .delete(&format!("{IMPORTS}/{}", pending.import))
            .await?;
        home.delete(&format!("{EXPORTS}/{}", pending.export))
            .await?;
        self.pending = None;
        self.save(state)
    }
}
