use std::collections::HashMap;

use caudra_storage::computers::{
    ComputerKind, Intent, Lifecycle, LifecycleError, Mirror, Reference, SystemId, SystemState,
    Template,
};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};

use super::cloning::{PendingClone, pending_clone};
use super::{
    AdminAccess, Computer, Computers, DraftRequest, LinkedRequest, PREVIEW_CREATOR, RegistryError,
    SystemDisk,
};
use crate::registry::transfer::destination;

pub const TEMPLATE_PROTOCOL: u32 = 1;
pub const TRANSFER_PROTOCOL: u32 = 2;
/// A server that lists templates with this takes the `admin` action, and `admin` when it creates
/// a computer or a disposable from an image.
pub const ADMIN_PROTOCOL: u32 = 1;
const MAX_NOTES_BYTES: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifecycleView {
    pub kind: ComputerKind,
    pub template: Option<ComputerId>,
    pub pinned: Option<u32>,
    pub system: Option<SystemId>,
    pub boot: u64,
    pub revision: u64,
    pub pending: Option<Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transferring_to: Option<String>,
    pub deadline_ms: Option<u64>,
    #[serde(default)]
    pub task: bool,
    #[serde(default)]
    pub preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_clone: Option<PendingClone>,
}

impl From<&Lifecycle> for LifecycleView {
    fn from(state: &Lifecycle) -> Self {
        Self {
            kind: state.kind,
            template: state.template,
            pinned: state.pinned,
            system: state.system,
            boot: state.boot,
            revision: state.revision,
            pending: state.pending.as_ref().map(|pending| pending.intent),
            transferring_to: destination(state),
            deadline_ms: state.launch.deadline_ms,
            task: state.launch.job.is_some(),
            preview: state.launch.by.as_deref() == Some(PREVIEW_CREATOR),
            pending_clone: pending_clone(state),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TemplateAction {
    List,
    Draft(DraftRequest),
    Link(LinkedRequest),
    Seal {
        template: ComputerId,
        revision: u64,
    },
    Preview {
        template: ComputerId,
        revision: u64,
        system: SystemId,
    },
    Publish {
        template: ComputerId,
        revision: u64,
        system: SystemId,
        notes: String,
    },
    Revert {
        template: ComputerId,
        revision: u64,
        version: u32,
    },
    Pin {
        id: ComputerId,
        revision: u64,
        #[serde(deserialize_with = "Option::deserialize")]
        version: Option<u32>,
    },
    Retire {
        template: ComputerId,
        revision: u64,
        system: SystemId,
    },
    Admin {
        id: ComputerId,
        admin: AdminAccess,
    },
    /// Turns a detached mirror into a template of its own, with a draft from its newest version.
    MakeIndependent {
        template: ComputerId,
        revision: u64,
    },
}

pub enum TemplateResult {
    List(Vec<TemplateView>),
    Computer(Box<Computer>),
    System(SystemId),
    Version(u32),
    Revision(u64),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateView {
    #[serde(flatten)]
    pub template: Template,
    pub systems: Vec<SystemView>,
    #[serde(default)]
    pub mirrors: Vec<Mirror>,
    #[serde(default)]
    pub has_draft: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SystemView {
    #[serde(default)]
    pub kept_for_pinned: bool,
    pub id: SystemId,
    pub template: ComputerId,
    pub version: Option<u32>,
    pub state: SystemState,
    pub parent: Option<SystemId>,
    pub size_bytes: u64,
    pub notes: String,
    pub sealed_ms: u64,
    pub published_ms: Option<u64>,
    pub references: Vec<String>,
    /// `None` when the saved system is unreadable.
    pub admin: Option<AdminAccess>,
}

impl Computers {
    pub async fn template_action(
        &self,
        action: TemplateAction,
    ) -> Result<TemplateResult, RegistryError> {
        Ok(match action {
            TemplateAction::List => TemplateResult::List(self.template_views().await?),
            TemplateAction::Draft(request) => {
                TemplateResult::Computer(Box::new(self.new_template(request).await?))
            }
            TemplateAction::Link(request) => {
                TemplateResult::Computer(Box::new(self.new_linked(request).await?))
            }
            TemplateAction::Seal { template, revision } => {
                TemplateResult::System(self.seal_template(template, revision).await?)
            }
            TemplateAction::Preview {
                template,
                revision,
                system,
            } => TemplateResult::Computer(Box::new(
                self.preview_template(template, revision, system).await?,
            )),
            TemplateAction::Publish {
                template,
                revision,
                system,
                notes,
            } => {
                if notes.len() > MAX_NOTES_BYTES {
                    return Err(RegistryError::Invalid(format!(
                        "keep version notes under {MAX_NOTES_BYTES} bytes"
                    )));
                }
                TemplateResult::Version(
                    self.publish_template(template, revision, system, notes)
                        .await?,
                )
            }
            TemplateAction::Revert {
                template,
                revision,
                version,
            } => TemplateResult::Revision(self.revert_template(template, revision, version).await?),
            TemplateAction::Pin {
                id,
                revision,
                version,
            } => TemplateResult::Revision(self.set_pin(id, revision, version).await?),
            TemplateAction::Retire {
                template,
                revision,
                system,
            } => TemplateResult::Revision(self.retire_system(template, revision, system).await?),
            TemplateAction::MakeIndependent { template, revision } => {
                TemplateResult::Revision(self.make_independent(template, revision, None).await?)
            }
            TemplateAction::Admin { id, admin } => {
                if self
                    .with_store(move |store| store.template(id))
                    .await?
                    .is_some()
                {
                    self.draft_record(id).await?;
                }
                let name = self.record_of(id).await?.name;
                TemplateResult::Computer(Box::new(self.set_admin(&name, &id, admin).await?))
            }
        })
    }

    async fn template_views(&self) -> Result<Vec<TemplateView>, RegistryError> {
        self.with_store(|store| {
            let names: HashMap<_, _> = store
                .list()?
                .into_iter()
                .map(|record| (record.id, record.name))
                .collect();
            let mut views = Vec::new();
            for template in store.templates()? {
                let mut systems = Vec::new();
                for system in store.systems(template.id)? {
                    let references = store
                        .references(system.id)?
                        .into_iter()
                        .map(|reference| {
                            let id = match reference {
                                Reference::Pinned(id)
                                | Reference::Booted(id)
                                | Reference::Linked(id)
                                | Reference::Follows(id) => id,
                                Reference::Derived(_) | Reference::System(_) => {
                                    return reference.to_string();
                                }
                            };
                            let text = reference.to_string();
                            match names.get(&id) {
                                Some(name) => text.replace(&id.to_string(), name),
                                None => text,
                            }
                        })
                        .collect();
                    let admin = SystemDisk::read(&system).ok().map(|disk| disk.admin);
                    systems.push(SystemView {
                        kept_for_pinned: system.kept_for_pinned,
                        id: system.id,
                        template: template.id,
                        version: system.version,
                        state: system.state,
                        parent: system.parent,
                        size_bytes: system.size_bytes,
                        notes: system.notes,
                        sealed_ms: system.sealed_ms,
                        published_ms: system.published_ms,
                        references,
                        admin,
                    });
                }
                let mirrors = store.mirrors(template.id, None)?;
                let has_draft = store.lifecycle(template.id)?.is_some();
                views.push(TemplateView {
                    template,
                    systems,
                    mirrors,
                    has_draft,
                });
            }
            Ok::<_, LifecycleError>(views)
        })
        .await
    }

    async fn retire_system(
        &self,
        template: ComputerId,
        revision: u64,
        system: SystemId,
    ) -> Result<u64, RegistryError> {
        let draft = self.draft_record(template).await?;
        let (_, _lock) = self.lease(&draft.name, Some(&template)).await?;
        self.ready(&draft).await?;
        let saved = self.system(system).await?;
        if saved.template != template || self.template(template).await?.revision != revision {
            return Err(LifecycleError::Changed("template").into());
        }
        let disk = SystemDisk::read(&saved)?;
        self.clear_inspector(template).await?;
        let revision = if saved.state == SystemState::Retired {
            revision
        } else {
            self.with_store(move |store| store.retire(template, revision, system))
                .await?;
            revision + 1
        };
        self.backend.remove_capture(&disk.capture).await?;
        self.with_store(move |store| store.forget(template, revision, system))
            .await
    }
}
