use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::ARCH;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use caudra_config::computers::ComputerNetwork;
use caudra_storage::computers::{
    BootPurpose, ComputerKind, ComputerRecord, Firewall, FirewallProfile, FirewallProfileId,
    Intent, Lifecycle, Mirror, Origin, ProfileSource, Template,
};
use caudra_storage::id::{ComputerId, HubFirewallProfileId, SpaceId};
use caudra_storage::spaces::{GENERAL, ItemKind};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::{GIB, INVALID, Kind, Phase, Published, Stage, TRANSFER_PROTOCOL, invalid, storage};
use crate::backend::{BackendError, FreshSource, Usage};
use crate::catalog::oci_arch;
use crate::firewall::Policy;
use crate::name;
use crate::registry::network::{FirstFirewall, unconfirmed};
use crate::registry::templates::{claim, runtime};
use crate::registry::{
    Computer, ComputerSettings, Computers, RegistryError, decode, volatile_desktop,
};

const ADOPT: &str = "transfer:adopt";
const CHANGED: &str = "the computer changed after review; check the transfer again";
/// Why a move skips a computer that runs Caudra inside it.
pub const ENROLLED: &str = "Caudra is enabled inside this computer, and its pairing and sessions can't move. Copy the computer instead.";
const WRONG_JOB: &str = "another transfer owns this computer";
const NOT_VERIFIED: &str = "verify this import before registering it";
const UNCONFIRMED: &str = "This computer's firewall has a change it hasn't applied yet. Start it once or review its firewall, then try again.";
const LOCAL_PROFILE: &str =
    "Firewall profiles stay on their machine, so the copy gets the same rules of its own.";
pub(super) const RECEIPT_PREFIX: &str = "settled-";
const RECEIPT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallBinding {
    Inline(Policy),
    /// The target's copy of the same hub profile, holding the same rules.
    HubProfile(HubCopy),
}

/// Where the source's rules come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FirewallOrigin {
    Own,
    Profile {
        id: FirewallProfileId,
        revision: u64,
        name: String,
        /// Set when the profile is a hub profile's copy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hub: Option<HubCopy>,
    },
}

/// A machine's copy of a hub firewall profile: the hub, the profile's id there, and the digest
/// of the rules the copy holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubCopy {
    pub hub: String,
    pub profile: HubFirewallProfileId,
    pub digest: String,
}

impl HubCopy {
    fn of(profile: &FirewallProfile) -> Result<Option<Self>, RegistryError> {
        let ProfileSource::Hub {
            hub, profile: id, ..
        } = &profile.source
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            hub: hub.clone(),
            profile: *id,
            digest: Policy::parse(&profile.policy)?.digest()?,
        }))
    }
}

/// What the destination's firewall will be, and why it differs from the source's binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallMapping {
    pub source: FirewallOrigin,
    pub destination: FirewallBinding,
    pub reason: Option<String>,
    /// A saved change no boot confirmed, which a transfer refuses to carry.
    pub unconfirmed: bool,
}

impl FirewallMapping {
    pub fn check(&self) -> Result<(), RegistryError> {
        if self.unconfirmed {
            Err(RegistryError::Invalid(UNCONFIRMED.into()))
        } else {
            Ok(())
        }
    }

    /// The mapping onto `machine`, which holds `copies`: a computer that follows a hub profile
    /// follows the copy there that holds the same rules, and takes its rules as its own when
    /// there is none.
    pub fn onto(&self, machine: &str, copies: &[HubCopy]) -> Self {
        let FirewallOrigin::Profile {
            name,
            hub: Some(followed),
            ..
        } = &self.source
        else {
            return self.clone();
        };
        let held = copies
            .iter()
            .find(|copy| copy.hub == followed.hub && copy.profile == followed.profile);
        let (destination, reason) = match held {
            Some(copy) if copy.digest == followed.digest => {
                (FirewallBinding::HubProfile(copy.clone()), None)
            }
            Some(_) => (
                self.destination.clone(),
                Some(format!(
                    "The copy of hub profile {name} on {machine} has other rules, so the computer keeps its current rules as its own."
                )),
            ),
            None => (
                self.destination.clone(),
                Some(format!(
                    "{machine} doesn't have hub profile {name}, so the computer gets the same rules as its own."
                )),
            ),
        };
        Self {
            destination,
            reason,
            ..self.clone()
        }
    }
}

/// What a settle that released the fence still owes: the restart, unless the computer
/// changed since.
#[derive(Serialize, Deserialize)]
struct Receipt {
    version: u32,
    boot: u64,
    revision: u64,
}

impl Receipt {
    fn path(root: &Path, request: &ExportClaim) -> PathBuf {
        root.join(format!(
            "{RECEIPT_PREFIX}{}-{}",
            request.job, request.source.id
        ))
    }

    fn save(path: &Path, state: &Lifecycle) -> Result<(), RegistryError> {
        let receipt = Self {
            version: RECEIPT_VERSION,
            boot: state.boot,
            revision: state.revision,
        };
        let parent = path.parent().ok_or_else(|| invalid(INVALID))?;
        let mut file = NamedTempFile::new_in(parent).map_err(storage)?;
        file.write_all(&serde_json::to_vec(&receipt).map_err(storage)?)
            .map_err(storage)?;
        file.as_file().sync_all().map_err(storage)?;
        file.persist(path).map_err(storage)?;
        Ok(())
    }

    /// Whether the restart is still owed: the computer has not booted or changed since the
    /// fence came off.
    fn owed(path: &Path, state: &Lifecycle) -> Result<bool, RegistryError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(storage(error)),
        };
        Ok(serde_json::from_slice::<Self>(&bytes).is_ok_and(|receipt| {
            receipt.version == RECEIPT_VERSION
                && receipt.boot == state.boot
                && receipt.revision == state.revision
        }))
    }

    fn remove(path: &Path) -> Result<(), RegistryError> {
        match fs::remove_file(path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(storage(error)),
            _ => Ok(()),
        }
    }
}

/// The rules a computer carries as its own: its saved firewall, or what its network setting
/// allows when it has none.
fn carried(
    settings: &ComputerSettings,
    firewall: Option<Firewall>,
) -> Result<Policy, RegistryError> {
    Ok(match firewall {
        Some(saved) => Policy::parse(&saved.policy)?,
        None if settings.network == ComputerNetwork::Public => Policy::internet(),
        None => Policy::offline(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub id: ComputerId,
    pub name: String,
    pub kind: ComputerKind,
    pub template: Option<ComputerId>,
    pub pinned: Option<u32>,
    pub version: Option<u32>,
    pub running: bool,
    pub busy: bool,
    /// The runtime no longer finds its disk.
    #[serde(default)]
    pub missing: bool,
    /// Caudra runs inside it, with a pairing and sessions a move would leave behind.
    #[serde(default)]
    pub enrolled: bool,
    pub boot: u64,
    pub revision: u64,
    pub settings_revision: u64,
    pub firewall_revision: u64,
    pub firewall: FirewallMapping,
    /// The capacity of the disks the transfer carries.
    pub size_bytes: u64,
    /// What those disks hold, which is what the transfer sends. It changes while the
    /// computer runs, so a review compares candidates without it.
    #[serde(default)]
    pub send_bytes: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Review {
    pub protocol: u32,
    #[serde(default)]
    pub mirror_protocol: u32,
    pub arch: String,
    pub free_bytes: u64,
    pub computers: Vec<Candidate>,
    pub templates: Vec<Template>,
    #[serde(default)]
    pub versions: Vec<Published>,
    #[serde(default)]
    pub mirrors: BTreeMap<ComputerId, Vec<Mirror>>,
    /// This machine's copies of hub firewall profiles.
    #[serde(default)]
    pub hub_profiles: Vec<HubCopy>,
    /// The computers this machine keeps in a space other than General.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub outside_general: BTreeSet<ComputerId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportClaim {
    pub job: ComputerId,
    pub to: String,
    pub source: Candidate,
    pub moving: bool,
}

fn owner(state: &Lifecycle) -> Option<ExportClaim> {
    let pending = state.pending.as_ref()?;
    if pending.intent != Intent::Export {
        return None;
    }
    serde_json::from_str(pending.plan.as_deref()?).ok()
}

pub(in crate::registry) fn destination(state: &Lifecycle) -> Option<String> {
    owner(state).map(|claim| claim.to)
}

pub(super) fn adopting(state: &Lifecycle) -> bool {
    state
        .pending
        .as_ref()
        .is_some_and(|p| p.intent == Intent::Create && p.plan.as_deref() == Some(ADOPT))
}

pub(in crate::registry) fn fenced(state: &Lifecycle) -> bool {
    adopting(state)
        || state
            .pending
            .as_ref()
            .is_some_and(|p| p.intent == Intent::Export)
}

pub(super) fn may_capture(state: &Lifecycle, job: Option<ComputerId>) -> bool {
    match job {
        None => state.pending.is_none(),
        Some(id) => owner(state).is_some_and(|claim| claim.job == id),
    }
}

impl Computers {
    pub(super) async fn firewall_mapping(
        &self,
        settings: &ComputerSettings,
        firewall: Option<Firewall>,
    ) -> Result<FirewallMapping, RegistryError> {
        let unconfirmed = match &firewall {
            Some(saved) => unconfirmed(saved, &Policy::parse(&saved.policy)?),
            None => false,
        };
        let profile = match firewall.as_ref().and_then(|saved| saved.profile) {
            Some(id) => self.with_store(move |store| store.profile(id)).await?,
            None => None,
        };
        let (source, reason) = match profile {
            Some(profile) => {
                let hub = HubCopy::of(&profile)?;
                let reason = hub.is_none().then(|| LOCAL_PROFILE.to_owned());
                let origin = FirewallOrigin::Profile {
                    id: profile.id,
                    revision: profile.revision,
                    name: profile.name,
                    hub,
                };
                (origin, reason)
            }
            None => (FirewallOrigin::Own, None),
        };
        Ok(FirewallMapping {
            source,
            destination: FirewallBinding::Inline(carried(settings, firewall)?),
            reason,
            unconfirmed,
        })
    }

    async fn candidate(&self, computer: Computer) -> Result<Candidate, RegistryError> {
        let id = computer.record.id;
        let settings = &computer.settings;
        let state = &computer.lifecycle;
        let firewall = self
            .firewall_mapping(settings, self.stored_firewall(id).await?)
            .await?;
        let home = settings
            .home_gib
            .map(|gib| (id.to_string(), u64::from(gib) * GIB));
        let root = (state.kind != ComputerKind::Linked).then(|| {
            (
                runtime(&computer.record, state),
                u64::from(settings.disk_gib) * GIB,
            )
        });
        let mut size_bytes = 0u64;
        let mut send_bytes = 0u64;
        for (disk, capacity) in [
            root.as_ref()
                .map(|(name, gib)| (Usage::Computer(name), *gib)),
            home.as_ref().map(|(id, gib)| (Usage::Home(id), *gib)),
        ]
        .into_iter()
        .flatten()
        {
            size_bytes = size_bytes.saturating_add(capacity);
            send_bytes =
                send_bytes.saturating_add(self.backend.usage(disk).await.unwrap_or(capacity));
        }
        Ok(Candidate {
            id,
            name: computer.record.name,
            kind: state.kind,
            template: state.template,
            pinned: state.pinned,
            version: match (state.kind, state.template, state.pinned) {
                (ComputerKind::Linked, Some(template), None) => self
                    .with_store(move |store| store.template(template))
                    .await?
                    .and_then(|t| t.current),
                _ => state.pinned,
            },
            running: computer.state.is_some_and(|s| s.is_up()),
            busy: state.pending.is_some() || computer.progress.is_some(),
            missing: computer.state.is_none(),
            enrolled: self
                .with_store(move |store| store.node_enrollment(id))
                .await?
                .is_some(),
            boot: state.boot,
            revision: state.revision,
            settings_revision: settings.revision,
            firewall_revision: state.firewall_revision,
            firewall,
            size_bytes,
            send_bytes,
        })
    }

    pub async fn transfer_review(&self) -> Result<Review, RegistryError> {
        let mut computers = Vec::new();
        let mut outside_general = BTreeSet::new();
        let listed = self.list().await?;
        let spaces = self.with_store(|store| store.spaces()).await?;
        for computer in listed {
            let id = computer.record.id;
            if spaces.home(ItemKind::Computer, &id.to_string()) != GENERAL {
                outside_general.insert(id);
            }
            computers.push(self.candidate(computer).await?);
        }
        let templates = self.templates().await?;
        let mut versions = Vec::new();
        let mut mirrors = BTreeMap::new();
        for t in &templates {
            let id = t.id;
            versions.extend(self.published(id).await?);
            mirrors.insert(
                id,
                self.with_store(move |store| store.mirrors(id, None))
                    .await?,
            );
        }
        let mut hub_profiles = Vec::new();
        for profile in self.with_store(|store| store.profiles()).await? {
            hub_profiles.extend(HubCopy::of(&profile)?);
        }
        Ok(Review {
            protocol: TRANSFER_PROTOCOL,
            mirror_protocol: TRANSFER_PROTOCOL,
            arch: oci_arch(ARCH).into(),
            free_bytes: self.backend.free_bytes()?,
            computers,
            templates,
            versions,
            mirrors,
            hub_profiles,
            outside_general,
        })
    }

    pub async fn stop_for_export(&self, request: &ExportClaim) -> Result<(), RegistryError> {
        request.source.firewall.check()?;
        if request.moving && request.source.enrolled {
            return Err(invalid(ENROLLED));
        }
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let source = &request.source;
        let (record, _lock) = self.lease(&source.name, Some(&source.id)).await?;
        let computer = self.get(&source.name).await?;
        let state = computer.lifecycle.clone();
        let current = Candidate {
            send_bytes: source.send_bytes,
            ..self.candidate(computer).await?
        };
        if source.busy
            || source.missing
            || source.kind == ComputerKind::Disposable
            || (source.kind == ComputerKind::Draft && request.moving)
            || current != *source
        {
            return Err(invalid(CHANGED));
        }
        let plan = serde_json::to_string(request).map_err(invalid)?;
        self.begin_operation(&state, Intent::Export, Some(plan))
            .await?;
        if state.kind == ComputerKind::Linked {
            self.end_boot(&record, &state, true).await?;
        } else {
            self.halt(&record, &state).await?;
        }
        if record.desktop_port.is_some() {
            self.retire_disk_password(&record).await?;
        }
        Ok(())
    }

    /// A node cannot decide by age whether the destination has already started. Only the
    /// hub that presents the original claim can release the fence or retire the source.
    pub async fn settle_export(
        &self,
        request: &ExportClaim,
        remove: bool,
    ) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let source = &request.source;
        let id = source.id;
        let receipt = Receipt::path(&self.staging()?, request);
        if self
            .with_store(move |store| store.lifecycle(id))
            .await?
            .is_none()
        {
            return Receipt::remove(&receipt);
        }
        let (record, _lock) = self.lock_expected(&source.name, Some(&id), true).await?;
        let state = self.lifecycle(id).await?;
        if let Some(lease) = state.lease() {
            if owner(&state).as_ref() != Some(request) {
                return if remove {
                    Err(invalid(WRONG_JOB))
                } else {
                    Ok(())
                };
            }
            if remove {
                if !request.moving {
                    return Err(invalid(WRONG_JOB));
                }
                return self.discard_private(&record, &state).await;
            }
            self.finish_operation(lease, false).await?;
            if !source.running {
                return Ok(());
            }
            Receipt::save(&receipt, &self.lifecycle(id).await?)?;
        } else if remove {
            return Err(invalid(WRONG_JOB));
        } else if !Receipt::owed(&receipt, &state)? {
            return Receipt::remove(&receipt);
        }
        if state.kind == ComputerKind::Linked
            || !self
                .backend
                .info(&runtime(&record, &state))
                .await?
                .state
                .is_up()
        {
            let start = if volatile_desktop(&decode(&record)?) {
                self.start_private(
                    &record,
                    &self.lifecycle(id).await?,
                    None,
                    BootPurpose::Normal,
                )
                .await
            } else {
                let _capacity = self.ensure_capacity().await?;
                self.start_independent(&record, None, BootPurpose::Normal)
                    .await
                    .map(drop)
            };
            if let Err(error) = start {
                self.begin_operation(
                    &self.lifecycle(id).await?,
                    Intent::Export,
                    Some(serde_json::to_string(request).map_err(invalid)?),
                )
                .await?;
                Receipt::remove(&receipt)?;
                return Err(error);
            }
        }
        Receipt::remove(&receipt)
    }

    pub async fn adopt_import(
        &self,
        id: ComputerId,
        name: &str,
        job: Option<ComputerId>,
    ) -> Result<(), RegistryError> {
        name::validate(name)?;
        let mut stage = Stage::open(&self.staging()?, id)?;
        stage.owned_by(job)?;
        if stage.journal.phase != Phase::Verified {
            return Err(invalid(NOT_VERIFIED));
        }
        let manifest = stage.manifest()?;
        let kind = match manifest.kind {
            Kind::Independent => ComputerKind::Independent,
            Kind::Linked => ComputerKind::Linked,
            Kind::Draft => ComputerKind::Draft,
            Kind::Template => return Err(invalid(INVALID)),
        };
        let lifecycle: Lifecycle =
            serde_json::from_value(manifest.record["lifecycle"].clone()).map_err(invalid)?;
        let source: ComputerRecord =
            serde_json::from_value(manifest.record["computer"].clone()).map_err(invalid)?;
        let settings = decode(&source)?;
        if lifecycle.kind != kind
            || (kind == ComputerKind::Linked && lifecycle.template.is_none())
            || (kind != ComputerKind::Linked && settings.disk_gib != manifest.root_gib)
            || settings.home_gib.is_some() != stage.imported()?.home.is_some()
        {
            return Err(invalid(INVALID));
        }
        settings.admin.check(&settings.capabilities)?;
        let space: Option<SpaceId> =
            serde_json::from_value(manifest.record["space"].clone()).map_err(invalid)?;
        let mut record = self.clone_record(&source, kind, name, None)?;
        record.id = id;
        let _lifecycle = self.lifecycle.lock().await;
        let _lock = self.operation_lock(id, name).await?;
        self.absent(name).await?;
        stage.journal.phase = Phase::Adopting;
        stage.save()?;
        self.with_store(move |store| {
            let claim = claim(Some(ADOPT.into()));
            if kind == ComputerKind::Draft {
                return store
                    .create_template(&record, &record.name, &claim)
                    .map(|(_, lease)| lease);
            }
            let origin = match lifecycle.template.filter(|_| kind == ComputerKind::Linked) {
                Some(template) => Origin::Linked {
                    template,
                    pinned: lifecycle.pinned,
                },
                None => Origin::Independent { from: None },
            };
            store.insert_as(&record, &origin, space.unwrap_or(GENERAL), &claim)
        })
        .await?;
        Ok(())
    }

    pub async fn activate_import(
        &self,
        id: ComputerId,
        start: bool,
        job: Option<ComputerId>,
    ) -> Result<(), RegistryError> {
        let mut stage = Stage::open(&self.staging()?, id)?;
        stage.owned_by(job)?;
        if stage.journal.phase != Phase::Adopting {
            return Err(invalid(NOT_VERIFIED));
        }
        let _lifecycle = self.lifecycle.lock().await;
        let record = self.record_of(id).await?;
        let _lock = self.operation_lock(id, &record.name).await?;
        let state = self.lifecycle(id).await?;
        if !adopting(&state) {
            return Err(invalid(WRONG_JOB));
        }
        let manifest = stage.manifest()?;
        let source: ComputerRecord =
            serde_json::from_value(manifest.record["computer"].clone()).map_err(invalid)?;
        let firewall: Option<Firewall> =
            serde_json::from_value(manifest.record["firewall"].clone()).map_err(invalid)?;
        if let Some(saved) = &firewall
            && unconfirmed(saved, &Policy::parse(&saved.policy)?)
        {
            return Err(invalid(UNCONFIRMED));
        }
        let origin: Option<FirewallOrigin> =
            serde_json::from_value(manifest.record["firewall_source"].clone()).map_err(invalid)?;
        let first = match self.held_copy(origin).await? {
            Some(copy) => FirstFirewall::Profile(copy),
            None => FirstFirewall::Own(carried(&decode(&source)?, firewall)?),
        };
        let fresh = if state.kind == ComputerKind::Linked {
            let version =
                serde_json::from_value(manifest.record["version"].clone()).map_err(invalid)?;
            self.source_for(
                &record,
                &state.lease().ok_or_else(|| invalid(WRONG_JOB))?,
                Some(version),
            )
            .await?
        } else {
            let capture = stage.imported()?.capture.ok_or_else(|| invalid(INVALID))?;
            (FreshSource::Capture(capture), decode(&record)?.admin)
        };
        let _capacity = self.ensure_capacity().await?;
        // The SDK materializes a snapshot by launching it. Keep the create fence until
        // that first boot has prepared the private control files and restored the power state.
        if let Err(error) = self
            .boot_private(&record, &state, Some(fresh), Some(first))
            .await
        {
            if matches!(
                error,
                RegistryError::Backend(BackendError::AlreadyExists(_))
            ) {
                self.drop_private_record(&record, state.kind).await?;
            }
            return Err(error);
        }
        if !start {
            self.end_boot(&record, &state, state.kind == ComputerKind::Linked)
                .await?;
        }
        stage.journal.phase = Phase::Adopted;
        stage.save()
    }

    /// Registration takes the disks over, so the stage goes with it.
    pub async fn commit_import(
        &self,
        id: ComputerId,
        start: bool,
        job: Option<ComputerId>,
    ) -> Result<(), RegistryError> {
        let root = self.staging()?;
        // A lost commit reply can outlive the staging directory. Never infer success
        // from the missing stage alone: registration must have released its fence.
        if !root.join(id.to_string()).try_exists().map_err(storage)? {
            let state = self.lifecycle(id).await?;
            return if !adopting(&state) {
                Ok(())
            } else {
                Err(invalid(NOT_VERIFIED))
            };
        }
        let mut stage = Stage::open(&root, id)?;
        stage.owned_by(job)?;
        if !matches!(stage.journal.phase, Phase::Adopted | Phase::Committed) {
            return Err(invalid(NOT_VERIFIED));
        }
        let _lifecycle = self.lifecycle.lock().await;
        let record = self.record_of(id).await?;
        let _lock = self.operation_lock(id, &record.name).await?;
        let state = self.lifecycle(id).await?;
        if !adopting(&state) {
            return if stage.journal.phase == Phase::Committed {
                self.cleanup(&stage).await
            } else {
                Err(invalid(WRONG_JOB))
            };
        }
        let name = runtime(&record, &state);
        if start && !self.backend.info(&name).await?.state.is_up() {
            let _capacity = self.ensure_capacity().await?;
            self.boot_private(&record, &state, None, None).await?;
        }
        if (start || state.kind != ComputerKind::Linked)
            && self.backend.info(&name).await?.state.is_up() != start
        {
            return Err(invalid(CHANGED));
        }
        stage.journal.phase = Phase::Committed;
        stage.save()?;
        self.finish_operation(state.lease().ok_or_else(|| invalid(WRONG_JOB))?, start)
            .await?;
        self.cleanup(&stage).await
    }

    /// This machine's copy of the hub profile `origin` follows, while it holds the same rules.
    async fn held_copy(
        &self,
        origin: Option<FirewallOrigin>,
    ) -> Result<Option<FirewallProfile>, RegistryError> {
        let Some(FirewallOrigin::Profile {
            hub: Some(followed),
            ..
        }) = origin
        else {
            return Ok(None);
        };
        for profile in self.with_store(|store| store.profiles()).await? {
            if HubCopy::of(&profile)?.as_ref() == Some(&followed) {
                return Ok(Some(profile));
            }
        }
        Ok(None)
    }

    pub(super) async fn undo_adoption(&self, id: ComputerId) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let Some(state) = self.with_store(move |store| store.lifecycle(id)).await? else {
            return Ok(());
        };
        if !adopting(&state) {
            return Err(invalid(WRONG_JOB));
        }
        let record = self.record_of(id).await?;
        let _lock = self.operation_lock(id, &record.name).await?;
        self.discard_private(&record, &state).await
    }
}
