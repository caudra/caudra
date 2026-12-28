use std::collections::VecDeque;
use std::future::pending;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use caudra_link::control::ComputerBinding;
use caudra_link::{ComputerInvitation, NodeId};
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    BootPurpose, ComputerKind, ComputerNode, ComputerRecord, ComputerStoreError, Firewall,
    Lifecycle, LifecycleError, ReviewedFollower, TemplateSource,
};
use caudra_storage::id::ComputerId;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};

use super::guest::root_script;
use super::network::FIREWALL;
use super::nodes::NodeUpdate;
use super::{
    BusyRun, Computer, ComputerState, Computers, NO_ROOM, NetworkDevice, NodeWork, OperationLock,
    RegistryError, gone, runtime, until_cancelled,
};
#[cfg(debug_assertions)]
use crate::backend::Command;
use crate::backend::{BackendError, Cancel, ExecEvent, ExecRun, ExecSpec};
use crate::firewall::{Mode, Policy, update_access};
use crate::microsandbox::node::{
    ArtifactError, BuildPin, GuestTarget, NodeArchive, NodeLaunch, NodeProcess,
};

pub(super) const SCRIPT: &str = include_str!("../../../computer-images/update-system.sh");
pub(super) const ARGV0: &str = "caudra-update";
pub const CHECK: &str = "check";
pub const DIRECT: &str = "direct";
pub(super) const MIRRORS: &str = "mirrors";
/// Ends the upgrade script that an update cut short left running.
pub(super) const STOP: &str = "stop";
pub(super) const UNSUPPORTED_EXIT: i32 = 3;
pub(super) const UNCHANGED_EXIT: i32 = 4;
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// How much longer than a command may run its output may stay open, as a process it left does.
const OUTPUT_GRACE: Duration = Duration::from_secs(30);
const NODE_RECHECK: Duration = Duration::from_secs(1);
/// How long a check waits for a change of the computer under way, such as a new firewall.
pub(super) const CHANGE_LIMIT: Duration = Duration::from_secs(5);
const CHANGE_POLL: Duration = Duration::from_millis(100);
const NODE: &str = "computer node";
const LOCAL_ENROLLMENT: &str = "Choose a computer enrolled with this machine's hub.";
const STOPPED: &str = "To stage a node update for the next boot, choose a stopped computer.";
const NODE_DISKS: &str = "The private node disks aren't available. Stop the computer and start it normally before restarting the node.";
const MAX_LINE: usize = 4096;
const KEPT_LINES: usize = 3;
pub(super) const MAX_WARNINGS: usize = 16;
/// Starts a line of the update script that is kept beside the result.
pub(super) const WARNING_PREFIX: &str = "caudra-warning: ";
const PUBLISH_NOTES: &str = "Package updates";
pub(super) const TEMPORARY: &str = "temporary computers are not updated";
pub(super) const NO_NETWORK: &str = "it has no network";
const NO_TEMPLATE: &str = "its template is missing";
pub(super) const FOLLOWER_CHANGED: &str =
    "it started again since you agreed, so it was left as it is";
const FOLLOWER_STOPPED: &str =
    "it stopped since you agreed; it gets the new version when it next starts";
pub(super) const NEVER_ENDED: &str =
    "The package upgrade took too long or left a program running, so it was stopped.";
const VERSION_CHANGED: &str = "its template no longer uses the version you agreed to";
pub(super) const UNSUPPORTED: &str =
    "it has none of apt, dnf, apk and pacman, and no upgrade scripts";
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
    /// Whether the update may not open package mirrors its firewall blocks, because whoever asked
    /// for it may not reach every website.
    #[serde(skip)]
    pub keeps_firewall: bool,
    /// Whether the result may not name other computers, because whoever asked for the update may
    /// not hear of every one.
    #[serde(skip)]
    pub hides_others: bool,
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
    /// The chosen computers that run a Caudra node, each updated apart from its packages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<NodeUpdate>,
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
    /// What the update left undone so far, a line each, whatever its result.
    Warning(String),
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

type Report<'a> = &'a (dyn Fn(UpdateReport) + Send + Sync);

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
        let line: String = String::from_utf8_lossy(&self.partial)
            .chars()
            .filter(|&character| character == '\t' || !character.is_control())
            .collect();
        let line = line.trim().to_owned();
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
        let mut plan = UpdatePlan {
            nodes: self.node_updates(&chosen).await?,
            ..UpdatePlan::default()
        };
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
                        keeps_firewall: false,
                        hides_others: false,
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
                let item = |update| report(index, update);
                let slot = if target.running {
                    Some(None)
                } else if let Ok(permit) = slots.try_acquire() {
                    Some(Some(permit))
                } else {
                    item(UpdateReport::phase(UpdatePhase::Waiting));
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
            Err(RegistryError::TooManyRunning { .. }) if target.hides_others => {
                UpdateResult::Failed {
                    error: NO_ROOM.to_owned(),
                }
            }
            Err(error) => UpdateResult::Failed {
                error: error.to_string(),
            },
        }
    }

    pub async fn stage_local_node(
        &self,
        id: ComputerId,
        enrollment: Option<u64>,
        archive: &NodeArchive,
    ) -> Result<(), RegistryError> {
        self.set_local_node_archive(id, enrollment, archive.digest())
            .await
    }

    pub(super) async fn set_local_node_archive(
        &self,
        id: ComputerId,
        enrollment: Option<u64>,
        digest: [u8; 32],
    ) -> Result<(), RegistryError> {
        self.stage_archive(id, digest, move |node, _| {
            if node.hub != node.host {
                return Err(RegistryError::Invalid(LOCAL_ENROLLMENT.into()));
            }
            if enrollment.is_some_and(|expected| node.revision != expected) {
                return Err(LifecycleError::Changed(NODE).into());
            }
            Ok(())
        })
        .await
    }

    pub async fn stage_linked_node(
        &self,
        binding: ComputerBinding,
        reviewed: Lifecycle,
        digest: [u8; 32],
        authorized: impl FnOnce() -> bool + Send + 'static,
    ) -> Result<(), RegistryError> {
        self.stage_archive(binding.computer, digest, move |node, lifecycle| {
            if node.hub == node.host
                || binding.hub != node.hub
                || binding.host != node.host
                || binding.revision != node.revision
                || binding.expires_at != node.expires_at
                || binding.boot != lifecycle.boot
                || reviewed != *lifecycle
                || !authorized()
            {
                return Err(LifecycleError::Changed(NODE).into());
            }
            Ok(())
        })
        .await
    }

    async fn stage_archive(
        &self,
        id: ComputerId,
        digest: [u8; 32],
        check: impl FnOnce(&ComputerNode, &Lifecycle) -> Result<(), RegistryError> + Send + 'static,
    ) -> Result<(), RegistryError> {
        let record = self.record_of(id).await?;
        let _maintenance = self.work_lock(id, &record.name, true).await?;
        let (_, _access) = self.lock_expected(&record.name, Some(&id), true).await?;
        let computer = self.get(&record.name).await?;
        if computer.record.id != id || computer.state != Some(ComputerState::Stopped) {
            return Err(RegistryError::Invalid(STOPPED.into()));
        }
        self.with_store(move |store| {
            let binding = store
                .node_enrollment(id)?
                .filter(|_| computer.settings.node_user().is_some())
                .ok_or(LifecycleError::Changed(NODE))?;
            check(&binding, &computer.lifecycle)?;
            store
                .stage_node_archive(&computer.lifecycle, &binding, digest, now_millis())
                .map_err(RegistryError::from)
        })
        .await
    }

    pub async fn restart_local_node(
        &self,
        id: ComputerId,
        revision: u64,
        archive: &NodeArchive,
    ) -> Result<(), RegistryError> {
        self.restart_node(id, revision, archive.digest(), |node, _| {
            node.host == node.hub
        })
        .await
    }

    pub async fn restart_linked_node(
        &self,
        binding: ComputerBinding,
        revision: u64,
        digest: [u8; 32],
        authorized: impl Fn() -> bool + Send + 'static,
    ) -> Result<(), RegistryError> {
        self.restart_node(binding.computer, revision, digest, move |node, boot| {
            node.host != node.hub
                && node.host == binding.host
                && node.hub == binding.hub
                && node.revision == binding.revision
                && node.expires_at == binding.expires_at
                && boot == binding.boot
                && authorized()
        })
        .await
    }

    pub(super) async fn restart_node(
        &self,
        id: ComputerId,
        revision: u64,
        digest: [u8; 32],
        authorized: impl Fn(&ComputerNode, u64) -> bool + Send + 'static,
    ) -> Result<(), RegistryError> {
        let record = self.record_of(id).await?;
        let name = &record.name;
        let _maintenance = self.work_lock(id, name, true).await?;
        let boot = self.lifecycle(id).await?.boot;
        let node = self
            .with_store(move |store| store.node_for_boot(id, boot, now_millis()))
            .await?
            .ok_or(LifecycleError::Changed(NODE))?;
        let (computer, _access) = self.node_access(name, &node, boot).await?;
        let runtime = runtime(&record, &computer.lifecycle);
        let user = computer
            .settings
            .node_user()
            .ok_or(LifecycleError::Changed(NODE))?;
        let private_home = computer.settings.home_gib.is_some();
        self.backend
            .verify_node_disks(&runtime, id, private_home)
            .await
            .map_err(|_| RegistryError::Invalid(NODE_DISKS.into()))?;
        let reviewed = computer.lifecycle;
        let Some((claimed, authorized)) = self
            .with_store(move |store| {
                if !authorized(&node, boot) {
                    return Err(LifecycleError::Changed(NODE));
                }
                Ok(store
                    .claim_node_restart(&reviewed, &node, revision, digest, now_millis())?
                    .map(|claimed| (claimed, authorized)))
            })
            .await?
        else {
            return Ok(());
        };
        let _in_use = self.in_use(name);
        self.backend
            .reconcile_local_node(&runtime, id, private_home, user, digest)
            .await?;
        self.check_node_boot(name, &claimed, boot).await?;
        self.with_store(move |store| {
            if !authorized(&claimed, boot) {
                return Err(LifecycleError::Changed(NODE));
            }
            store.verify_node_restart(&claimed, boot, now_millis())
        })
        .await
    }

    pub async fn run_node_work<T>(
        &self,
        binding: &ComputerNode,
        boot: u64,
        work: impl Future<Output = T>,
    ) -> Result<T, RegistryError> {
        let active = self.begin_node_work(binding, boot).await?;
        let name = &active.in_use.name;
        let revoked = async {
            loop {
                sleep(NODE_RECHECK).await;
                if let Err(error) = self.check_node_boot(name, binding, boot).await {
                    return error;
                }
            }
        };
        let expired = async {
            if let Some(end) = binding.expires_at {
                sleep(Duration::from_millis(end.saturating_sub(now_millis()))).await;
            } else {
                pending().await
            }
        };
        tokio::select! {
            biased;
            () = expired => Err(LifecycleError::Changed(NODE).into()),
            error = revoked => Err(error),
            result = work => self.check_node_boot(name, binding, boot).await.map(|()| result),
        }
    }

    pub(super) async fn begin_node_work(
        &self,
        binding: &ComputerNode,
        boot: u64,
    ) -> Result<NodeWork, RegistryError> {
        let id = binding.computer;
        let record = self.record_of(id).await?;
        let lock = self.work_lock(id, &record.name, false).await?;
        self.check_node_boot(&record.name, binding, boot).await?;
        Ok(NodeWork {
            _lock: lock,
            in_use: self.in_use(&record.name),
        })
    }

    /// Whether `binding` still runs at `boot` behind its enforced firewall. A change under way
    /// holds the computer's lock and leaves the firewall unconfirmed for a moment, so a check
    /// it fails is decided once the lock is free.
    pub async fn check_node_boot(
        &self,
        name: &str,
        binding: &ComputerNode,
        boot: u64,
    ) -> Result<(), RegistryError> {
        let record = self.expected(name, Some(&binding.computer)).await?;
        let Err(refused) = self.verify_node(&record, binding, boot).await else {
            return Ok(());
        };
        let settled = async {
            loop {
                match self.node_access(name, binding, boot).await {
                    Err(RegistryError::Busy(_)) => sleep(CHANGE_POLL).await,
                    checked => return checked.map(drop),
                }
            }
        };
        timeout(CHANGE_LIMIT, settled).await.unwrap_or(Err(refused))
    }

    pub async fn start_managed_node(
        &self,
        name: &str,
        node: &ComputerNode,
        host: NodeId,
        boot: u64,
        invitation: Option<ComputerInvitation>,
    ) -> Result<NodeProcess, RegistryError> {
        if node.host != host {
            return Err(LifecycleError::Changed(NODE).into());
        }
        let target = GuestTarget::native()
            .and_then(|target| BuildPin::for_local_hub(target, node.archive_sha256))
            .map_err(|error| BackendError::Invalid(error.to_string()))?;
        // The hub tries again every few seconds. Refusing an outdated build before the locks
        // leaves them to the update that replaces it.
        if !self.node_builds().await?.contains(&node.archive_sha256) {
            return Err(BackendError::Invalid(ArtifactError::WrongBuild.to_string()).into());
        }
        let _maintenance = self.work_lock(node.computer, name, false).await?;
        let (computer, _access) = self.node_access(name, node, boot).await?;
        let launch = NodeLaunch {
            binding: ComputerBinding {
                hub: node.hub,
                host: node.host,
                computer: node.computer,
                boot,
                revision: node.revision,
                expires_at: node.expires_at,
            },
            pin: target,
            user: computer
                .settings
                .node_user()
                .ok_or(LifecycleError::Changed(NODE))?
                .to_owned(),
            private_home: computer.settings.home_gib.is_some(),
            invitation,
        };
        let runtime = runtime(&computer.record, &computer.lifecycle);
        let process = self.backend.start_node(&runtime, launch).await?;
        self.check_node_boot(name, node, boot).await?;
        Ok(process)
    }

    async fn node_access(
        &self,
        name: &str,
        binding: &ComputerNode,
        boot: u64,
    ) -> Result<(Computer, Option<OperationLock>), RegistryError> {
        let (record, access) = self.access(name, Some(&binding.computer)).await?;
        let computer = self.verify_node(&record, binding, boot).await?;
        Ok((computer, access))
    }

    /// Reads without the computer's lock, so checking a node again and again never refuses
    /// someone who stops or changes the computer.
    async fn verify_node(
        &self,
        record: &ComputerRecord,
        binding: &ComputerNode,
        boot: u64,
    ) -> Result<Computer, RegistryError> {
        let id = binding.computer;
        let state = self.ready_at(record, Some(boot)).await?;
        let computer = self.get(&record.name).await?;
        if computer.lifecycle != state || computer.state != Some(ComputerState::Running) {
            return Err(RegistryError::Busy(record.name.clone()));
        }
        self.check_node_firewall(&computer).await?;
        let active = self
            .with_store(move |store| store.node_for_boot(id, boot, now_millis()))
            .await?;
        if active.as_ref() != Some(binding) || computer.settings.node_user().is_none() {
            return Err(LifecycleError::Changed(NODE).into());
        }
        Ok(computer)
    }

    async fn update_checked(
        &self,
        target: &UpdateTarget,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<UpdateResult, RegistryError> {
        let computer = self.get(&target.name).await?;
        if computer.record.id != target.id
            || !matches!(
                (computer.lifecycle.kind, target.template),
                (ComputerKind::Independent, false) | (ComputerKind::Draft, true)
            )
        {
            return Err(RegistryError::Replaced(target.name.clone()));
        }
        if cancel.is_cancelled() {
            return Err(RegistryError::Cancelled(target.name.clone()));
        }
        let _maintenance = self.work_lock(target.id, &target.name, true).await?;
        let up = computer.state.is_some_and(|state| state.is_up());
        let previous = computer.lifecycle.boot;
        let expected = computer.lifecycle.firewall_revision;
        let mut firewall = self.stored_firewall(target.id).await?;
        if firewall.as_ref().map_or(0, |row| row.revision) != expected {
            return Err(LifecycleError::Changed(FIREWALL).into());
        }
        if let Some(saved) = &mut firewall
            && saved.mirror_policy.take().is_some()
        {
            saved.revision = if up {
                self.restore_firewall(target.id, previous, expected)
                    .await?
                    .ok_or(LifecycleError::Changed(FIREWALL))?
            } else {
                expected + 1
            };
        }
        let boot = if up {
            previous
        } else {
            report(UpdateReport::phase(UpdatePhase::Starting));
            self.start_checked(
                &target.name,
                Some(&target.id),
                Some(previous),
                None,
                Some(expected),
                BootPurpose::Maintenance,
            )
            .await?;
            previous + 1
        };
        let upgraded = self
            .upgrade(
                target,
                boot,
                firewall.as_ref(),
                &computer.settings.capabilities.update_hosts,
                report,
                cancel,
            )
            .await;
        if up {
            return Ok(match upgraded? {
                Upgrade::Changed if target.template => UpdateResult::Unpublished,
                upgrade => upgrade.into(),
            });
        }
        report(UpdateReport::phase(UpdatePhase::Stopping));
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
        firewall: Option<&Firewall>,
        update_hosts: &[String],
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<Upgrade, RegistryError> {
        report(UpdateReport::phase(UpdatePhase::Upgrading));
        let check = self
            .run_update(target, boot, CHECK, cancel, &|_| {})
            .await?;
        match check.code {
            Some(0) => {}
            Some(UNSUPPORTED_EXIT) => return Ok(Upgrade::Skipped(UNSUPPORTED)),
            _ => return Err(check.failure()),
        }
        let mirror_revision = if let Some(saved) = firewall
            && let policy = Policy::parse(&saved.policy)?
            && policy.mode != Mode::Internet
        {
            let os_id = check.lines.back().map(String::as_str);
            let Some(mirrors) = update_access(os_id, update_hosts) else {
                return Ok(Upgrade::Skipped(MIRRORS_BLOCKED));
            };
            if target.keeps_firewall && Policy::restricted(policy.rules).widens(&mirrors)? {
                return Ok(Upgrade::Skipped(MIRRORS_BLOCKED));
            }
            self.open_mirrors(target.id, boot, saved, &mirrors).await?
        } else {
            None
        };
        let access = if mirror_revision.is_some() {
            MIRRORS
        } else {
            DIRECT
        };
        let warnings = Mutex::new(Vec::new());
        let lines = |line: String| {
            let warning = line.strip_prefix(WARNING_PREFIX).map(str::to_owned);
            report(UpdateReport::Progress(UpdateProgress {
                phase: UpdatePhase::Upgrading,
                line: Some(warning.clone().unwrap_or(line)),
            }));
            let mut warnings = warnings.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(warning) = warning
                && warnings.len() < MAX_WARNINGS
            {
                warnings.push(warning);
                report(UpdateReport::Warning(warnings.join("\n")));
            }
        };
        let run = self.run_update(target, boot, access, cancel, &lines).await;
        if let Some(revision) = mirror_revision {
            self.restore_firewall(target.id, boot, revision).await?;
        }
        if run.is_err()
            && let Err(error) = self
                .run_update(target, boot, STOP, &Cancel::never(), &|_| {})
                .await
        {
            tracing::warn!(computer = %target.id, %error, "could not end what an update left running");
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
        let limit = match mode {
            CHECK | STOP => STEP_TIMEOUT,
            _ => UPGRADE_TIMEOUT,
        };
        spec.timeout = Some(limit);
        let mut run = self
            .exec_root(&target.name, &target.id, boot, &spec)
            .await?;
        let mut output = Output::default();
        let drained = until_cancelled(
            cancel,
            timeout(limit + OUTPUT_GRACE, async {
                while let Some(event) = run.next().await? {
                    match event {
                        ExecEvent::Stdout(chunk) | ExecEvent::Stderr(chunk) => {
                            output.push(&chunk, report);
                        }
                        ExecEvent::Exited(code) => output.code = Some(code),
                    }
                }
                Ok::<_, BackendError>(())
            }),
        )
        .await;
        match drained {
            Some(Ok(drained)) => drained.map_err(gone(&target.name))?,
            Some(Err(_)) => {
                run.kill().await.map_err(gone(&target.name))?;
                return Err(RegistryError::Invalid(NEVER_ENDED.to_owned()));
            }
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
        report(UpdateReport::phase(UpdatePhase::Sealing));
        let revision = self.template(template).await?.revision;
        let system = self.seal_template(template, revision).await?;
        report(UpdateReport::phase(UpdatePhase::Previewing));
        let revision = self.template(template).await?.revision;
        let preview = self.preview_template(template, revision, system).await?;
        self.remove(&preview.record.name, true, Some(&preview.record.id))
            .await?;
        report(UpdateReport::phase(UpdatePhase::Publishing));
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

impl UpdateReport {
    fn phase(phase: UpdatePhase) -> Self {
        Self::Progress(UpdateProgress { phase, line: None })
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
