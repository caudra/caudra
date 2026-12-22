use std::collections::VecDeque;
use std::time::Duration;

use caudra_storage::computers::{
    ComputerKind, ComputerStoreError, ReviewedFollower, TemplateSource,
};
use caudra_storage::id::ComputerId;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use super::guest::root_script;
use super::{
    BusyRun, Computer, Computers, NetworkDevice, RegistryError, gone, runtime, until_cancelled,
};
#[cfg(debug_assertions)]
use crate::backend::Command;
use crate::backend::{BackendError, Cancel, ExecEvent, ExecRun, ExecSpec};
use crate::firewall::{Mode, Policy, package_mirrors};

pub(super) const SCRIPT: &str = include_str!("../../../computer-images/update-system.sh");
pub(super) const ARGV0: &str = "caudra-update";
pub const CHECK: &str = "check";
pub const DIRECT: &str = "direct";
pub(super) const MIRRORS: &str = "mirrors";
pub(super) const UNSUPPORTED_EXIT: i32 = 3;
pub(super) const UNCHANGED_EXIT: i32 = 4;
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const MAX_LINE: usize = 4096;
const KEPT_LINES: usize = 3;
const PUBLISH_NOTES: &str = "Package updates";
pub(super) const TEMPORARY: &str = "temporary computers are not updated";
pub(super) const NO_NETWORK: &str = "it has no network";
const NO_TEMPLATE: &str = "its template is missing";
pub(super) const FOLLOWER_CHANGED: &str =
    "it started again since you agreed, so it was left as it is";
const FOLLOWER_STOPPED: &str =
    "it stopped since you agreed; it gets the new version when it next starts";
const VERSION_CHANGED: &str = "its template no longer uses the version you agreed to";
pub(super) const UNSUPPORTED: &str = "its system uses none of apt, dnf, apk and pacman";
pub(super) const MIRRORS_BLOCKED: &str =
    "its firewall blocks its package mirrors. Allow them first";

/// The command an update runs as root in `mode`, which fake backends answer in tests.
#[cfg(debug_assertions)]
pub fn update_command(mode: &str) -> Command {
    root_script(SCRIPT, &[ARGV0, mode]).command
}

/// A computer an update upgrades: an independent one, or a template's draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTarget {
    pub id: ComputerId,
    pub name: String,
    /// Whether it is a template's draft, whose upgrade becomes the template's next version.
    pub template: bool,
    pub running: bool,
    /// The linked computers chosen that get this template's update.
    pub linked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSkip {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePlan {
    pub targets: Vec<UpdateTarget>,
    pub skipped: Vec<UpdateSkip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote: Vec<MirrorUpdate>,
}

/// What became of a follower a person agreed to restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowerRestart {
    pub id: ComputerId,
    pub name: String,
    #[serde(flatten)]
    pub outcome: RestartOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RestartOutcome {
    Restarted,
    Skipped { reason: String },
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorUpdate {
    pub home_node: String,
    pub template: ComputerId,
    pub linked: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    Waiting,
    Starting,
    Upgrading,
    Stopping,
    Sealing,
    Previewing,
    Publishing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateProgress {
    pub phase: UpdatePhase,
    /// The last line the upgrade wrote.
    pub line: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateReport {
    Progress(UpdateProgress),
    Finished(UpdateResult),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum UpdateResult {
    Updated,
    UpToDate,
    /// The template's upgraded draft became this version.
    Published {
        version: u32,
    },
    /// The draft was running, so it stays running upgraded and no version was published.
    Unpublished,
    Skipped {
        reason: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
}

type Report<'a> = &'a (dyn Fn(UpdateProgress) + Send + Sync);

enum Upgrade {
    Changed,
    Unchanged,
    Skipped(&'static str),
}

#[derive(Default)]
struct Output {
    code: Option<i32>,
    partial: Vec<u8>,
    lines: VecDeque<String>,
}

impl Output {
    fn push(&mut self, chunk: &[u8], report: &(dyn Fn(String) + Send + Sync)) {
        for &byte in chunk {
            match byte {
                b'\n' | b'\r' => self.end_line(report),
                _ if self.partial.len() < MAX_LINE => self.partial.push(byte),
                _ => {}
            }
        }
    }

    fn end_line(&mut self, report: &(dyn Fn(String) + Send + Sync)) {
        let line = String::from_utf8_lossy(&self.partial).trim().to_owned();
        self.partial.clear();
        if line.is_empty() {
            return;
        }
        if self.lines.len() == KEPT_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line.clone());
        report(line);
    }

    fn failure(&self) -> RegistryError {
        let code = self.code.map_or_else(
            || "no exit code".to_owned(),
            |code| format!("exit code {code}"),
        );
        let last = self
            .lines
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        RegistryError::Invalid(format!("The package upgrade failed ({code}). {last}"))
    }
}

impl Computers {
    /// What updating computers `names`, else every computer, upgrades and skips. A linked
    /// computer stands for its template.
    pub async fn plan_update(&self, names: Option<&[String]>) -> Result<UpdatePlan, RegistryError> {
        let listed = self.list().await?;
        let chosen: Vec<&Computer> = match names {
            None => listed.iter().collect(),
            Some(names) => names
                .iter()
                .map(|name| {
                    listed
                        .iter()
                        .find(|computer| &computer.record.name == name)
                        .ok_or_else(|| ComputerStoreError::Unknown(name.clone()))
                })
                .collect::<Result<_, _>>()?,
        };
        self.plan_chosen(&listed, chosen).await
    }

    /// [`Self::plan_update`] for computers named by ID, which a rename cannot redirect.
    pub async fn plan_update_ids(&self, ids: &[ComputerId]) -> Result<UpdatePlan, RegistryError> {
        let listed = self.list().await?;
        let chosen = ids
            .iter()
            .map(|id| {
                listed
                    .iter()
                    .find(|computer| computer.record.id == *id)
                    .ok_or_else(|| ComputerStoreError::Unknown(id.to_string()))
            })
            .collect::<Result<_, _>>()?;
        self.plan_chosen(&listed, chosen).await
    }

    async fn plan_chosen(
        &self,
        listed: &[Computer],
        chosen: Vec<&Computer>,
    ) -> Result<UpdatePlan, RegistryError> {
        let mut plan = UpdatePlan::default();
        for computer in chosen {
            let name = &computer.record.name;
            let (upgraded, linked) = match computer.lifecycle.kind {
                ComputerKind::Disposable => {
                    plan.skip(name, TEMPORARY);
                    continue;
                }
                ComputerKind::Linked => {
                    let template = computer.lifecycle.template;
                    match listed
                        .iter()
                        .find(|draft| Some(draft.record.id) == template)
                    {
                        Some(draft) => (draft, Some(name)),
                        None => {
                            if let Some(id) = template
                                && let TemplateSource::Mirror {
                                    home_node,
                                    home_template_id,
                                    ..
                                } = self.template(id).await?.source
                            {
                                if let Some(target) = plan.remote.iter_mut().find(|t| {
                                    t.template == home_template_id && t.home_node == home_node
                                }) {
                                    target.linked.push(name.clone());
                                } else {
                                    plan.remote.push(MirrorUpdate {
                                        home_node,
                                        template: home_template_id,
                                        linked: vec![name.clone()],
                                    });
                                }
                                continue;
                            }
                            plan.skip(name, NO_TEMPLATE);
                            continue;
                        }
                    }
                }
                ComputerKind::Draft | ComputerKind::Independent => (computer, None),
            };
            if matches!(upgraded.network_device(), NetworkDevice::None) {
                plan.skip(name, NO_NETWORK);
                continue;
            }
            let id = upgraded.record.id;
            let index = match plan.targets.iter().position(|target| target.id == id) {
                Some(index) => index,
                None => {
                    plan.targets.push(UpdateTarget {
                        id,
                        name: upgraded.record.name.clone(),
                        template: upgraded.lifecycle.kind == ComputerKind::Draft,
                        running: upgraded.state.is_some_and(|state| state.is_up()),
                        linked: Vec::new(),
                    });
                    plan.targets.len() - 1
                }
            };
            if let Some(linked) = linked {
                plan.targets[index].linked.push(linked.clone());
            }
        }
        Ok(plan)
    }

    /// Updates `targets` side by side, a stopped one only while `[computers] max_running`
    /// leaves room to start it. `report` hears each target's progress and result by its index.
    pub async fn update_all(
        &self,
        targets: &[UpdateTarget],
        report: &(dyn Fn(usize, UpdateReport) + Send + Sync),
        cancel: &Cancel,
    ) -> Vec<UpdateResult> {
        let slots = Semaphore::new(self.free_slots().await.clamp(1, targets.len().max(1)));
        join_all(targets.iter().enumerate().map(|(index, target)| {
            let slots = &slots;
            async move {
                let item = |progress| report(index, UpdateReport::Progress(progress));
                let slot = if target.running {
                    Some(None)
                } else if let Ok(permit) = slots.try_acquire() {
                    Some(Some(permit))
                } else {
                    item(UpdateProgress::of(UpdatePhase::Waiting));
                    until_cancelled(cancel, slots.acquire())
                        .await
                        .and_then(Result::ok)
                        .map(Some)
                };
                let result = match slot {
                    Some(_permit) => self.update(target, &item, cancel).await,
                    None => UpdateResult::Cancelled,
                };
                report(index, UpdateReport::Finished(result.clone()));
                result
            }
        }))
        .await
    }

    /// Starts `target` when it is stopped, upgrades its packages as root, and stops it again.
    /// An upgraded template draft that was stopped becomes the template's next version.
    pub async fn update(
        &self,
        target: &UpdateTarget,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> UpdateResult {
        match self.update_checked(target, report, cancel).await {
            Ok(result) => result,
            Err(RegistryError::Cancelled(_)) => UpdateResult::Cancelled,
            Err(error) => UpdateResult::Failed {
                error: error.to_string(),
            },
        }
    }

    async fn update_checked(
        &self,
        target: &UpdateTarget,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<UpdateResult, RegistryError> {
        let computer = self.get(&target.name).await?;
        if computer.record.id != target.id {
            return Err(RegistryError::Replaced(target.name.clone()));
        }
        if cancel.is_cancelled() {
            return Err(RegistryError::Cancelled(target.name.clone()));
        }
        let up = computer.state.is_some_and(|state| state.is_up());
        if !up {
            report(UpdateProgress::of(UpdatePhase::Starting));
            self.start(&target.name, Some(&target.id)).await?;
        }
        let boot = self.lifecycle(target.id).await?.boot;
        let upgraded = self.upgrade(target, boot, report, cancel).await;
        if up {
            return Ok(match upgraded? {
                Upgrade::Changed if target.template => UpdateResult::Unpublished,
                upgrade => upgrade.into(),
            });
        }
        report(UpdateProgress::of(UpdatePhase::Stopping));
        let stopped = self
            .stop_at(&target.name, Some(&target.id), Some(boot))
            .await;
        let upgraded = upgraded?;
        stopped?;
        match upgraded {
            Upgrade::Changed if target.template => {
                let version = self.publish_update(target.id, report).await?;
                Ok(UpdateResult::Published { version })
            }
            upgrade => Ok(upgrade.into()),
        }
    }

    async fn upgrade(
        &self,
        target: &UpdateTarget,
        boot: u64,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<Upgrade, RegistryError> {
        report(UpdateProgress::of(UpdatePhase::Upgrading));
        let check = self
            .run_update(target, boot, CHECK, cancel, &|_| {})
            .await?;
        match check.code {
            Some(0) => {}
            Some(UNSUPPORTED_EXIT) => return Ok(Upgrade::Skipped(UNSUPPORTED)),
            _ => return Err(check.failure()),
        }
        let restricted = match self.stored_firewall(target.id).await? {
            Some(saved) => Policy::parse(&saved.policy)?.mode != Mode::Internet,
            None => false,
        };
        let saved = if restricted {
            let os_id = check.lines.back().map_or("", String::as_str);
            let Some(mirrors) = package_mirrors(os_id) else {
                return Ok(Upgrade::Skipped(MIRRORS_BLOCKED));
            };
            self.open_mirrors(target.id, boot, mirrors).await?
        } else {
            None
        };
        let access = if saved.is_some() { MIRRORS } else { DIRECT };
        let lines = |line| {
            report(UpdateProgress {
                phase: UpdatePhase::Upgrading,
                line: Some(line),
            });
        };
        let run = self.run_update(target, boot, access, cancel, &lines).await;
        if let Some(saved) = saved {
            self.restore_firewall(target.id, boot, saved).await?;
        }
        let run = run?;
        match run.code {
            Some(0) => Ok(Upgrade::Changed),
            Some(UNCHANGED_EXIT) => Ok(Upgrade::Unchanged),
            _ => Err(run.failure()),
        }
    }

    async fn run_update(
        &self,
        target: &UpdateTarget,
        boot: u64,
        mode: &str,
        cancel: &Cancel,
        report: &(dyn Fn(String) + Send + Sync),
    ) -> Result<Output, RegistryError> {
        let mut spec = root_script(SCRIPT, &[ARGV0, mode]);
        spec.timeout = Some(UPGRADE_TIMEOUT);
        let mut run = self
            .exec_root(&target.name, &target.id, boot, &spec)
            .await?;
        let mut output = Output::default();
        let drained = until_cancelled(cancel, async {
            while let Some(event) = run.next().await? {
                match event {
                    ExecEvent::Stdout(chunk) | ExecEvent::Stderr(chunk) => {
                        output.push(&chunk, report);
                    }
                    ExecEvent::Exited(code) => output.code = Some(code),
                }
            }
            Ok::<_, BackendError>(())
        })
        .await;
        match drained {
            Some(drained) => drained.map_err(gone(&target.name))?,
            None => {
                run.kill().await.map_err(gone(&target.name))?;
                return Err(RegistryError::Cancelled(target.name.clone()));
            }
        }
        output.end_line(report);
        Ok(output)
    }

    /// Runs `spec` as root in computer `name` while it runs boot `boot`, whatever its
    /// administrator access, as Caudra runs its own boot steps.
    async fn exec_root(
        &self,
        name: &str,
        expected: &ComputerId,
        boot: u64,
        spec: &ExecSpec,
    ) -> Result<Box<dyn ExecRun>, RegistryError> {
        let in_use = self.in_use(name);
        let _removal = self.removal.read().await;
        let (record, _access) = self.access(name, Some(expected)).await?;
        let state = self.ready_at(&record, Some(boot)).await?;
        let run = self
            .backend
            .exec(&runtime(&record, &state), spec)
            .await
            .map_err(gone(name))?;
        Ok(Box::new(BusyRun {
            run,
            _in_use: in_use,
        }))
    }

    async fn publish_update(
        &self,
        template: ComputerId,
        report: Report<'_>,
    ) -> Result<u32, RegistryError> {
        report(UpdateProgress::of(UpdatePhase::Sealing));
        let revision = self.template(template).await?.revision;
        let system = self.seal_template(template, revision).await?;
        report(UpdateProgress::of(UpdatePhase::Previewing));
        let revision = self.template(template).await?.revision;
        let preview = self.preview_template(template, revision, system).await?;
        self.remove(&preview.record.name, true, Some(&preview.record.id))
            .await?;
        report(UpdateProgress::of(UpdatePhase::Publishing));
        let revision = self.template(template).await?.revision;
        self.publish_template(template, revision, system, PUBLISH_NOTES.to_owned())
            .await
    }

    async fn free_slots(&self) -> usize {
        let running = self.backend.list().await.map_or(0, |listed| {
            listed.iter().filter(|info| info.state.is_up()).count()
        });
        usize::try_from(self.config.max_running)
            .unwrap_or(usize::MAX)
            .saturating_sub(running)
    }

    /// The linked computers that follow template `template`'s current version, which a restart
    /// moves to its latest.
    pub async fn followers(&self, template: ComputerId) -> Result<Vec<Computer>, RegistryError> {
        Ok(self
            .list()
            .await?
            .into_iter()
            .filter(|computer| {
                computer.lifecycle.kind == ComputerKind::Linked
                    && computer.lifecycle.template == Some(template)
                    && computer.lifecycle.pinned.is_none()
            })
            .collect())
    }

    /// Restarts each running follower of template `template`, so it runs the latest version.
    /// Each one's name and how its restart went.
    pub async fn restart_followers(
        &self,
        template: ComputerId,
    ) -> Result<Vec<FollowerRestart>, RegistryError> {
        let mut restarted = Vec::new();
        for follower in self.followers(template).await? {
            if follower.state.is_some_and(|state| state.is_up()) {
                let outcome = match self
                    .restart(follower.record.id, follower.lifecycle.boot)
                    .await
                {
                    Ok(()) => RestartOutcome::Restarted,
                    Err(error) => RestartOutcome::Failed {
                        error: error.to_string(),
                    },
                };
                restarted.push(FollowerRestart {
                    id: follower.record.id,
                    name: follower.record.name,
                    outcome,
                });
            }
        }
        Ok(restarted)
    }

    /// Restarts each follower a person reviewed, so it runs `version`, unless it booted or
    /// stopped since, or the template no longer follows `version`.
    pub async fn restart_reviewed(
        &self,
        template: ComputerId,
        version: u32,
        reviewed: &[ReviewedFollower],
    ) -> Result<Vec<FollowerRestart>, RegistryError> {
        let current = self.template(template).await?.current;
        let mut outcomes = Vec::new();
        for follower in self.followers(template).await? {
            let Some(approved) = reviewed.iter().find(|r| r.id == follower.record.id) else {
                continue;
            };
            let skip = |reason: &str| RestartOutcome::Skipped {
                reason: reason.to_owned(),
            };
            let outcome = if follower.lifecycle.boot != approved.boot {
                skip(FOLLOWER_CHANGED)
            } else if !follower.state.is_some_and(|state| state.is_up()) {
                skip(FOLLOWER_STOPPED)
            } else if current != Some(version) {
                skip(VERSION_CHANGED)
            } else {
                match self.restart(follower.record.id, approved.boot).await {
                    Ok(()) => RestartOutcome::Restarted,
                    Err(error) => RestartOutcome::Failed {
                        error: error.to_string(),
                    },
                }
            };
            outcomes.push(FollowerRestart {
                id: follower.record.id,
                name: follower.record.name,
                outcome,
            });
        }
        Ok(outcomes)
    }

    /// Stops computer `id` when it still runs boot `boot`, then starts it again.
    pub async fn restart(&self, id: ComputerId, boot: u64) -> Result<(), RegistryError> {
        let record = self.record_of(id).await?;
        self.stop_at(&record.name, Some(&id), Some(boot)).await?;
        self.start(&record.name, Some(&id)).await
    }
}

impl UpdatePlan {
    fn skip(&mut self, name: &str, reason: &str) {
        self.skipped.push(UpdateSkip {
            name: name.to_owned(),
            reason: reason.to_owned(),
        });
    }
}

impl UpdateProgress {
    fn of(phase: UpdatePhase) -> Self {
        Self { phase, line: None }
    }
}

impl From<Upgrade> for UpdateResult {
    fn from(upgrade: Upgrade) -> Self {
        match upgrade {
            Upgrade::Changed => Self::Updated,
            Upgrade::Unchanged => Self::UpToDate,
            Upgrade::Skipped(reason) => Self::Skipped {
                reason: reason.to_owned(),
            },
        }
    }
}
