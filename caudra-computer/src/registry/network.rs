use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    ComputerKind, ComputerRecord, ComputerStore, Firewall, FirewallProfile, FirewallProfileId,
    FirewallRevision, FirewallSource, HubMirror, Lifecycle, LifecycleError, MirrorPlan,
    ProfileSource,
};
use caudra_storage::id::{ComputerId, HubFirewallProfileId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::MutexGuard;

use super::{
    Computer, Computers, NetworkDevice, OperationLock, PublishedPort, RegistryError, decode,
    runtime,
};
use crate::backend::BackendError;
use crate::firewall::{FirewallError, Mode, Policy, Protocol, presets, unknown_preset};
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
pub(super) const UNKNOWN_PRESET: &str = "unknown preset";
pub(super) const WRONG_DIGEST: &str = "The profile's rules do not match its digest.";
const NEXT_START: &str = "next_start";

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
    /// Makes a profile detached from its hub a local one.
    KeepProfile {
        profile: FirewallProfileId,
        revision: u64,
    },
}

impl FirewallAction {
    /// Answers the actions that read neither the store nor a computer, so a machine without the
    /// computers' runtime, such as a hub that runs none, still reviews and checks rules. `None`
    /// for every other action.
    pub fn answer_without_runtime(&self) -> Option<Result<Value, RegistryError>> {
        match self {
            Self::Review { policy } => Some(review(policy)),
            Self::Check {
                policy,
                destination,
                protocol_name,
                port,
            } => Some(check(policy, destination, *protocol_name, *port)),
            _ => None,
        }
    }
}

fn review(policy: &Policy) -> Result<Value, RegistryError> {
    Ok(json!(policy.normalize()?))
}

fn check(
    policy: &Policy,
    destination: &str,
    protocol: Protocol,
    port: u16,
) -> Result<Value, RegistryError> {
    Ok(json!(policy.check(
        destination,
        protocol,
        port,
        &host_addresses()?
    )?))
}

/// A firewall profile of the hub that manages this machine, as the hub sends it: its id, name and
/// revision, its normalized policy and that policy's digest, and the presets, `id@version`
/// joined by `+`, it was made of. `adopt` names this machine's own profile, at the revision the
/// hub imported it from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubProfile {
    pub id: HubFirewallProfileId,
    pub name: String,
    pub revision: u64,
    pub digest: String,
    pub policy: Policy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt: Option<AdoptedProfile>,
    /// The computers of this machine someone reviewed taking these rules. A copy whose rules
    /// would let a computer reach more takes them only while every computer following it is
    /// among these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewed: Vec<ComputerId>,
}

/// A hub profile this build could not read, by the id and revision the hub gave it, and why.
/// Its copy keeps the rules it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadHubProfile {
    pub id: HubFirewallProfileId,
    pub revision: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptedProfile {
    pub profile: FirewallProfileId,
    pub revision: u64,
}

/// What this machine made of one hub profile at `revision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MirrorReport {
    pub id: HubFirewallProfileId,
    pub revision: u64,
    pub outcome: MirrorOutcome,
}

/// Applied, with how each computer that follows the copy stands now; held back, as the rules
/// would let a computer nobody reviewed reach more, with the computers that follow the copy;
/// or failed and why, and whether the machine tries again a while later, which only helps when
/// the cause can pass, unlike rules this build cannot read. A copy held back or failed keeps the
/// rules it held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MirrorOutcome {
    Applied {
        computers: Vec<ComputerOutcome>,
    },
    Unreviewed {
        computers: Vec<ComputerOutcome>,
    },
    Failed {
        reason: String,
        #[serde(default)]
        retrying: bool,
    },
}

/// How one computer stands with its firewall: `live`, `next_start`, `unknown`, `busy`, or
/// `disabled`, with the error that left it so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerOutcome {
    pub id: ComputerId,
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A new computer's first firewall: rules of its own, or a profile of this machine it follows.
pub(super) enum FirstFirewall {
    Own(Policy),
    Profile(FirewallProfile),
}

impl From<Policy> for FirstFirewall {
    fn from(policy: Policy) -> Self {
        Self::Own(policy)
    }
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
    Ok(json!({
        "id": profile.id, "name": profile.name, "revision": profile.revision, "policy": policy,
        "source": profile.source,
    }))
}

/// Why this machine takes none of hub profile `profile`, or its policy as stored.
fn mirrored(profile: &HubProfile) -> Result<String, String> {
    if let Some(unknown) = profile.presets.as_deref().and_then(unknown_preset) {
        return Err(format!("{UNKNOWN_PRESET} {unknown}"));
    }
    if profile.policy.digest().map_err(|error| error.to_string())? != profile.digest {
        return Err(WRONG_DIGEST.to_owned());
    }
    profile.policy.to_json().map_err(|error| error.to_string())
}

fn desktop(record: &ComputerRecord) -> Result<Option<PublishedPort>, RegistryError> {
    Ok(decode(record)?
        .capabilities
        .vnc_port
        .zip(record.desktop_port)
        .map(|(guest, host)| PublishedPort { host, guest }))
}

/// Whether a boot would refuse `saved`: a change the runtime never confirmed, unless it
/// only takes the network away.
pub(super) fn unconfirmed(saved: &Firewall, policy: &Policy) -> bool {
    saved.revision != saved.applied_revision && policy.mode != Mode::Offline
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
        if unconfirmed(&saved, &policy) {
            return Err(RegistryError::Invalid(UNKNOWN.to_owned()));
        }
        Ok(Some((policy, saved.revision)))
    }

    pub(super) async fn fresh_policy(
        &self,
        id: ComputerId,
        initial: Option<FirstFirewall>,
    ) -> Result<(Policy, u64), RegistryError> {
        if initial.is_none()
            && let Some(policy) = self.boot_policy(id).await?
        {
            return Ok(policy);
        }
        let (policy, source) = match initial.unwrap_or_else(|| Policy::offline().into()) {
            FirstFirewall::Own(policy) => {
                let source = FirewallSource::Own(policy.to_json()?);
                (policy, source)
            }
            FirstFirewall::Profile(profile) => (
                Policy::parse(&profile.policy)?,
                FirewallSource::Profile {
                    id: profile.id,
                    revision: profile.revision,
                },
            ),
        };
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
        let policy = saved
            .as_ref()
            .and_then(|row| Policy::parse(row.effective_policy()).ok());
        let mut view = json!({
            "id":id, "name":computer.record.name, "boot":state.boot,
            "revision":saved.as_ref().map_or(0, |row| row.revision),
            "profile":saved.as_ref().and_then(|row| row.profile),
            "policy":policy, "status":"unknown",
        });
        if disabled(computer) {
            view["status"] = json!("disabled");
        } else if state.pending.is_some() {
            view["status"] = json!("busy");
        } else if let Some(saved) = saved {
            match self.check_enforcement(computer, &saved).await {
                Ok(()) if computer.state.is_some_and(|s| s.is_up()) => {
                    view["status"] = json!("live")
                }
                Ok(()) => view["status"] = json!(NEXT_START),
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

    /// Blocks the internet for computer `id`, and keeps the websites its saved firewall denies, so
    /// they stay denied once someone allows the internet again.
    async fn without_internet(&self, id: ComputerId) -> Result<Policy, RegistryError> {
        let saved = self.stored_firewall(id).await?;
        let denied = saved.and_then(|saved| Policy::parse(&saved.policy).ok());
        Ok(Policy::offline().denying(denied.map(|saved| saved.denied_hosts).unwrap_or_default()))
    }

    async fn contain(&self, computer: &Computer, revision: u64) -> Result<(), RegistryError> {
        let id = computer.record.id;
        let blocked = async {
            let policy = self.without_internet(id).await?;
            let source = FirewallSource::Own(policy.to_json()?);
            let next = self
                .with_store(move |store| store.set_firewall(id, revision, &source))
                .await?;
            self.install_policy(computer, &policy, next).await
        };
        if blocked.await.is_ok() {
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
        digest: Option<String>,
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
        self.with_store(move |store| match &digest {
            Some(digest) => {
                store.update_mirror(profile, revision, &ids, &encoded, digest, now_millis())
            }
            None => store.update_profile(profile, revision, &ids, &encoded, now_millis()),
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
            Mode::Restricted => {
                let missing = mirrors.rules.iter().filter(|rule| {
                    !policy
                        .check(&rule.destination, rule.protocol, rule.port, &[])
                        .is_ok_and(|decision| decision.allowed)
                });
                policy.rules.iter().chain(missing).cloned().collect()
            }
        };
        let widened = Policy::restricted(rules)
            .denying(policy.denied_hosts)
            .normalize()?
            .policy;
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
            FirewallAction::Review { policy } => review(&policy),
            FirewallAction::Check {
                policy,
                destination,
                protocol_name,
                port,
            } => check(&policy, &destination, protocol_name, port),
            FirewallAction::Apply { target, policy } => {
                let source = FirewallSource::Own(policy.to_json()?);
                self.apply_to_one(target, policy, source).await
            }
            FirewallAction::Block { target } => {
                let policy = self.without_internet(target.id).await?;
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
            } => {
                self.apply_shared(profile, revision, targets, policy, None)
                    .await
            }
            FirewallAction::RemoveProfile { profile, revision } => {
                self.with_store(move |store| store.remove_profile(profile, revision))
                    .await?;
                Ok(json!({}))
            }
            FirewallAction::KeepProfile { profile, revision } => {
                let kept = self
                    .with_store(move |store| store.keep_as_local(profile, revision))
                    .await?;
                tracing::info!(profile = %kept.id, name = %kept.name, "kept a detached hub firewall profile as a local one");
                profile_view(kept)
            }
        }
    }

    /// Brings this machine's copies of hub `hub`'s firewall profiles, while it manages the
    /// machine in `tenure`, to `profiles`, and answers what it made of each. A copy whose rules
    /// changed replaces the policy of each computer that follows it as a profile edit does: now
    /// for a running one, at its next start for a stopped one. Every other copy of a hub
    /// detaches, keeping its rules, but those of profiles this machine could not take and of
    /// those `unread`.
    pub async fn sync_hub_profiles(
        &self,
        hub: &str,
        tenure: &str,
        profiles: &[HubProfile],
        unread: &[UnreadHubProfile],
    ) -> Result<Vec<MirrorReport>, RegistryError> {
        let _turn = self.firewall_turn().await;
        let local = self.with_store(|store| store.profiles()).await?;
        let Planned {
            desired,
            kept,
            taken,
            mut reports,
        } = planned(hub, profiles, unread, &local);
        let (hub_id, tenure_id) = (hub.to_owned(), tenure.to_owned());
        let synced = self
            .with_store(move |store| {
                store.sync_mirrors(&hub_id, &tenure_id, &desired, &kept, now_millis())
            })
            .await?;
        detached(hub, &synced.detached);
        for (plan, profile) in synced.plans.into_iter().zip(taken) {
            let outcome =
                self.mirror(&plan, profile)
                    .await
                    .unwrap_or_else(|error| MirrorOutcome::Failed {
                        reason: error.to_string(),
                        retrying: true,
                    });
            tracing::info!(%hub, profile = %profile.id, revision = profile.revision, changed = matches!(plan, MirrorPlan::Changed(_)), ?outcome, "updated a hub firewall profile");
            reports.push(MirrorReport {
                id: profile.id,
                revision: profile.revision,
                outcome,
            });
        }
        Ok(reports)
    }

    /// Replaces the policy of a changed copy, unless that lets a computer nobody reviewed reach
    /// more, and answers how each computer that follows it stands.
    async fn mirror(
        &self,
        plan: &MirrorPlan,
        profile: &HubProfile,
    ) -> Result<MirrorOutcome, RegistryError> {
        let copy = plan.profile();
        let mut targets = Vec::new();
        let mut followers = Vec::new();
        for computer in self.list().await? {
            if let Some(saved) = self.stored_firewall(computer.record.id).await?
                && saved.profile == Some(copy.id)
            {
                targets.push(FirewallTarget {
                    id: computer.record.id,
                    boot: computer.lifecycle.boot,
                    revision: saved.revision,
                });
                followers.push(computer);
            }
        }
        let ids: Vec<ComputerId> = targets.iter().map(|target| target.id).collect();
        let held_back = unreviewed(plan, profile, &ids)?;
        let views = match plan {
            MirrorPlan::Changed(_)
                if !held_back && !targets.is_empty() && !self.backend.supports_firewall() =>
            {
                return Err(RegistryError::Invalid(UNAVAILABLE.to_owned()));
            }
            MirrorPlan::Changed(_) if !held_back => {
                let digest = Some(profile.digest.clone());
                self.apply_shared(
                    copy.id,
                    copy.revision,
                    targets,
                    profile.policy.clone(),
                    digest,
                )
                .await?["computers"]
                    .take()
            }
            _ => {
                let mut views = Vec::new();
                for computer in &followers {
                    views.push(self.network_view(computer).await?);
                }
                Value::Array(views)
            }
        };
        let computers = serde_json::from_value(views)
            .map_err(|error| RegistryError::Invalid(error.to_string()))?;
        Ok(match held_back {
            true => MirrorOutcome::Unreviewed { computers },
            false => MirrorOutcome::Applied { computers },
        })
    }
}

/// Whether `plan` changes a copy's rules to `profile`'s, which let a computer reach more, while
/// one of `followers` is not among the computers reviewed to take them.
fn unreviewed(
    plan: &MirrorPlan,
    profile: &HubProfile,
    followers: &[ComputerId],
) -> Result<bool, RegistryError> {
    let MirrorPlan::Changed(copy) = plan else {
        return Ok(false);
    };
    let unseen: Vec<&ComputerId> = followers
        .iter()
        .filter(|follower| !profile.reviewed.contains(follower))
        .collect();
    if unseen.is_empty() || !Policy::parse(&copy.policy)?.widens(&profile.policy)? {
        return Ok(false);
    }
    tracing::warn!(profile = %profile.id, revision = profile.revision, computers = ?unseen, "held back hub firewall rules that would let computers nobody reviewed reach more");
    Ok(true)
}

/// [`Computers::sync_hub_profiles`] on a machine whose runtime is not installed, where no computer
/// runs: a copy whose rules changed reaches each computer that follows it at its next start.
pub fn sync_stored_hub_profiles(
    store: &mut ComputerStore,
    hub: &str,
    tenure: &str,
    profiles: &[HubProfile],
    unread: &[UnreadHubProfile],
) -> Result<Vec<MirrorReport>, RegistryError> {
    let local = store.profiles()?;
    let Planned {
        desired,
        kept,
        taken,
        mut reports,
    } = planned(hub, profiles, unread, &local);
    let synced = store.sync_mirrors(hub, tenure, &desired, &kept, now_millis())?;
    detached(hub, &synced.detached);
    let records = store.list()?;
    for (plan, profile) in synced.plans.into_iter().zip(taken) {
        let copy = plan.profile();
        let mut followers = Vec::new();
        for record in &records {
            if store
                .firewall(record.id)?
                .is_some_and(|saved| saved.profile == Some(copy.id))
            {
                followers.push(record);
            }
        }
        let ids: Vec<ComputerId> = followers.iter().map(|record| record.id).collect();
        let held_back = unreviewed(&plan, profile, &ids)?;
        let applied = match plan {
            MirrorPlan::Changed(_) if !held_back => {
                let policy = profile.policy.to_json()?;
                store.update_mirror(
                    copy.id,
                    copy.revision,
                    &ids,
                    &policy,
                    &profile.digest,
                    now_millis(),
                )
            }
            _ => Ok(()),
        };
        let computers = followers
            .into_iter()
            .map(|record| ComputerOutcome {
                id: record.id,
                name: record.name.clone(),
                status: NEXT_START.to_owned(),
                error: None,
            })
            .collect();
        let outcome = match applied {
            Ok(()) if held_back => MirrorOutcome::Unreviewed { computers },
            Ok(()) => MirrorOutcome::Applied { computers },
            Err(error) => MirrorOutcome::Failed {
                reason: error.to_string(),
                retrying: true,
            },
        };
        tracing::info!(%hub, profile = %profile.id, revision = profile.revision, ?outcome, "updated a hub firewall profile while no computer runs");
        reports.push(MirrorReport {
            id: profile.id,
            revision: profile.revision,
            outcome,
        });
    }
    Ok(reports)
}

/// What a sync asks of the store: the copies this machine takes, the profiles it could not, whose
/// copies keep what they hold, the profiles taken in order, and a report for each one not taken.
struct Planned<'a> {
    desired: Vec<HubMirror>,
    kept: Vec<HubFirewallProfileId>,
    taken: Vec<&'a HubProfile>,
    reports: Vec<MirrorReport>,
}

fn planned<'a>(
    hub: &str,
    profiles: &'a [HubProfile],
    unread: &[UnreadHubProfile],
    local: &[FirewallProfile],
) -> Planned<'a> {
    let mut planned = Planned {
        desired: Vec::new(),
        kept: unread.iter().map(|profile| profile.id).collect(),
        taken: Vec::new(),
        reports: unread
            .iter()
            .map(|profile| {
                tracing::warn!(%hub, profile = %profile.id, revision = profile.revision, reason = %profile.reason, "could not read a hub firewall profile");
                MirrorReport {
                    id: profile.id,
                    revision: profile.revision,
                    outcome: MirrorOutcome::Failed {
                        reason: profile.reason.clone(),
                        retrying: false,
                    },
                }
            })
            .collect(),
    };
    for profile in profiles {
        match mirrored(profile) {
            Ok(policy) => {
                planned.desired.push(HubMirror {
                    profile: profile.id,
                    name: profile.name.clone(),
                    policy,
                    digest: profile.digest.clone(),
                    adopt: adoptable(local, profile),
                });
                planned.taken.push(profile);
            }
            Err(reason) => {
                tracing::warn!(%hub, profile = %profile.id, revision = profile.revision, %reason, "could not take a hub firewall profile");
                planned.kept.push(profile.id);
                planned.reports.push(MirrorReport {
                    id: profile.id,
                    revision: profile.revision,
                    outcome: MirrorOutcome::Failed {
                        reason,
                        retrying: false,
                    },
                });
            }
        }
    }
    planned
}

fn detached(hub: &str, profiles: &[FirewallProfile]) {
    for profile in profiles {
        tracing::info!(%hub, profile = %profile.id, name = %profile.name, "detached a hub firewall profile, keeping its rules");
    }
}

/// This machine's own profile `profile` names to adopt, while it is local, at the revision named,
/// and holds rules of the same digest.
fn adoptable(local: &[FirewallProfile], profile: &HubProfile) -> Option<(FirewallProfileId, u64)> {
    let adopt = profile.adopt?;
    local
        .iter()
        .find(|found| {
            found.id == adopt.profile
                && found.revision == adopt.revision
                && found.source == ProfileSource::Local
                && Policy::parse(&found.policy)
                    .and_then(|policy| policy.digest())
                    .is_ok_and(|digest| digest == profile.digest)
        })
        .map(|found| (found.id, found.revision))
}
