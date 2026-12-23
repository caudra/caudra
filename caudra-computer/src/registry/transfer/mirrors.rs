use std::collections::BTreeMap;

use caudra_storage::computers::{
    ComputerRecord, Intent, Lifecycle, Mirror, ReviewedFollower, SystemState, Template,
    TemplateSource, TemplateSystem,
};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{INVALID, Kind, NOT_PUBLISHED, Phase, Stage, invalid};
use crate::backend::Usage;
use crate::firewall::Policy;
use crate::name;
use crate::registry::templates::{SystemDisk, claim, private_record};
use crate::registry::{Computers, RegistryError, decode, free_loopback_port};

const INDEPENDENT: &str = "mirror:independent";
const NOT_DETACHED: &str = "Detach this mirror before making it an independent template.";
const NOT_INSTALLED: &str = "the new version is not on this machine yet";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Published {
    pub template: ComputerId,
    pub version: u32,
    /// What the version's disk holds, which is what a mirror receives.
    pub size_bytes: u64,
    pub digest: String,
    pub kept_for_pinned: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum MirrorAction {
    Install {
        import: ComputerId,
        home: String,
        /// The home machine's label, which people on the mirror machine see.
        home_label: String,
        name: String,
        template: ComputerId,
        version: u32,
    },
    Save {
        template: ComputerId,
        revision: u64,
        mirror: Mirror,
    },
    Reconcile {
        template: ComputerId,
        current: Option<u32>,
        published: Vec<u32>,
    },
    Restart {
        template: ComputerId,
        version: u32,
        followers: Vec<ReviewedFollower>,
    },
    Stop {
        template: ComputerId,
        node: String,
    },
    Forget {
        template: ComputerId,
        node: String,
    },
    Detach {
        template: ComputerId,
    },
    MakeIndependent {
        template: ComputerId,
        revision: u64,
        /// The version the new draft starts from, the newest published one when unset.
        #[serde(default)]
        version: Option<u32>,
    },
}

pub(in crate::registry) fn making_independent(state: &Lifecycle) -> bool {
    state
        .pending
        .as_ref()
        .is_some_and(|p| p.intent == Intent::Create && p.plan.as_deref() == Some(INDEPENDENT))
}

impl Computers {
    pub(super) async fn published(
        &self,
        template: ComputerId,
    ) -> Result<Vec<Published>, RegistryError> {
        let mut published = Vec::new();
        for system in self.systems(template).await? {
            if system.state == SystemState::Published
                && let Some(version) = system.version
            {
                let disk = SystemDisk::read(&system)?;
                let held = self.backend.usage(Usage::Capture(&disk.capture)).await;
                published.push(Published {
                    template,
                    version,
                    size_bytes: held.unwrap_or(system.size_bytes),
                    digest: disk.capture.digest,
                    kept_for_pinned: system.kept_for_pinned,
                });
            }
        }
        Ok(published)
    }

    pub async fn mirror_action(
        &self,
        manager: String,
        action: MirrorAction,
    ) -> Result<Value, RegistryError> {
        match action {
            MirrorAction::Install {
                import,
                home,
                home_label,
                name,
                template,
                version,
            } => {
                let mut stage = Stage::open(&self.staging()?, import)?;
                if !matches!(stage.journal.phase, Phase::Verified | Phase::Mirroring)
                    || !matches!(stage.manifest()?.kind, Kind::Template)
                {
                    return Err(invalid(INVALID));
                }
                name::validate(&name)?;
                let manifest = stage.manifest()?;
                let record = &manifest.record;
                let series: Template =
                    serde_json::from_value(record["template"].clone()).map_err(invalid)?;
                let mut system: TemplateSystem =
                    serde_json::from_value(record["system"].clone()).map_err(invalid)?;
                let mut disk = SystemDisk::read(&system)?;
                let capture = stage.imported()?.capture.ok_or_else(|| invalid(INVALID))?;
                if series.id != template
                    || series.source != TemplateSource::Local
                    || system.template != template
                    || system.version != Some(version)
                    || disk.capture.digest != capture.digest
                    || disk.root_gib != manifest.root_gib
                {
                    return Err(invalid(INVALID));
                }
                disk.capture = capture;
                system.artifact = serde_json::to_string(&disk).map_err(invalid)?;
                let settings =
                    serde_json::from_value(record["settings"].clone()).map_err(invalid)?;
                let mut metadata = private_record(
                    &name,
                    self.backend.kind(),
                    serde_json::from_value(record["image_ref"].clone()).map_err(invalid)?,
                    serde_json::from_value(record["image_digest"].clone()).map_err(invalid)?,
                    &settings,
                )?;
                metadata.id = template;
                metadata.desktop_port = None;
                let _lifecycle = self.lifecycle.lock().await;
                stage.journal.phase = Phase::Mirroring;
                stage.save()?;
                self.with_store(move |store| {
                    store.install_mirror(
                        &manager,
                        &home,
                        &home_label,
                        &metadata,
                        &system,
                        series.current,
                    )
                })
                .await?;
            }
            MirrorAction::Save {
                template,
                revision,
                mirror,
            } => {
                self.with_store(move |store| {
                    store.save_mirror(template, &manager, revision, &mirror)
                })
                .await?
            }
            MirrorAction::Reconcile {
                template,
                current,
                published,
            } => {
                let _lifecycle = self.lifecycle.lock().await;
                let _removal = self.removal.write().await;
                // A retired version stays listed until forgotten, so a retry after a failed
                // removal finds it again, and removing a capture already gone succeeds.
                let retired = self
                    .with_store(move |store| {
                        store.reconcile_mirror(&manager, template, current, &published)
                    })
                    .await?;
                for system in retired {
                    let disk = SystemDisk::read(&system)?;
                    self.backend.remove_capture(&disk.capture).await?;
                    let revision = self.template(template).await?.revision;
                    self.with_store(move |store| store.forget(template, revision, system.id))
                        .await?;
                }
            }
            MirrorAction::Restart {
                template,
                version,
                followers,
            } => {
                if !self
                    .published(template)
                    .await?
                    .iter()
                    .any(|p| p.version == version)
                {
                    return Err(invalid(NOT_INSTALLED));
                }
                let restarted = self.restart_reviewed(template, version, &followers).await?;
                return Ok(json!({"restarted":restarted}));
            }
            MirrorAction::Stop { template, node } => {
                self.with_store(move |store| store.stop_mirror(template, &node, &manager, false))
                    .await?
            }
            MirrorAction::Forget { template, node } => {
                self.with_store(move |store| store.stop_mirror(template, &node, &manager, true))
                    .await?
            }
            MirrorAction::Detach { template } => {
                self.with_store(move |store| store.detach_mirror(template, &manager))
                    .await?
            }
            MirrorAction::MakeIndependent {
                template,
                revision,
                version,
            } => {
                let revision = self.make_independent(template, revision, version).await?;
                return Ok(json!({"revision":revision}));
            }
        }
        Ok(json!({"ok":true}))
    }

    pub(super) async fn mirror_owns_capture(&self, stage: &Stage) -> Result<bool, RegistryError> {
        let series: Template = serde_json::from_value(stage.manifest()?.record["template"].clone())
            .map_err(invalid)?;
        for system in self.systems(series.id).await? {
            if SystemDisk::read(&system)?.capture.group == stage.group() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A mirror has no draft of its own, so the template becomes editable only once a draft
    /// booted from a published version holds a home and a disk of its own.
    pub(in crate::registry) async fn make_independent(
        &self,
        template: ComputerId,
        revision: u64,
        version: Option<u32>,
    ) -> Result<u64, RegistryError> {
        if self.template(template).await?.source != TemplateSource::Detached {
            return Err(invalid(NOT_DETACHED));
        }
        let system = self
            .systems(template)
            .await?
            .into_iter()
            .filter(|s| s.state == SystemState::Published)
            .filter(|s| version.is_none_or(|v| s.version == Some(v)))
            .max_by_key(|s| s.version)
            .ok_or_else(|| invalid(NOT_PUBLISHED))?;
        let mut record = self.record_of(template).await?;
        let settings = decode(&record)?;
        let home_gib = settings.home_gib.ok_or_else(|| invalid(INVALID))?;
        let _lifecycle = self.lifecycle.lock().await;
        let _lock = self.operation_lock(template, &record.name).await?;
        let _capacity = self.ensure_capacity().await?;
        if settings.capabilities.vnc_port.is_some() && record.desktop_port.is_none() {
            let port = Some(free_loopback_port()?);
            let name = record.name.clone();
            self.with_store(move |store| store.set_desktop_port(&name, port))
                .await?;
            record.desktop_port = port;
        }
        let id = system.id;
        let lease = self
            .with_store(move |store| {
                store.begin_independent(template, revision, id, &claim(Some(INDEPENDENT.into())))
            })
            .await?;
        let state = self.lifecycle(template).await?;
        let result = async {
            let source = self.source_for(&record, &lease, system.version).await?;
            self.backend
                .create_home(&template.to_string(), home_gib)
                .await?;
            self.boot_private(
                &record,
                &state,
                Some(source),
                Some(Policy::offline().into()),
            )
            .await
        }
        .await;
        if let Err(error) = result {
            self.undo_independent(&record, &state).await?;
            return Err(error);
        }
        self.with_store(move |store| store.finish_independent(&lease))
            .await
    }

    /// Leaves the template the detached mirror it was, without touching its versions.
    pub(in crate::registry) async fn undo_independent(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
    ) -> Result<(), RegistryError> {
        self.end_boot(record, state, true).await?;
        self.backend.remove_home(&record.id.to_string()).await?;
        let id = record.id;
        self.with_store(move |store| store.undo_independent(id, INDEPENDENT))
            .await
    }

    pub async fn restart_mirrors(
        &self,
        template: ComputerId,
        version: u32,
        followers: BTreeMap<String, Vec<ReviewedFollower>>,
    ) -> Result<(), RegistryError> {
        self.with_store(move |store| store.restart_mirrors(template, version, &followers))
            .await
    }
}
