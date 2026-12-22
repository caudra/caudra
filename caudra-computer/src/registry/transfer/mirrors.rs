use caudra_storage::computers::{Mirror, SystemState, Template, TemplateSource, TemplateSystem};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{INVALID, Kind, Phase, Stage, invalid};
use crate::name;
use crate::registry::templates::{SystemDisk, private_record};
use crate::registry::{Computers, RegistryError};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Published {
    pub template: ComputerId,
    pub version: u32,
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
    },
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
                published.push(Published {
                    template,
                    version,
                    size_bytes: system.size_bytes,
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
                    store.install_mirror(&manager, &home, &metadata, &system, series.current)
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
            MirrorAction::Restart { template, version } => {
                for computer in self.followers(template).await? {
                    if computer.state.is_some_and(|s| s.is_up())
                        && let Some(system) = computer.lifecycle.system
                        && self.system(system).await?.version != Some(version)
                    {
                        self.restart(computer.record.id, computer.lifecycle.boot)
                            .await?;
                    }
                }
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
            MirrorAction::MakeIndependent { template, revision } => {
                let revision = self
                    .with_store(move |store| store.make_independent(template, revision))
                    .await?;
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

    pub async fn restart_mirrors(
        &self,
        template: ComputerId,
        version: u32,
    ) -> Result<(), RegistryError> {
        self.with_store(move |store| store.restart_mirrors(template, version))
            .await
    }
}
