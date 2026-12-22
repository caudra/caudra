use std::env::consts::ARCH;

use caudra_config::computers::ComputerNetwork;
use caudra_storage::computers::{
    ComputerKind, ComputerRecord, Firewall, Intent, Lifecycle, Origin, Template,
};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};

use super::{GIB, INVALID, Kind, Phase, Stage, TRANSFER_PROTOCOL, invalid, storage};
use crate::backend::{BackendError, FreshSource};
use crate::catalog::oci_arch;
use crate::firewall::Policy;
use crate::name;
use crate::registry::templates::claim;
use crate::registry::{
    Computer, ComputerSettings, Computers, RegistryError, decode, volatile_desktop,
};

const ADOPT: &str = "transfer:adopt";
const CHANGED: &str = "the computer changed after review; check the transfer again";
const WRONG_JOB: &str = "another transfer owns this computer";
const NOT_VERIFIED: &str = "verify this import before registering it";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallBinding {
    Inline(Policy),
}

impl FirewallBinding {
    fn resolve(
        settings: &ComputerSettings,
        firewall: Option<Firewall>,
    ) -> Result<Self, RegistryError> {
        let policy = match firewall {
            Some(saved) => Policy::parse(&saved.policy)?,
            None if settings.network == ComputerNetwork::Public => Policy::internet(),
            None => Policy::offline(),
        };
        Ok(Self::Inline(policy))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub id: ComputerId,
    pub name: String,
    pub kind: ComputerKind,
    pub running: bool,
    pub busy: bool,
    pub boot: u64,
    pub revision: u64,
    pub settings_revision: u64,
    pub firewall_revision: u64,
    pub firewall: FirewallBinding,
    pub size_bytes: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Review {
    pub protocol: u32,
    pub arch: String,
    pub free_bytes: u64,
    pub computers: Vec<Candidate>,
    pub templates: Vec<Template>,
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
    async fn candidate(&self, computer: Computer) -> Result<Candidate, RegistryError> {
        let id = computer.record.id;
        let settings = &computer.settings;
        let state = &computer.lifecycle;
        let firewall = FirewallBinding::resolve(settings, self.stored_firewall(id).await?)?;
        Ok(Candidate {
            id,
            name: computer.record.name,
            kind: state.kind,
            running: computer.state.is_some_and(|s| s.is_up()),
            busy: state.pending.is_some()
                || computer.progress.is_some()
                || computer.state.is_none(),
            boot: state.boot,
            revision: state.revision,
            settings_revision: settings.revision,
            firewall_revision: state.firewall_revision,
            firewall,
            size_bytes: u64::from(
                settings
                    .disk_gib
                    .saturating_add(settings.home_gib.unwrap_or_default()),
            ) * GIB,
        })
    }

    pub async fn transfer_review(&self) -> Result<Review, RegistryError> {
        let mut computers = Vec::new();
        for computer in self.list().await? {
            computers.push(self.candidate(computer).await?);
        }
        Ok(Review {
            protocol: TRANSFER_PROTOCOL,
            arch: oci_arch(ARCH).into(),
            free_bytes: self.backend.free_bytes()?,
            computers,
            templates: self.templates().await?,
        })
    }

    pub async fn stop_for_export(&self, request: &ExportClaim) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let source = &request.source;
        let (record, _lock) = self.lease(&source.name, Some(&source.id)).await?;
        let computer = self.get(&source.name).await?;
        let state = computer.lifecycle.clone();
        if source.busy
            || source.kind != ComputerKind::Independent
            || &self.candidate(computer).await? != source
        {
            return Err(invalid(CHANGED));
        }
        let plan = serde_json::to_string(request).map_err(invalid)?;
        self.begin_operation(&state, Intent::Export, Some(plan))
            .await?;
        self.halt(&record, &state).await?;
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
        if self
            .with_store(move |store| store.lifecycle(id))
            .await?
            .is_none()
        {
            return Ok(());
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
        } else if remove {
            return Err(invalid(WRONG_JOB));
        } else if state.revision != source.revision.saturating_add(2) || state.boot != source.boot {
            return Ok(());
        }
        if source.running && !self.backend.info(&record.name).await?.state.is_up() {
            let start = if volatile_desktop(&decode(&record)?) {
                self.start_private(&record, &self.lifecycle(id).await?, None)
                    .await
            } else {
                let _capacity = self.ensure_capacity().await?;
                self.start_independent(&record, None).await.map(drop)
            };
            if let Err(error) = start {
                self.begin_operation(
                    &self.lifecycle(id).await?,
                    Intent::Export,
                    Some(serde_json::to_string(request).map_err(invalid)?),
                )
                .await?;
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn adopt_import(&self, id: ComputerId, name: &str) -> Result<(), RegistryError> {
        name::validate(name)?;
        let mut stage = Stage::open(&self.staging()?, id)?;
        if stage.journal.phase != Phase::Verified {
            return Err(invalid(NOT_VERIFIED));
        }
        let manifest = stage.manifest()?;
        if !matches!(manifest.kind, Kind::Independent) {
            return Err(invalid(INVALID));
        }
        let source: ComputerRecord =
            serde_json::from_value(manifest.record["computer"].clone()).map_err(invalid)?;
        let settings = decode(&source)?;
        if settings.disk_gib != manifest.root_gib
            || settings.home_gib.is_some() != stage.imported()?.home.is_some()
        {
            return Err(invalid(INVALID));
        }
        settings.admin.check(&settings.capabilities)?;
        let mut record = self.clone_record(&source, ComputerKind::Independent, name, None)?;
        record.id = id;
        let _lifecycle = self.lifecycle.lock().await;
        let _lock = self.operation_lock(id, name).await?;
        self.absent(name).await?;
        stage.journal.phase = Phase::Adopting;
        stage.save()?;
        self.with_store(move |store| {
            store.insert_as(
                &record,
                &Origin::Independent { from: None },
                &claim(Some(ADOPT.into())),
            )
        })
        .await?;
        Ok(())
    }

    pub async fn activate_import(&self, id: ComputerId, start: bool) -> Result<(), RegistryError> {
        let mut stage = Stage::open(&self.staging()?, id)?;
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
        let firewall =
            serde_json::from_value(manifest.record["firewall"].clone()).map_err(invalid)?;
        let FirewallBinding::Inline(policy) =
            FirewallBinding::resolve(&decode(&source)?, firewall)?;
        let capture = stage.imported()?.capture.ok_or_else(|| invalid(INVALID))?;
        let fresh = (FreshSource::Capture(capture), decode(&record)?.admin);
        let _capacity = self.ensure_capacity().await?;
        // The SDK materializes a snapshot by launching it. Keep the create fence until
        // that first boot has prepared the private control files and restored the power state.
        if let Err(error) = self
            .boot_private(&record, &state, Some(fresh), Some(policy))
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
            self.end_boot(&record, &state, false).await?;
        }
        stage.journal.phase = Phase::Adopted;
        stage.save()
    }

    pub async fn commit_import(&self, id: ComputerId, start: bool) -> Result<(), RegistryError> {
        let root = self.staging()?;
        // A lost commit reply can outlive the staging directory. Never infer success
        // from the missing stage alone: registration must have released its fence.
        if !root.join(id.to_string()).try_exists().map_err(storage)? {
            let state = self.lifecycle(id).await?;
            return if state.kind == ComputerKind::Independent && !adopting(&state) {
                Ok(())
            } else {
                Err(invalid(NOT_VERIFIED))
            };
        }
        let mut stage = Stage::open(&root, id)?;
        if !matches!(stage.journal.phase, Phase::Adopted | Phase::Committed) {
            return Err(invalid(NOT_VERIFIED));
        }
        let _lifecycle = self.lifecycle.lock().await;
        let record = self.record_of(id).await?;
        let _lock = self.operation_lock(id, &record.name).await?;
        let state = self.lifecycle(id).await?;
        if !adopting(&state) {
            return if stage.journal.phase == Phase::Committed {
                Ok(())
            } else {
                Err(invalid(WRONG_JOB))
            };
        }
        if start && !self.backend.info(&record.name).await?.state.is_up() {
            let _capacity = self.ensure_capacity().await?;
            self.boot_private(&record, &state, None, None).await?;
        }
        if self.backend.info(&record.name).await?.state.is_up() != start {
            return Err(invalid(CHANGED));
        }
        stage.journal.phase = Phase::Committed;
        stage.save()?;
        self.finish_operation(state.lease().ok_or_else(|| invalid(WRONG_JOB))?, start)
            .await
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
