//! Only a reviewed transfer may create a subscription. A home can queue new
//! versions for one, but cannot nominate another machine or another template.
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use caudra_computer::registry::TRANSFER_PROTOCOL;
use caudra_computer::registry::transfer::{ExportTicket, ImportTicket, Inventory, Review};
use caudra_storage::atomic_write;
use caudra_storage::computers::{Mirror, MirrorStatus, TemplateSource};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use super::{
    AppState, CHANGED, Caller, EXPORTS, IMPORTS, Job, MirrorPlan, Phase, Principal, Refusal, Relay,
    Remote, conflict, upgrade,
};
use crate::computers::relay::RelayError;
use crate::computers::transfer::MIRRORS;
use crate::devices::DeviceId;
use crate::node::SELF_NODE;

const DIRECTORY: &str = "computer-mirrors";
const JOURNAL_VERSION: u32 = 1;
const INTERVAL: Duration = Duration::from_secs(15);
const OFFLINE: &str = "The mirror machine is offline.";
const UNLINKED: &str = "This template is no longer mirrored here.";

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
    last_base: Option<String>,
    #[serde(skip)]
    progress: Option<(ComputerId, usize)>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    version: u32,
    export: ExportTicket,
    import: ComputerId,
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

pub(crate) async fn worker(state: Arc<AppState>) {
    tokio::select! {
        () = state.stop.cancelled() => (),
        () = async {
            loop {
                if let Err(error) = run(&state, Action::Sync).await {
                    tracing::warn!(%error,"cannot synchronize template mirrors");
                }
                sleep(INTERVAL).await;
            }
        } => (),
    }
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
        results.push(json!({"home":sub.home,"node":sub.to,"template":sub.template,"base":sub.last_base,"error":result.err()}));
    }
    Ok(json!({"mirrors":results}))
}

pub(super) async fn subscribe(
    state: &AppState,
    caller: &Caller,
    job: &Job,
    index: usize,
    plan: &MirrorPlan,
) -> Result<(), String> {
    let cancel = &job.cancel;
    let to = job.to.as_str();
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
            last_base: None,
            progress: None,
        });
    sub.progress = Some((job.job, index));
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
            return Err(upgrade(&from));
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
                target?
                    .post(MIRRORS, json!({"action":"detach","template":self.template}))
                    .await?;
            }
            if !home_gone {
                home?
                    .post(
                        MIRRORS,
                        json!({"action":"forget","template":self.template,"node":self.to}),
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
        let save =
            |mirror: Mirror| {
                home.post(MIRRORS,json!({
                "action":"save","template":series.id,"revision":series.revision,"mirror":mirror,
            }))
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
        let result = match target {
            Err(_) => {
                mirror.status = MirrorStatus::Offline;
                Err(OFFLINE.into())
            }
            Ok(target) => {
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
            return Err(upgrade(target.id));
        }
        if let Some(pending) = &self.pending
            && (!wanted.contains(&pending.version)
                || review
                    .versions
                    .iter()
                    .any(|s| s.template == template && s.version == pending.version))
        {
            self.pending = None;
            self.save(state)?;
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
            if self.pending.as_ref().is_none_or(|p| p.version != version) {
                let mut holds = target.read::<Inventory>(IMPORTS).await?.target_holds;
                holds.snapshots.retain(|d| {
                    review
                        .versions
                        .iter()
                        .any(|v| v.template == template && &v.digest == d)
                });
                let capture = json!({"protocol":TRANSFER_PROTOCOL,"template":template,"version":version,"target_holds":holds});
                let export: ExportTicket =
                    serde_json::from_value(home.post(EXPORTS, capture).await?).map_err(text)?;
                let ticket: ImportTicket =
                    serde_json::from_value(target.post(IMPORTS, json!(export.manifest)).await?)
                        .map_err(text)?;
                self.last_base = export.manifest.base.clone();
                self.pending = Some(Pending {
                    version,
                    export,
                    import: ticket.import,
                });
                self.save(state)?;
            }
            let pending = self.pending.as_ref().ok_or(CHANGED)?;
            let relay = Relay {
                source: home.node.as_ref(),
                export: pending.export.export,
                target: target.node.as_ref(),
                import: pending.import,
                caller: home.caller,
                #[cfg(test)]
                pause_send: None,
            };
            for part in &pending.export.manifest.parts {
                let progress = self.progress;
                let current = state.transfers.current.clone();
                let total = part.size;
                let result = relay
                    .copy_part(part, cancel, move |bytes, rate| {
                        if let Some((id, index)) = progress {
                            current.send_modify(|current| {
                                if let Some(job) = current
                                    && job.job == id
                                {
                                    job.items[index].phase = Phase::Sending { bytes, total, rate };
                                }
                            });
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
                        self.pending = None;
                        self.save(state)?;
                    }
                    return Err(text(error));
                }
            }
            let import = format!("{IMPORTS}/{}", pending.import);
            target
                .post(&format!("{import}/verify"), Value::Null)
                .await?;
            target
                .post(
                    MIRRORS,
                    json!({
                        "action":"install","import":pending.import,"home":self.home,
                        "name":self.name,"template":template,"version":version,
                    }),
                )
                .await?;
            let _ = target.delete(&import).await;
            let _ = home
                .delete(&format!("{EXPORTS}/{}", pending.export.export))
                .await;
            self.pending = None;
            self.save(state)?;
            review = target.read(EXPORTS).await?;
        }
        target.post(MIRRORS,json!({"action":"reconcile","template":template,"current":current,"published":published})).await?;
        if mirror.restart.is_some()
            && let Some(version) = current
        {
            target
                .post(
                    MIRRORS,
                    json!({"action":"restart","template":template,"version":version}),
                )
                .await?;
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
}
