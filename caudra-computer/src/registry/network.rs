use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    ComputerKind, ComputerRecord, Firewall, FirewallProfile, FirewallProfileId, FirewallRevision,
    FirewallSource, Lifecycle, LifecycleError,
};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::MutexGuard;

use super::{
    Computer, Computers, NetworkDevice, OperationLock, PublishedPort, RegistryError, decode,
    runtime,
};
use crate::backend::BackendError;
use crate::firewall::{FirewallError, Mode, Policy, Protocol, presets};
use crate::microsandbox::host_addresses;

pub const FIREWALL_PROTOCOL: u32 = 1;
pub(super) const FIREWALL: &str = "firewall";
const PROFILE: &str = "firewall profile";
const MAX_NAME: usize = 80;
const NO_DEVICE: &str =
    "This computer has no network device. Changing its firewall cannot enable one.";
const UNKNOWN: &str =
    "Caudra cannot confirm the firewall. Block internet access before allowing new connections.";
const UNAVAILABLE: &str = "This runtime cannot change the firewall while a computer runs.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirewallTarget {
    pub id: ComputerId,
    pub boot: u64,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum FirewallAction {
    List,
    Review {
        policy: Policy,
    },
    Check {
        policy: Policy,
        destination: String,
        protocol_name: Protocol,
        port: u16,
    },
    Apply {
        target: FirewallTarget,
        policy: Policy,
    },
    Block {
        target: FirewallTarget,
    },
    Attach {
        target: FirewallTarget,
        profile: FirewallProfileId,
        revision: u64,
    },
    CreateProfile {
        name: String,
        policy: Policy,
    },
    UpdateProfile {
        profile: FirewallProfileId,
        revision: u64,
        targets: Vec<FirewallTarget>,
        policy: Policy,
    },
    RemoveProfile {
        profile: FirewallProfileId,
        revision: u64,
    },
}

struct Held {
    computer: Computer,
    _lock: Option<OperationLock>,
}

impl From<FirewallError> for RegistryError {
    fn from(error: FirewallError) -> Self {
        Self::Invalid(error.to_string())
    }
}

fn profile_view(profile: FirewallProfile) -> Result<Value, RegistryError> {
    let policy = Policy::parse(&profile.policy)?;
    Ok(
        json!({"id": profile.id, "name": profile.name, "revision": profile.revision, "policy": policy}),
    )
}

fn desktop(record: &ComputerRecord) -> Result<Option<PublishedPort>, RegistryError> {
    Ok(decode(record)?
        .capabilities
        .vnc_port
        .zip(record.desktop_port)
        .map(|(guest, host)| PublishedPort { host, guest }))
}

fn disabled(computer: &Computer) -> bool {
    matches!(computer.network_device(), NetworkDevice::None)
}

fn between_boots(computer: &Computer) -> bool {
    computer.lifecycle.kind == ComputerKind::Linked && computer.lifecycle.system.is_none()
}

impl Computers {
    pub async fn firewall_revisions(&self) -> Result<Vec<FirewallRevision>, RegistryError> {
        self.with_store(|store| store.firewall_revisions()).await
    }

    pub(super) async fn stored_firewall(
        &self,
        id: ComputerId,
    ) -> Result<Option<Firewall>, RegistryError> {
        self.with_store(move |store| store.firewall(id)).await
    }

    pub(super) async fn boot_policy(
        &self,
        id: ComputerId,
    ) -> Result<Option<(Policy, u64)>, RegistryError> {
        let Some(saved) = self.stored_firewall(id).await? else {
            return Ok(None);
        };
        let policy = Policy::parse(&saved.policy)?;
        if saved.mirror_policy.is_some() {
            let revision = self
                .with_store(move |store| store.set_package_mirrors(id, saved.revision, None))
                .await?;
            return Ok(Some((policy, revision)));
        }
        if saved.revision != saved.applied_revision && policy.mode != Mode::Offline {
            return Err(RegistryError::Invalid(UNKNOWN.to_owned()));
        }
        Ok(Some((policy, saved.revision)))
    }

    pub(super) async fn fresh_policy(
        &self,
        id: ComputerId,
        initial: Option<Policy>,
    ) -> Result<(Policy, u64), RegistryError> {
        if initial.is_none()
            && let Some(policy) = self.boot_policy(id).await?
        {
            return Ok(policy);
        }
        let policy = initial.unwrap_or_else(Policy::offline);
        let source = FirewallSource::Own(policy.to_json()?);
        let revision = self
            .with_store(move |store| store.set_firewall(id, 0, &source))
            .await?;
        Ok((policy, revision))
    }

    pub(super) async fn confirm_policy(
        &self,
        id: ComputerId,
        boot: u64,
        revision: u64,
    ) -> Result<(), RegistryError> {
        if self
            .with_store(move |store| store.confirm_firewall(id, boot, revision))
            .await?
        {
            Ok(())
        } else {
            Err(LifecycleError::Changed(FIREWALL).into())
        }
    }

    pub(super) async fn start_with_policy(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        port: Option<(u16, u16)>,
        policy: Option<&(Policy, u64)>,
    ) -> Result<Option<u16>, RegistryError> {
        let name = runtime(record, state);
        if let Some((policy, _)) = policy {
            let published = port.map(|(guest, host)| PublishedPort { guest, host });
            self.backend
                .replace_policy(&name, policy, published.as_ref())
                .await?;
        }
        let moved = self.start_published(&record.name, &name, port).await?;
        if let Some((policy, revision)) = policy {
            let current = port.map(|(guest, host)| PublishedPort {
                guest,
                host: moved.unwrap_or(host),
            });
            let verified = async {
                self.backend
                    .verify_policy(&name, policy, current.as_ref())
                    .await?;
                self.confirm_policy(record.id, state.boot, *revision).await
            }
            .await;
            if let Err(error) = verified {
                self.backend.stop(&name).await?;
                return Err(error);
            }
        }
        Ok(moved)
    }

    pub(super) async fn check_node_firewall(
        &self,
        computer: &Computer,
    ) -> Result<(), RegistryError> {
        if disabled(computer) {
            return Ok(());
        }
        let saved = self
            .stored_firewall(computer.record.id)
            .await?
            .filter(|saved| saved.mirror_policy.is_none())
            .ok_or_else(|| RegistryError::Invalid(UNKNOWN.to_owned()))?;
        self.check_enforcement(computer, &saved).await
    }

    async fn check_enforcement(
        &self,
        computer: &Computer,
        saved: &Firewall,
    ) -> Result<(), RegistryError> {
        if !saved.enforced(computer.lifecycle.boot) {
            return Err(RegistryError::Invalid(UNKNOWN.to_owned()));
        }
        let policy = Policy::parse(saved.effective_policy())?;
        if !between_boots(computer) {
            let name = runtime(&computer.record, &computer.lifecycle);
            self.backend
                .verify_policy(&name, &policy, desktop(&computer.record)?.as_ref())
                .await?;
        }
        Ok(())
    }

    pub async fn network_view(&self, computer: &Computer) -> Result<Value, RegistryError> {
        let state = &computer.lifecycle;
        let id = computer.record.id;
        let saved = self.stored_firewall(id).await?;
        let mut view = json!({
            "id":id, "name":computer.record.name, "boot":state.boot,
            "revision":saved.as_ref().map_or(0, |row| row.revision),
            "profile":saved.as_ref().and_then(|row| row.profile),
            "policy":null, "status":"unknown",
        });
        if disabled(computer) {
            view["status"] = json!("disabled");
        } else if state.pending.is_some() {
            view["status"] = json!("busy");
        } else if let Some(saved) = saved {
            if let Ok(policy) = Policy::parse(saved.effective_policy()) {
                view["policy"] = json!(policy);
            }
            match self.check_enforcement(computer, &saved).await {
                Ok(()) if computer.state.is_some_and(|s| s.is_up()) => {
                    view["status"] = json!("live")
                }
                Ok(()) => view["status"] = json!("next_start"),
                Err(error) => view["error"] = json!(error.to_string()),
            }
        } else {
            view["status"] = json!("legacy");
        }
        Ok(view)
    }

    async fn hold_firewall(
        &self,
        target: &FirewallTarget,
        offline: bool,
    ) -> Result<Held, RegistryError> {
        let found = self.record_of(target.id).await?;
        let (_, lock) = self.lease(&found.name, Some(&target.id)).await?;
        let computer = self.get(&found.name).await?;
        if computer.record.id != target.id || computer.lifecycle.boot != target.boot {
            return Err(LifecycleError::Changed(FIREWALL).into());
        }
        self.ready_at(&computer.record, Some(target.boot)).await?;
        if disabled(&computer) {
            return Err(RegistryError::Invalid(NO_DEVICE.to_owned()));
        }
        let saved = self.stored_firewall(target.id).await?;
        if saved.as_ref().map_or(0, |row| row.revision) != target.revision {
            return Err(LifecycleError::Changed(FIREWALL).into());
        }
        if !offline && let Some(row) = saved {
            self.check_enforcement(&computer, &row).await?;
        }
        Ok(Held {
            computer,
            _lock: lock,
        })
    }

    async fn install_policy(
        &self,
        computer: &Computer,
        policy: &Policy,
        revision: u64,
    ) -> Result<(), RegistryError> {
        let record = &computer.record;
        let state = &computer.lifecycle;
        if !between_boots(computer) {
            let name = runtime(record, state);
            let desktop = desktop(record)?;
            self.backend
                .replace_policy(&name, policy, desktop.as_ref())
                .await?;
            self.backend
                .verify_policy(&name, policy, desktop.as_ref())
                .await?;
        }
        self.confirm_policy(record.id, state.boot, revision).await
    }

    async fn contain(&self, computer: &Computer, revision: u64) -> Result<(), RegistryError> {
        let id = computer.record.id;
        let offline = Policy::offline();
        let source = FirewallSource::Own(offline.to_json()?);
        let next = self
            .with_store(move |store| store.set_firewall(id, revision, &source))
            .await;
        if let Ok(revision) = next
            && self
                .install_policy(computer, &offline, revision)
                .await
                .is_ok()
        {
            return Ok(());
        }
        let name = runtime(&computer.record, &computer.lifecycle);
        match self.backend.info(&name).await {
            Ok(info) if info.state.is_up() => {
                self.backend.stop(&name).await?;
                self.forget_desktop(id);
                if self.backend.info(&name).await?.state.is_up() {
                    return Err(RegistryError::Invalid(UNKNOWN.to_owned()));
                }
            }
            Err(BackendError::NotFound(_)) if between_boots(computer) => {}
            Err(error) => return Err(error.into()),
            _ => {}
        }
        Err(RegistryError::Invalid(
            "The computer is stopped. Block internet access before starting it again.".to_owned(),
        ))
    }

    pub async fn reconcile_firewall(&self, listed: &Computer) -> Result<bool, RegistryError> {
        if listed.lifecycle.pending.is_some() || !listed.state.is_some_and(|state| state.is_up()) {
            return Ok(false);
        }
        let id = listed.record.id;
        let Some(saved) = self.stored_firewall(id).await? else {
            return Ok(false);
        };
        if saved.mirror_policy.is_some() {
            let _maintenance = match self.work_lock(id, &listed.record.name, true).await {
                Ok(lock) => lock,
                Err(RegistryError::Busy(_)) => return Ok(false),
                Err(error) => return Err(error),
            };
            return self
                .restore_firewall(id, listed.lifecycle.boot, saved.revision)
                .await
                .map(|revision| revision.is_some());
        }
        if self.check_enforcement(listed, &saved).await.is_ok() {
            return Ok(false);
        }
        let target = FirewallTarget {
            id,
            boot: listed.lifecycle.boot,
            revision: saved.revision,
        };
        let held = self.hold_firewall(&target, true).await?;
        let Some(current) = self.stored_firewall(id).await? else {
            return Ok(false);
        };
        if self
            .check_enforcement(&held.computer, &current)
            .await
            .is_ok()
        {
            return Ok(false);
        }
        self.contain(&held.computer, target.revision).await?;
        Ok(true)
    }

    async fn apply_saved(
        &self,
        held: &Held,
        revision: u64,
        policy: &Policy,
    ) -> Result<Value, RegistryError> {
        let computer = &held.computer;
        let error = match self.install_policy(computer, policy, revision).await {
            Ok(()) => None,
            Err(error) => {
                let recovery = self.contain(computer, revision).await;
                Some(match recovery {
                    Ok(()) => format!("{error}. Caudra blocked internet access instead."),
                    Err(recovery) => format!("{error}. {recovery}"),
                })
            }
        };
        let mut view = self.network_view(computer).await?;
        if let Some(error) = error {
            view["error"] = json!(error);
        }
        Ok(view)
    }

    async fn apply_to_one(
        &self,
        target: FirewallTarget,
        policy: Policy,
        source: FirewallSource,
    ) -> Result<Value, RegistryError> {
        let held = self
            .hold_firewall(&target, policy.mode == Mode::Offline)
            .await?;
        let revision = self
            .with_store(move |store| store.set_firewall(target.id, target.revision, &source))
            .await?;
        let view = self.apply_saved(&held, revision, &policy).await?;
        Ok(json!({"computers":[view]}))
    }

    async fn apply_shared(
        &self,
        profile: FirewallProfileId,
        revision: u64,
        mut targets: Vec<FirewallTarget>,
        policy: Policy,
    ) -> Result<Value, RegistryError> {
        let encoded = policy.to_json()?;
        targets.sort_unstable_by_key(|target| target.id);
        let mut held = Vec::new();
        for target in &targets {
            held.push(
                self.hold_firewall(target, policy.mode == Mode::Offline)
                    .await?,
            );
        }
        let ids: Vec<_> = targets.iter().map(|target| target.id).collect();
        self.with_store(move |store| {
            store.update_profile(profile, revision, &ids, &encoded, now_millis())
        })
        .await?;
        let mut results = Vec::new();
        for (held, target) in held.into_iter().zip(targets) {
            results.push(match self.apply_saved(&held, target.revision + 1, &policy).await {
                Ok(view) => view,
                Err(error) => json!({"id": target.id, "name": held.computer.record.name, "status":"unknown", "error":error.to_string()}),
            });
        }
        Ok(json!({"computers":results}))
    }

    /// Without a lock other processes share, the lifecycle lock, so no start interleaves with a
    /// firewall change in this process.
    async fn firewall_turn(&self) -> Option<MutexGuard<'_, ()>> {
        match self.backend.capacity_lock() {
            None => Some(self.lifecycle.lock().await),
            Some(_) => None,
        }
    }

    /// Lets computer `id`, running at `boot`, reach `mirrors` besides what its firewall allows,
    /// unless it reaches the internet already.
    pub(super) async fn open_mirrors(
        &self,
        id: ComputerId,
        boot: u64,
        saved: &Firewall,
        mirrors: &Policy,
    ) -> Result<Option<u64>, RegistryError> {
        let _turn = self.firewall_turn().await;
        let policy = Policy::parse(&saved.policy)?;
        let rules = match policy.mode {
            Mode::Internet => return Ok(None),
            Mode::Offline => mirrors.rules.clone(),
            Mode::Restricted => policy.rules.iter().chain(&mirrors.rules).cloned().collect(),
        };
        let widened = Policy::restricted(rules).normalize()?.policy;
        self.set_mirrors(id, boot, saved.revision, Some(widened.to_json()?), &widened)
            .await
            .map(Some)
    }

    pub(super) async fn restore_firewall(
        &self,
        id: ComputerId,
        boot: u64,
        revision: u64,
    ) -> Result<Option<u64>, RegistryError> {
        let _turn = self.firewall_turn().await;
        let Some(saved) = self.stored_firewall(id).await? else {
            return Err(LifecycleError::Changed(FIREWALL).into());
        };
        if saved.revision != revision || saved.mirror_policy.is_none() {
            return Ok(None);
        }
        let policy = Policy::parse(&saved.policy)?;
        self.set_mirrors(id, boot, revision, None, &policy)
            .await
            .map(Some)
    }

    async fn set_mirrors(
        &self,
        id: ComputerId,
        boot: u64,
        revision: u64,
        mirrors: Option<String>,
        policy: &Policy,
    ) -> Result<u64, RegistryError> {
        let target = FirewallTarget { id, boot, revision };
        let held = self.hold_firewall(&target, mirrors.is_none()).await?;
        let next = self
            .with_store(move |store| store.set_package_mirrors(id, revision, mirrors.as_deref()))
            .await?;
        if let Err(error) = self.install_policy(&held.computer, policy, next).await {
            self.contain(&held.computer, next).await?;
            return Err(error);
        }
        Ok(next)
    }

    pub async fn firewall_action(&self, action: FirewallAction) -> Result<Value, RegistryError> {
        if !self.backend.supports_firewall() {
            return Err(RegistryError::Invalid(UNAVAILABLE.to_owned()));
        }
        let _local = self.firewall_turn().await;
        match action {
            FirewallAction::List => {
                let profiles = self
                    .with_store(|store| store.profiles())
                    .await?
                    .into_iter()
                    .map(profile_view)
                    .collect::<Result<Vec<_>, _>>()?;
                let mut computers = Vec::new();
                for computer in self.list().await? {
                    computers.push(self.network_view(&computer).await?);
                }
                Ok(
                    json!({"protocol":FIREWALL_PROTOCOL, "computers":computers, "profiles":profiles, "presets":presets()}),
                )
            }
            FirewallAction::Review { policy } => Ok(json!(policy.normalize()?)),
            FirewallAction::Check {
                policy,
                destination,
                protocol_name,
                port,
            } => Ok(json!(policy.check(
                &destination,
                protocol_name,
                port,
                &host_addresses()?
            )?)),
            FirewallAction::Apply { target, policy } => {
                let source = FirewallSource::Own(policy.to_json()?);
                self.apply_to_one(target, policy, source).await
            }
            FirewallAction::Block { target } => {
                let policy = Policy::offline();
                let source = FirewallSource::Own(policy.to_json()?);
                self.apply_to_one(target, policy, source).await
            }
            FirewallAction::Attach {
                target,
                profile,
                revision,
            } => {
                let saved = self
                    .with_store(move |store| store.profile(profile))
                    .await?
                    .ok_or(LifecycleError::Changed(PROFILE))?;
                if saved.revision != revision {
                    return Err(LifecycleError::Changed(PROFILE).into());
                }
                let source = FirewallSource::Profile {
                    id: profile,
                    revision,
                };
                self.apply_to_one(target, Policy::parse(&saved.policy)?, source)
                    .await
            }
            FirewallAction::CreateProfile { name, policy } => {
                let name = name.trim().to_owned();
                if name.is_empty()
                    || name.chars().count() > MAX_NAME
                    || name.chars().any(char::is_control)
                {
                    return Err(RegistryError::Invalid(format!(
                        "Enter a profile name of 1 to {MAX_NAME} characters."
                    )));
                }
                let policy = policy.to_json()?;
                let profile = self
                    .with_store(move |store| store.create_profile(&name, &policy, now_millis()))
                    .await?;
                profile_view(profile)
            }
            FirewallAction::UpdateProfile {
                profile,
                revision,
                targets,
                policy,
            } => self.apply_shared(profile, revision, targets, policy).await,
            FirewallAction::RemoveProfile { profile, revision } => {
                self.with_store(move |store| store.remove_profile(profile, revision))
                    .await?;
                Ok(json!({}))
            }
        }
    }
}
