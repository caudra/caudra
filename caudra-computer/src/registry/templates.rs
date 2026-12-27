use std::time::Duration;

use caudra_config::computers::ComputerNetwork;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    BootPurpose, Claim, ComputerKind, ComputerNode, ComputerRecord, ComputerStoreError, Intent,
    Launch, Lease, Lifecycle, LifecycleError, Origin, Sealed, SystemId, SystemState, Template,
    TemplateSource, TemplateSystem,
};
use caudra_storage::id::{ComputerId, SpaceId};
use caudra_storage::spaces::GENERAL;
use serde::{Deserialize, Serialize};

use self::disposable::NewNode;
use super::network::FirstFirewall;
use super::{
    AdminAccess, Computer, ComputerSettings, Computers, Creating, RegistryError, USER_CREATOR,
    check_size, decode, encode, free_loopback_port, name, port_taken, secret,
};
use crate::backend::{
    BackendError, Capture, FreshSource, FreshSpec, PublishedPort, Size, pinned_image,
};
use crate::catalog::{CatalogImage, ImageCapabilities};
use crate::firewall::Policy;
use crate::microsandbox::node::NodeTransport;
use crate::progress::{Phase, Progress};

pub(super) mod actions;
pub(super) mod cloning;
pub(super) mod disposable;
pub(super) mod initial_home;
pub(super) mod jobs;

/// The catalog images a template can start from, each with the user whose home it keeps.
const BASES: [(&str, &str); 4] = [
    ("desktop-ubuntu", "ubuntu"),
    ("dev-ubuntu", "ubuntu"),
    ("desktop-kali", "kali"),
    ("dev-kali", "kali"),
];
const UNSUPPORTED: &str = "this computer runtime does not support templates";
const UNSUPPORTED_BASE: &str = "choose a trusted local copy of one of Caudra's catalog images";
const BASE_IMAGE: &str = "base image digest";
pub(super) const TEMPLATE_VERSION: &str = "template version";
pub const DETACHED_MIRROR: &str = "This mirror is detached. Make it independent before you edit it or retire its versions, with Make independent on the Templates page or `caudra computer template make-independent`.";
const MISSING_HOME: &str = "the computer has no private home disk";
const NEEDS_RECOVERY: &str =
    "a previous operation did not finish. Recover the computer before starting it";
const GIB: u64 = 1 << 30;
const PREVIEW_MS: u64 = 60 * 60 * 1000;
const PREVIEW_CREATOR: &str = "user:preview";
const EXPIRED: &str = "this disposable computer expired";
const RANDOM_SUFFIX_LEN: usize = 8;

fn base_user(image: &str) -> Option<&'static str> {
    BASES
        .iter()
        .find(|(base, _)| *base == image)
        .map(|(_, user)| *user)
}

/// The user whose private home a computer of a template keeps.
fn home_user(settings: &ComputerSettings) -> Result<&str, RegistryError> {
    settings
        .capabilities
        .user
        .as_deref()
        .ok_or_else(|| RegistryError::Invalid(UNSUPPORTED_BASE.to_owned()))
}

impl ComputerSettings {
    pub fn node_user(&self) -> Option<&str> {
        let user = self.capabilities.user.as_deref()?;
        let supported = match self.image_id.as_deref() {
            Some(image) => base_user(image) == Some(user),
            None => BASES.iter().any(|(_, account)| *account == user),
        };
        supported.then_some(user)
    }
}

pub(super) fn claim(plan: Option<String>) -> Claim {
    Claim {
        owner: USER_CREATOR.to_owned(),
        plan,
        now_ms: now_millis(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRequest {
    pub name: String,
    pub image: String,
    pub digest: String,
    pub size: Size,
    pub home_gib: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedRequest {
    pub name: String,
    pub template: ComputerId,
    pub version: u32,
    pub follow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firewall: Option<Policy>,
    pub size: Size,
    pub home_gib: u32,
    /// The space it belongs to, General when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SystemDisk {
    pub(super) capture: Capture,
    pub(super) root_gib: u32,
    /// Builds that predate the field refuse a version that restricts administrator access,
    /// rather than start it unrestricted.
    #[serde(default, skip_serializing_if = "AdminAccess::is_allowed")]
    admin: AdminAccess,
}

impl SystemDisk {
    pub(super) fn read(system: &TemplateSystem) -> Result<Self, RegistryError> {
        serde_json::from_str(&system.artifact).map_err(|error| {
            RegistryError::Invalid(format!("cannot read the saved system: {error}"))
        })
    }
}

pub(super) fn runtime(record: &ComputerRecord, lifecycle: &Lifecycle) -> String {
    match lifecycle.kind {
        ComputerKind::Independent => record.name.clone(),
        ComputerKind::Draft => record.id.to_string(),
        ComputerKind::Linked | ComputerKind::Disposable => {
            format!("{}-{}", record.id, lifecycle.boot)
        }
    }
}

impl Computers {
    pub fn supports_templates(&self) -> bool {
        self.backend.supports_templates()
    }

    pub async fn template_digest(&self, image: &CatalogImage) -> Option<String> {
        if image.configured || !self.supports_templates() {
            return None;
        }
        let user = base_user(&image.id)?;
        let (_, local) = self
            .local_image(&image.pull_reference(), &image.reference)
            .await?;
        let capabilities = ImageCapabilities::from_labels(&local.labels);
        let digest = local.digest?;
        if capabilities.user.as_deref() != Some(user)
            || capabilities.has_desktop() != image.desktop
            || image.digest.as_ref().is_some_and(|known| known != &digest)
        {
            return None;
        }
        pinned_image(&image.reference, &digest).ok()?;
        Some(digest)
    }

    pub(super) fn check_disks(&self, size: &Size, home_gib: u32) -> Result<(), RegistryError> {
        if !self.supports_templates() {
            return Err(RegistryError::Invalid(UNSUPPORTED.to_owned()));
        }
        check_size(size, &self.config)?;
        if home_gib == 0 || home_gib > self.config.max_disk_gib - size.disk_gib {
            return Err(RegistryError::Invalid(format!(
                "allow at least 1 GiB for /home and at most {} GiB for both disks together",
                self.config.max_disk_gib
            )));
        }
        Ok(())
    }

    pub async fn new_template(&self, request: DraftRequest) -> Result<Computer, RegistryError> {
        name::validate(&request.name)?;
        self.check_disks(&request.size, request.home_gib)?;
        let home_gib = request.home_gib;
        let record = self.base_record(request, AdminAccess::Allowed).await?;
        self.reserve_private(record, None, home_gib, None, Policy::offline(), None)
            .await
    }

    async fn base_record(
        &self,
        request: DraftRequest,
        admin: AdminAccess,
    ) -> Result<ComputerRecord, RegistryError> {
        let (base, user) = self
            .catalog
            .images()
            .iter()
            .find(|image| image.id == request.image && !image.configured)
            .zip(base_user(&request.image))
            .ok_or_else(|| RegistryError::Invalid(UNSUPPORTED_BASE.to_owned()))?;
        let (_, image) = self
            .local_image(&base.pull_reference(), &base.reference)
            .await
            .ok_or_else(|| RegistryError::Unavailable(request.image.clone()))?;
        if image.digest.as_deref() != Some(&request.digest)
            || base
                .digest
                .as_ref()
                .is_some_and(|known| known != &request.digest)
        {
            return Err(LifecycleError::Changed(BASE_IMAGE).into());
        }
        let capabilities = ImageCapabilities::from_labels(&image.labels);
        if capabilities.user.as_deref() != Some(user) || capabilities.has_desktop() != base.desktop
        {
            return Err(RegistryError::Invalid(UNSUPPORTED_BASE.to_owned()));
        }
        let settings = ComputerSettings {
            image_id: Some(request.image),
            cpus: request.size.cpus,
            memory_mib: request.size.memory_mib,
            disk_gib: request.size.disk_gib,
            home_gib: Some(request.home_gib),
            volatile_desktop: true,
            network: ComputerNetwork::None,
            capabilities,
            desktop_command: if base.desktop {
                image.command
            } else {
                Vec::new()
            },
            revision: 0,
            admin,
        };
        let reference = pinned_image(&base.reference, &request.digest)?;
        private_record(
            &request.name,
            self.backend.kind(),
            reference,
            Some(request.digest),
            &settings,
        )
    }

    async fn child_record(
        &self,
        name: &str,
        template: ComputerId,
        system: SystemId,
        size: Size,
        home_gib: u32,
    ) -> Result<ComputerRecord, RegistryError> {
        let draft = self.record_of(template).await?;
        let mut settings = decode(&draft)?;
        settings.admin = SystemDisk::read(&self.system(system).await?)?.admin;
        settings.cpus = size.cpus;
        settings.memory_mib = size.memory_mib;
        settings.disk_gib = size.disk_gib;
        settings.home_gib = Some(home_gib);
        settings.revision = 0;
        settings.network = ComputerNetwork::None;
        private_record(
            name,
            self.backend.kind(),
            draft.image_ref,
            draft.image_digest,
            &settings,
        )
    }

    pub async fn new_linked(&self, request: LinkedRequest) -> Result<Computer, RegistryError> {
        self.new_linked_by(request, USER_CREATOR).await
    }

    pub async fn new_linked_by(
        &self,
        request: LinkedRequest,
        owner: &str,
    ) -> Result<Computer, RegistryError> {
        name::validate(&request.name)?;
        let firewall = match request.firewall {
            None => Policy::offline(),
            Some(policy) if owner == USER_CREATOR => policy.normalize()?.policy,
            Some(_) => {
                return Err(RegistryError::Invalid(
                    "Only a user can set a linked computer's starting firewall.".to_owned(),
                ));
            }
        };
        self.check_disks(&request.size, request.home_gib)?;
        let system = self
            .published_system(request.template, request.version)
            .await?;
        let mut record = self
            .child_record(
                &request.name,
                request.template,
                system,
                request.size,
                request.home_gib,
            )
            .await?;
        record.created_by = owner.to_owned();
        let origin = Origin::Linked {
            template: request.template,
            pinned: (!request.follow).then_some(request.version),
        };
        self.reserve_private(
            record,
            Some((origin, request.space.unwrap_or(GENERAL))),
            request.home_gib,
            Some(request.version),
            firewall,
            None,
        )
        .await
    }

    pub async fn preview_template(
        &self,
        template: ComputerId,
        revision: u64,
        system: SystemId,
    ) -> Result<Computer, RegistryError> {
        let draft = self.draft_record(template).await?;
        let candidate = self.system(system).await?;
        if candidate.template != template
            || !matches!(
                candidate.state,
                SystemState::Candidate | SystemState::Tested
            )
            || self.template(template).await?.revision != revision
        {
            return Err(LifecycleError::Changed(TEMPLATE_VERSION).into());
        }
        let mut settings = decode(&draft)?;
        settings.network = ComputerNetwork::None;
        settings.revision = 0;
        settings.admin = SystemDisk::read(&candidate)?.admin;
        let home_gib = settings
            .home_gib
            .ok_or_else(|| RegistryError::Invalid(MISSING_HOME.to_owned()))?;
        self.check_disks(&settings.size(), home_gib)?;
        let id = ComputerId::generate().body();
        let name = format!("preview-{}", &id[id.len() - RANDOM_SUFFIX_LEN..]);
        let record = private_record(
            &name,
            self.backend.kind(),
            draft.image_ref,
            draft.image_digest,
            &settings,
        )?;
        let origin = Origin::Disposable {
            from: Some(system),
            launch: Launch {
                by: Some(PREVIEW_CREATOR.to_owned()),
                deadline_ms: Some(now_millis() + PREVIEW_MS),
                job: None,
            },
        };
        let preview = self
            .reserve_private(
                record,
                Some((origin, GENERAL)),
                home_gib,
                None,
                Policy::offline(),
                None,
            )
            .await?;
        if candidate.state == SystemState::Candidate
            && let Err(error) = self
                .with_store(move |store| store.mark_tested(template, revision, system))
                .await
        {
            self.remove(&name, true, Some(&preview.record.id)).await?;
            return Err(error);
        }
        Ok(preview)
    }

    async fn draft_record(&self, template: ComputerId) -> Result<ComputerRecord, RegistryError> {
        let draft = self.template(template).await?;
        match draft.source {
            TemplateSource::Mirror {
                home_node,
                home_label,
                ..
            } => {
                let home = if home_label.is_empty() {
                    home_node
                } else {
                    home_label
                };
                return Err(RegistryError::Invalid(format!(
                    "This template is a mirror. Edit it on {home}."
                )));
            }
            TemplateSource::Detached => {
                return Err(RegistryError::Invalid(DETACHED_MIRROR.into()));
            }
            TemplateSource::Local => (),
        }
        if self
            .with_store(move |store| store.lifecycle(template))
            .await?
            .is_none()
        {
            return Err(RegistryError::Invalid(
                "This template has published versions but no editable draft.".into(),
            ));
        }
        self.expected(&draft.name, Some(&template)).await
    }

    /// Records and boots `record`, a template draft when it has no `origin` and space of its own.
    async fn reserve_private(
        &self,
        record: ComputerRecord,
        origin: Option<(Origin, SpaceId)>,
        home_gib: u32,
        version: Option<u32>,
        firewall: Policy,
        node: Option<NewNode>,
    ) -> Result<Computer, RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _lock = self.operation_lock(record.id, &record.name).await?;
        let _capacity = self.ensure_capacity().await?;
        let reserved = record.clone();
        let lease = self
            .with_store(move |store| match origin {
                Some((origin, space)) => store.insert_as(&reserved, &origin, space, &claim(None)),
                None => store
                    .create_template(&reserved, &reserved.name, &claim(None))
                    .map(|(_, lease)| lease),
            })
            .await?;
        let (creating, cancel) =
            Creating::new(self, record.id, &record.name, Progress::of(Phase::Starting));
        let state = self.lifecycle(record.id).await?;
        let home = record.id.to_string();
        let mut allocated = false;
        let result = async {
            let source = self.source_for(&record, &lease, version).await?;
            self.backend.create_home(&home, home_gib).await?;
            allocated = true;
            if cancel.is_cancelled() {
                return Err(RegistryError::Cancelled(record.name.clone()));
            }
            if let Some(NewNode {
                hub,
                host,
                archive_sha256,
            }) = node
            {
                let lease = lease.clone();
                self.with_store(move |store| {
                    store.enroll_new_node(&lease, hub, host, archive_sha256, now_millis())
                })
                .await?;
            }
            self.boot_private(&record, &state, Some(source), Some(firewall.into()))
                .await?;
            if cancel.is_cancelled() {
                return Err(RegistryError::Cancelled(record.name.clone()));
            }
            Ok(())
        }
        .await;
        drop(creating);
        if let Err(error) = result {
            if allocated {
                if !matches!(
                    error,
                    RegistryError::Backend(BackendError::AlreadyExists(_))
                ) {
                    self.end_boot(&record, &state, true).await?;
                }
                self.backend.remove_home(&home).await?;
            }
            self.drop_private_record(&record, state.kind).await?;
            return Err(error);
        }
        self.finish_operation(lease, true).await?;
        self.get(&record.name).await
    }

    /// What a fresh boot of `record` starts from, and the administrator access it boots with.
    pub(super) async fn source_for(
        &self,
        record: &ComputerRecord,
        lease: &Lease,
        expected: Option<u32>,
    ) -> Result<(FreshSource, AdminAccess), RegistryError> {
        let settings = decode(record)?;
        let Some(id) = lease.system else {
            let image = record.image_ref.clone();
            return Ok((FreshSource::Draft { image }, settings.admin));
        };
        let system = self.system(id).await?;
        if expected.is_some() && expected != system.version {
            return Err(LifecycleError::Changed(TEMPLATE_VERSION).into());
        }
        let disk = SystemDisk::read(&system)?;
        if disk.root_gib > settings.disk_gib {
            return Err(RegistryError::Invalid(format!(
                "the template needs {} GiB for its system. Increase the system disk or pin an earlier version",
                disk.root_gib
            )));
        }
        self.backend.validate_capture(&disk.capture).await?;
        Ok((FreshSource::Capture(disk.capture), disk.admin))
    }

    async fn boot_node(
        &self,
        state: &Lifecycle,
        settings: &ComputerSettings,
    ) -> Result<Option<ComputerNode>, RegistryError> {
        if state.boot_purpose != BootPurpose::Normal
            || state.kind == ComputerKind::Draft
            || settings.node_user().is_none()
        {
            return Ok(None);
        }
        let id = state.computer;
        let deadline = state.launch.deadline_ms;
        let node = self
            .with_store(move |store| store.node_enrollment(id))
            .await?;
        Ok(node.filter(|node| {
            node.expires_at == deadline && deadline.is_none_or(|end| end > now_millis())
        }))
    }

    async fn install_boot_node(
        &self,
        name: &str,
        state: &Lifecycle,
        settings: &ComputerSettings,
        node: Option<ComputerNode>,
    ) {
        let (Some(node), Some(user)) = (node, settings.node_user()) else {
            return;
        };
        let install = async {
            if self.boot_node(state, settings).await?.as_ref() != Some(&node) {
                return Ok(());
            }
            self.backend
                .reconcile_local_node(
                    name,
                    node.computer,
                    settings.home_gib.is_some(),
                    user,
                    node.archive_sha256,
                )
                .await
                .map_err(RegistryError::from)
        };
        if let Err(error) = install.await {
            tracing::warn!(computer = %node.computer, boot = state.boot, %error, "Caudra node installation unavailable for this boot");
        }
    }

    pub(super) async fn boot_private(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        source: Option<(FreshSource, AdminAccess)>,
        initial_policy: Option<FirstFirewall>,
    ) -> Result<(), RegistryError> {
        let new_home = initial_policy.is_some() && !super::transfer::fenced(state);
        let mut settings = decode(record)?;
        if let Some((_, admin)) = source
            && admin != settings.admin
        {
            settings.admin = admin;
            self.replace_settings(record, &settings).await?;
        }
        let size = settings.size();
        if let Some(home) = settings.home_gib {
            self.check_disks(&size, home)?;
        } else if state.kind == ComputerKind::Independent {
            check_size(&size, &self.config)?;
        } else {
            return Err(RegistryError::Invalid(MISSING_HOME.to_owned()));
        }
        let fresh = source.is_some();
        let node = self.boot_node(state, &settings).await?;
        let name = runtime(record, state);
        let mut port = record.desktop_port;
        if let Some((source, _)) = source {
            if port.is_some_and(port_taken) {
                let display = record.name.clone();
                port = Some(free_loopback_port()?);
                self.with_store(move |store| store.set_desktop_port(&display, port))
                    .await?;
            }
            let max_duration = state.launch.deadline_ms.map(|deadline| {
                Duration::from_secs(
                    Duration::from_millis(deadline.saturating_sub(now_millis())).as_secs(),
                )
            });
            if max_duration.is_some_and(|limit| limit.as_secs() == 0) {
                return Err(RegistryError::Invalid(EXPIRED.to_owned()));
            }
            let desktop = settings
                .capabilities
                .vnc_port
                .zip(port)
                .map(|(guest, host)| PublishedPort { host, guest });
            let (policy, revision) = self.fresh_policy(record.id, initial_policy).await?;
            let transport = match state.kind {
                ComputerKind::Disposable => NodeTransport::Pipe,
                _ => NodeTransport::Vsock,
            };
            let spec = FreshSpec {
                name: name.clone(),
                source,
                size,
                home: settings.home_gib.map(|_| record.id.to_string()),
                node: node.as_ref().map(|node| (node.computer, transport)),
                policy,
                desktop,
                max_duration,
            };
            self.backend.launch(&spec).await?;
            self.backend
                .verify_policy(&name, &spec.policy, spec.desktop.as_ref())
                .await?;
            self.confirm_policy(record.id, state.boot, revision).await?;
        } else {
            self.backend
                .prepare_node_disks(
                    &name,
                    record.id,
                    settings.home_gib.is_some(),
                    node.is_some(),
                )
                .await?;
            let desktop = settings.capabilities.vnc_port.zip(port);
            let policy = self.boot_policy(record.id).await?;
            port = self
                .start_with_policy(record, state, desktop, policy.as_ref())
                .await?
                .or(port);
        }
        if settings.home_gib.is_some() {
            let draft = state.kind == ComputerKind::Draft;
            self.prepare_home(&name, new_home, draft, home_user(&settings)?)
                .await?;
        } else {
            self.prepare_control(&name, fresh).await?;
        }
        self.enforce_admin(&name, state, &settings).await?;
        self.install_boot_node(&name, state, &settings, node).await;
        self.boot_volatile_desktop(record, state.boot, &settings, &name, port)
            .await?;
        check_deadline(state, now_millis())
    }

    pub(super) async fn end_boot(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        remove_root: bool,
    ) -> Result<(), RegistryError> {
        let name = runtime(record, state);
        match self.backend.info(&name).await {
            Err(BackendError::NotFound(_)) if remove_root => {}
            Err(error) => return Err(error.into()),
            Ok(info) => {
                if decode(record)?.home_gib.is_some() {
                    self.backend.verify_boot_home(&name, record.id).await?;
                }
                if info.state.is_up() {
                    self.backend.stop(&name).await?;
                }
                if remove_root {
                    self.backend.remove(&name).await?;
                }
            }
        }
        self.forget_desktop(record.id);
        if record.desktop_port.is_some() {
            secret::remove_at(self.boot_secret(record.id, state.boot)?)?;
        }
        Ok(())
    }

    pub(super) async fn drop_private_record(
        &self,
        record: &ComputerRecord,
        kind: ComputerKind,
    ) -> Result<(), RegistryError> {
        let id = record.id;
        if kind == ComputerKind::Draft {
            self.with_store(move |store| {
                let draft = store
                    .template(id)?
                    .ok_or(LifecycleError::Changed("template"))?;
                store.remove_template(id, draft.revision)
            })
            .await?;
        } else {
            let name = record.name.clone();
            if !self
                .with_store(move |store| store.remove_if(&name, id))
                .await?
            {
                return Err(RegistryError::Replaced(record.name.clone()));
            }
        }
        self.forget_desktop(id);
        Ok(())
    }

    pub(super) async fn begin_operation(
        &self,
        lifecycle: &Lifecycle,
        intent: Intent,
        plan: Option<String>,
    ) -> Result<Lease, RegistryError> {
        let id = lifecycle.computer;
        let revision = lifecycle.revision;
        self.with_store(move |store| store.begin(id, revision, intent, &claim(plan)))
            .await
    }

    pub(super) async fn finish_operation(
        &self,
        lease: Lease,
        running: bool,
    ) -> Result<(), RegistryError> {
        self.with_store(move |store| store.finish(&lease, running))
            .await?;
        Ok(())
    }

    pub async fn lifecycle(&self, computer: ComputerId) -> Result<Lifecycle, RegistryError> {
        self.with_store(move |store| store.lifecycle(computer))
            .await?
            .ok_or_else(|| RegistryError::Replaced(computer.to_string()))
    }

    pub(super) async fn ready(&self, record: &ComputerRecord) -> Result<Lifecycle, RegistryError> {
        self.ready_at(record, None).await
    }

    pub(super) async fn ready_at(
        &self,
        record: &ComputerRecord,
        boot: Option<u64>,
    ) -> Result<Lifecycle, RegistryError> {
        let state = self.at_boot(record.id, boot).await?;
        if state.pending.is_some() {
            return Err(RegistryError::Busy(record.name.clone()));
        }
        check_deadline(&state, now_millis())?;
        Ok(state)
    }

    async fn begin_start(
        &self,
        state: &Lifecycle,
        purpose: BootPurpose,
    ) -> Result<Lease, RegistryError> {
        let id = state.computer;
        let revision = state.revision;
        self.with_store(move |store| store.begin_start(id, revision, &claim(None), purpose))
            .await
    }

    pub(super) async fn start_independent(
        &self,
        record: &ComputerRecord,
        desktop: Option<(u16, u16)>,
        purpose: BootPurpose,
    ) -> Result<Option<u16>, RegistryError> {
        let mut state = self.lifecycle(record.id).await?;
        let policy = self.boot_policy(record.id).await?;
        let lease = self.begin_start(&state, purpose).await?;
        state.boot = lease.boot;
        state.boot_purpose = purpose;
        let result = async {
            let settings = decode(record)?;
            let node = self.boot_node(&state, &settings).await?;
            self.backend.prepare_node_disks(&record.name, record.id, false, node.is_some()).await?;
            let port = self
                .start_with_policy(record, &state, desktop, policy.as_ref())
                .await?;
            if let Err(error) = self.enforce_admin(&record.name, &state, &settings).await {
                if let Err(stop) = self.backend.stop(&record.name).await {
                    tracing::warn!(computer = %record.name, error = %stop, "a computer whose administrator access could not be restricted kept running");
                }
                return Err(error);
            }
            self.install_boot_node(&record.name, &state, &settings, node).await;
            Ok(port)
        }
        .await;
        self.finish_operation(lease, result.is_ok()).await?;
        result
    }

    pub(super) async fn start_private(
        &self,
        record: &ComputerRecord,
        previous: &Lifecycle,
        version: Option<u32>,
        purpose: BootPurpose,
    ) -> Result<(), RegistryError> {
        if previous.pending.is_some() {
            return Err(RegistryError::Invalid(NEEDS_RECOVERY.to_owned()));
        }
        check_deadline(previous, now_millis())?;
        let old = runtime(record, previous);
        match self.backend.info(&old).await {
            Ok(info) if info.state.is_up() && purpose == BootPurpose::Maintenance => {
                return Err(RegistryError::Busy(record.name.clone()));
            }
            Ok(info) if info.state.is_up() => return self.touch(&record.name).await,
            Ok(_) => {}
            Err(BackendError::NotFound(_)) if previous.kind == ComputerKind::Linked => {}
            Err(error) => return Err(error.into()),
        }
        if previous.kind == ComputerKind::Disposable {
            return Err(RegistryError::Invalid(
                "a disposable computer cannot restart".to_owned(),
            ));
        }
        let _capacity = self.ensure_capacity().await?;
        if previous.kind == ComputerKind::Linked && previous.system.is_some() {
            self.stop_private(record, previous).await?;
        } else if record.desktop_port.is_some() {
            secret::remove_at(self.boot_secret(record.id, previous.boot)?)?;
        }
        let before = self.lifecycle(record.id).await?;
        let lease = self.begin_start(&before, purpose).await?;
        let state = self.lifecycle(record.id).await?;
        let start = async {
            let source = if state.kind == ComputerKind::Linked {
                Some(self.source_for(record, &lease, version).await?)
            } else {
                None
            };
            self.boot_private(record, &state, source, None).await
        }
        .await;
        if let Err(error) = start {
            if !matches!(
                error,
                RegistryError::Backend(BackendError::AlreadyExists(_))
            ) {
                self.end_boot(record, &state, state.kind == ComputerKind::Linked)
                    .await?;
            }
            self.finish_operation(lease, false).await?;
            return Err(error);
        }
        self.finish_operation(lease, true).await?;
        self.touch(&record.name).await
    }

    pub(super) async fn stop_private(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
    ) -> Result<(), RegistryError> {
        if state.kind == ComputerKind::Disposable {
            return Err(RegistryError::Invalid(
                "discard this disposable computer or keep a copy instead".to_owned(),
            ));
        }
        let lease = self.begin_operation(state, Intent::Stop, None).await?;
        self.end_boot(record, state, state.kind == ComputerKind::Linked)
            .await?;
        self.finish_operation(lease, false).await
    }

    pub(super) async fn remove_private(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        stop_first: bool,
    ) -> Result<ComputerId, RegistryError> {
        if state.kind == ComputerKind::Draft && !self.systems(record.id).await?.is_empty() {
            return Err(RegistryError::Invalid(
                "remove the template's versions before deleting its draft".to_owned(),
            ));
        }
        if !stop_first {
            match self.backend.info(&runtime(record, state)).await {
                Ok(info) if info.state.is_up() => {
                    return Err(RegistryError::Running(record.name.clone()));
                }
                Ok(_) | Err(BackendError::NotFound(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        if !state
            .pending
            .as_ref()
            .is_some_and(|pending| pending.intent == Intent::Discard)
        {
            self.begin_operation(state, Intent::Discard, None).await?;
        }
        self.discard_private(record, state).await?;
        Ok(record.id)
    }

    pub(super) async fn discard_private(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
    ) -> Result<(), RegistryError> {
        if state.kind == ComputerKind::Draft {
            self.clear_inspector(record.id).await?;
        }
        self.end_boot(record, state, true).await?;
        self.backend.remove_node_disks(record.id).await?;
        if decode(record)?.home_gib.is_some() {
            self.backend.remove_home(&record.id.to_string()).await?;
        }
        self.drop_private_record(record, state.kind).await
    }

    pub async fn reconcile_private(
        &self,
        listed: &Computer,
        now_ms: u64,
    ) -> Result<bool, RegistryError> {
        let snapshot = &listed.lifecycle;
        let expired = expired(snapshot, now_ms)
            || (snapshot.kind == ComputerKind::Disposable && self.abandoned_job(snapshot).await?);
        let stopped = !listed.state.is_some_and(|state| state.is_up());
        let needs_cleanup = match snapshot.kind {
            ComputerKind::Disposable => expired || stopped,
            ComputerKind::Linked => stopped && snapshot.system.is_some(),
            ComputerKind::Draft | ComputerKind::Independent => false,
        };
        if snapshot.pending.is_none() && !needs_cleanup {
            return Ok(false);
        }
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let (record, _lease) = match self
            .lease(&listed.record.name, Some(&listed.record.id))
            .await
        {
            Err(
                RegistryError::Busy(_)
                | RegistryError::Replaced(_)
                | RegistryError::Store(ComputerStoreError::Unknown(_)),
            ) => return Ok(false),
            other => other?,
        };
        let state = self.lifecycle(record.id).await?;
        if &state != snapshot {
            return Ok(false);
        }
        if let Some(lease) = state.lease() {
            if lease.intent == Intent::Clone {
                return self.reconcile_clone(&record, &state, now_ms).await;
            }
            if state.kind == ComputerKind::Independent
                && lease.intent == Intent::Create
                && state.system.is_none()
            {
                return self.reconcile_clone_target(&record, &state, now_ms).await;
            }
            if state.kind == ComputerKind::Independent
                && !cloning::volatile_desktop(&decode(&record)?)
            {
                if lease.intent != Intent::Start {
                    return Ok(false);
                }
                self.finish_operation(lease, !stopped).await?;
                return Ok(true);
            }
            match lease.intent {
                Intent::Create if super::transfer::making_independent(&state) => {
                    self.undo_independent(&record, &state).await?
                }
                Intent::Create | Intent::Discard => self.discard_private(&record, &state).await?,
                Intent::Start | Intent::Stop => {
                    self.end_boot(&record, &state, state.kind == ComputerKind::Linked)
                        .await?;
                    self.finish_operation(lease, false).await?;
                }
                Intent::Capture if state.kind == ComputerKind::Draft => {
                    let group = state
                        .pending
                        .as_ref()
                        .and_then(|pending| pending.plan.as_deref())
                        .ok_or_else(|| RegistryError::Invalid(NEEDS_RECOVERY.to_owned()))?;
                    self.recover_seal(&record, &state, lease, group).await?;
                }
                Intent::Capture | Intent::Clone | Intent::Export => return Ok(false),
            }
        } else {
            if !expired {
                match self.backend.info(&runtime(&record, &state)).await {
                    Ok(info) if info.state.is_up() => return Ok(false),
                    Ok(_) | Err(BackendError::NotFound(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if state.kind == ComputerKind::Disposable {
                self.remove_private(&record, &state, true).await?;
            } else {
                self.stop_private(&record, &state).await?;
            }
        }
        Ok(true)
    }

    pub async fn set_pin(
        &self,
        id: ComputerId,
        revision: u64,
        version: Option<u32>,
    ) -> Result<u64, RegistryError> {
        self.with_store(move |store| store.set_pin(id, revision, version))
            .await
    }

    pub async fn revert_template(
        &self,
        template: ComputerId,
        revision: u64,
        version: u32,
    ) -> Result<u64, RegistryError> {
        let draft = self.draft_record(template).await?;
        let (_, _lock) = self.lease(&draft.name, Some(&template)).await?;
        self.ready(&draft).await?;
        let target = self
            .systems(template)
            .await?
            .into_iter()
            .find(|system| {
                system.version == Some(version) && system.state == SystemState::Published
            })
            .ok_or(LifecycleError::Changed(TEMPLATE_VERSION))?;
        self.backend
            .validate_capture(&SystemDisk::read(&target)?.capture)
            .await?;
        self.with_store(move |store| store.set_current(template, revision, version))
            .await
    }

    pub async fn templates(&self) -> Result<Vec<Template>, RegistryError> {
        self.with_store(|store| store.templates()).await
    }

    pub async fn template(&self, template: ComputerId) -> Result<Template, RegistryError> {
        self.with_store(move |store| store.template(template))
            .await?
            .ok_or_else(|| LifecycleError::Changed(TEMPLATE_VERSION).into())
    }

    pub async fn system(&self, system: SystemId) -> Result<TemplateSystem, RegistryError> {
        self.with_store(move |store| store.system(system))
            .await?
            .ok_or_else(|| LifecycleError::Changed(TEMPLATE_VERSION).into())
    }

    pub async fn systems(
        &self,
        template: ComputerId,
    ) -> Result<Vec<TemplateSystem>, RegistryError> {
        self.with_store(move |store| store.systems(template)).await
    }

    pub async fn seal_template(
        &self,
        template: ComputerId,
        expected: u64,
    ) -> Result<SystemId, RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let found = self.draft_record(template).await?;
        let (record, _lock) = self.lease(&found.name, Some(&template)).await?;
        let series = self.template(template).await?;
        if series.revision != expected {
            return Err(LifecycleError::Changed(TEMPLATE_VERSION).into());
        }
        let state = self.lifecycle(template).await?;
        let draft = runtime(&record, &state);
        if self.backend.info(&draft).await?.state.is_up() {
            return Err(RegistryError::Running(record.name));
        }
        self.backend
            .verify_home(&draft, &template.to_string())
            .await?;
        if self
            .systems(template)
            .await?
            .iter()
            .any(|system| system.state == SystemState::Retired)
        {
            return Err(RegistryError::Invalid(
                "finish deleting retired versions before sealing the draft".to_owned(),
            ));
        }
        let group = format!("system-{}", ComputerId::generate().body());
        let lease = self
            .begin_operation(&state, Intent::Capture, Some(group.clone()))
            .await?;
        match self.backend.capture(&draft, &group).await {
            Ok(capture) => self.record_seal(&record, lease, capture).await,
            Err(error) => self
                .recover_seal(&record, &state, lease, &group)
                .await?
                .ok_or(error.into()),
        }
    }

    async fn recover_seal(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        lease: Lease,
        group: &str,
    ) -> Result<Option<SystemId>, RegistryError> {
        let draft = runtime(record, state);
        self.backend
            .verify_home(&draft, &record.id.to_string())
            .await?;
        match self.backend.recover_capture(&draft, group).await? {
            Some(capture) => self.record_seal(record, lease, capture).await.map(Some),
            None => {
                self.finish_operation(lease, false).await?;
                Ok(None)
            }
        }
    }

    async fn record_seal(
        &self,
        record: &ComputerRecord,
        lease: Lease,
        capture: Capture,
    ) -> Result<SystemId, RegistryError> {
        let settings = decode(record)?;
        let root_gib = settings.disk_gib;
        let parent = self
            .systems(record.id)
            .await?
            .last()
            .map(|system| system.id);
        let artifact = serde_json::to_string(&SystemDisk {
            capture,
            root_gib,
            admin: settings.admin,
        })
        .map_err(|error| RegistryError::Invalid(error.to_string()))?;
        let sealed = Sealed {
            artifact,
            parent,
            size_bytes: u64::from(root_gib) * GIB,
            sealed_ms: now_millis(),
        };
        self.with_store(move |store| store.seal(&lease, &sealed))
            .await
    }

    pub async fn publish_template(
        &self,
        template: ComputerId,
        revision: u64,
        system: SystemId,
        notes: String,
    ) -> Result<u32, RegistryError> {
        let record = self.draft_record(template).await?;
        let (_, _lock) = self.lease(&record.name, Some(&template)).await?;
        self.ready(&record).await?;
        let candidate = self.system(system).await?;
        if candidate.template != template {
            return Err(LifecycleError::Changed(TEMPLATE_VERSION).into());
        }
        self.backend
            .validate_capture(&SystemDisk::read(&candidate)?.capture)
            .await?;
        self.with_store(move |store| {
            store.publish(template, revision, system, &notes, now_millis())
        })
        .await
    }
}

fn expired(state: &Lifecycle, now_ms: u64) -> bool {
    state
        .launch
        .deadline_ms
        .is_some_and(|deadline| deadline <= now_ms)
}

fn check_deadline(state: &Lifecycle, now_ms: u64) -> Result<(), RegistryError> {
    if expired(state, now_ms) {
        return Err(RegistryError::Invalid(EXPIRED.to_owned()));
    }
    Ok(())
}

pub(super) fn private_record(
    name: &str,
    backend: &str,
    image_ref: String,
    image_digest: Option<String>,
    settings: &ComputerSettings,
) -> Result<ComputerRecord, RegistryError> {
    let now = now_millis();
    Ok(ComputerRecord {
        id: ComputerId::generate(),
        name: name.to_owned(),
        backend: backend.to_owned(),
        image_ref,
        image_digest,
        project: None,
        created_by: USER_CREATOR.to_owned(),
        created_ms: now,
        used_ms: now,
        desktop_port: settings
            .capabilities
            .vnc_port
            .map(|_| free_loopback_port())
            .transpose()?,
        settings: encode(name, settings)?,
    })
}
