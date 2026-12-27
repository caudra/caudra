use caudra_config::computers::ComputerNetwork;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    ComputerKind, ComputerRecord, ComputerStoreError, Intent, Lifecycle, LifecycleError, Origin,
    SystemId,
};
use caudra_storage::id::{ComputerId, SpaceId};
use serde::{Deserialize, Serialize};

use super::{
    MISSING_HOME, SystemDisk, TEMPLATE_VERSION, UNSUPPORTED, check_deadline, claim, expired,
    private_record, runtime,
};
use crate::backend::{BackendError, Cancel, Capture, ExecSpec, FreshSource};
use crate::desktop::secret;
#[cfg(debug_assertions)]
use crate::fake::BACKEND_KIND;
use crate::name;
use crate::progress::{Phase, Progress};
use crate::registry::guest::root_script;
use crate::registry::{
    AdminAccess, Computer, ComputerSettings, Computers, Creating, DesktopState, OperationLock,
    RegistryError, VNC_PASSWORD_GUEST_PATH, check_size, decode, gone,
};

const CLONE_GROUP: &str = "clone";
const COMPUTER: &str = "computer";
const CONTROL_ARGV0: &str = "caudra-control";
const FIRST_BOOT: &str = "first";
const CREATION_BOOT: u64 = 1;
const LATER_BOOT: &str = "later";
const NO_DRAFT: &str = "a template draft cannot be cloned. Start a computer from one of its published versions instead";
const NOT_CLONING: &str = "no copy of this computer is waiting to be retried or discarded";
const LINKED_RUNS_CAUDRA: &str = "a running computer that is linked to a template and runs Caudra cannot be copied. Stop it, then copy it. The copy keeps /home and gets the template's system";
const CONTROL_FAILED: &str =
    "could not give the computer a fresh desktop password and machine ID in memory";
const DESKTOP_LATE: &str = "the desktop did not start in time";
pub(crate) const CONTROL_SCRIPT: &str = r#"set -eu
test "$(stat -f -c %T /dev/shm)" = tmpfs
rm -f "$2"
if test "$1" = first && test ! -L /etc/machine-id; then
    tr -d '-' </proc/sys/kernel/random/uuid >/etc/machine-id.caudra
    mv -f /etc/machine-id.caudra /etc/machine-id
fi
install -d -m700 /dev/shm/caudra
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneRequest {
    pub source: ComputerId,
    pub boot: u64,
    pub revision: u64,
    pub name: String,
    pub stop: bool,
    /// The space the copy belongs to, that of its source when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingClone {
    pub clone: ComputerId,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClonePlan {
    record: ComputerRecord,
    from: CloneFrom,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    space: Option<SpaceId>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum CloneFrom {
    Root { group: String },
    System { system: SystemId },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CloneTarget {
    source: ComputerId,
}

impl CloneTarget {
    fn source(state: &Lifecycle) -> Option<ComputerId> {
        if state.kind != ComputerKind::Independent
            || state.system.is_some()
            || state.boot != CREATION_BOOT
        {
            return None;
        }
        let pending = state.pending.as_ref()?;
        if pending.intent != Intent::Create {
            return None;
        }
        let target: Self = serde_json::from_str(pending.plan.as_deref()?).ok()?;
        Some(target.source)
    }
}

impl ClonePlan {
    fn of(state: &Lifecycle) -> Result<Self, RegistryError> {
        let plan = state
            .pending
            .as_ref()
            .filter(|pending| pending.intent == Intent::Clone)
            .and_then(|pending| pending.plan.as_deref())
            .ok_or_else(|| RegistryError::Invalid(NOT_CLONING.to_owned()))?;
        serde_json::from_str(plan).map_err(|error| {
            RegistryError::Invalid(format!("cannot read the pending copy: {error}"))
        })
    }

    fn encode(&self) -> Result<String, RegistryError> {
        serde_json::to_string(self).map_err(|error| RegistryError::Invalid(error.to_string()))
    }

    fn home(&self) -> Result<bool, RegistryError> {
        Ok(decode(&self.record)?.home_gib.is_some())
    }
}

pub fn pending_clone(state: &Lifecycle) -> Option<PendingClone> {
    let plan = ClonePlan::of(state).ok()?;
    Some(PendingClone {
        clone: plan.record.id,
        name: plan.record.name,
    })
}

struct Held {
    record: ComputerRecord,
    state: Lifecycle,
    plan: ClonePlan,
    _lock: Option<OperationLock>,
}

impl Computers {
    pub async fn clone_computer(&self, request: CloneRequest) -> Result<Computer, RegistryError> {
        name::validate(&request.name)?;
        if !self.supports_templates() {
            return Err(RegistryError::Invalid(UNSUPPORTED.to_owned()));
        }
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let found = self.record_of(request.source).await?;
        let (source, _source_lock) = self.lease(&found.name, Some(&request.source)).await?;
        let state = self.at_boot(source.id, Some(request.boot)).await?;
        if state.pending.is_some() {
            return Err(RegistryError::Busy(source.name));
        }
        if state.revision != request.revision {
            return Err(LifecycleError::Changed(COMPUTER).into());
        }
        if state.kind == ComputerKind::Draft {
            return Err(RegistryError::Invalid(NO_DRAFT.to_owned()));
        }
        check_deadline(&state, now_millis())?;
        let target = runtime(&source, &state);
        let running = match self.backend.info(&target).await {
            Ok(info) => Some(info.state.is_up()),
            Err(BackendError::NotFound(_)) if state.kind == ComputerKind::Linked => None,
            Err(error) => return Err(gone(&source.name)(error)),
        };
        if running == Some(true) && !request.stop {
            return Err(RegistryError::Running(source.name));
        }
        if running.is_some()
            && state.kind == ComputerKind::Linked
            && let Err(error) = self
                .backend
                .verify_home(&target, &source.id.to_string())
                .await
        {
            let id = source.id;
            return Err(
                match self
                    .with_store(move |store| store.node_enrollment(id))
                    .await?
                {
                    Some(_) => RegistryError::Invalid(LINKED_RUNS_CAUDRA.to_owned()),
                    None => error.into(),
                },
            );
        }
        let (from, admin) = match running {
            Some(_) => (
                CloneFrom::Root {
                    group: format!("{CLONE_GROUP}-{}", ComputerId::generate().body()),
                },
                None,
            ),
            None => {
                let system = self.next_system(source.id).await?;
                let admin = SystemDisk::read(&self.system(system).await?)?.admin;
                (CloneFrom::System { system }, Some(admin))
            }
        };
        let plan = ClonePlan {
            record: self.clone_record(&source, state.kind, &request.name, admin)?,
            from,
            space: request.space,
        };
        self.absent(&plan.record.name).await?;
        let _clone_lock = self
            .operation_lock(plan.record.id, &plan.record.name)
            .await?;
        let stopping = (running == Some(true)).then_some(target.as_str());
        let _capacity = self.capacity_after_stop(stopping).await?;
        let lease = self
            .begin_operation(&state, Intent::Clone, Some(plan.encode()?))
            .await?;
        if let Err(error) = self.insert_clone(&source, &plan).await {
            self.finish_operation(lease, running == Some(true)).await?;
            return Err(error);
        }
        self.complete(&source, &plan).await
    }

    pub async fn retry_clone(
        &self,
        source: ComputerId,
        revision: u64,
    ) -> Result<Computer, RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let held = self.pending_copy(source, revision).await?;
        check_deadline(&held.state, now_millis())?;
        let copy = &held.plan.record;
        let _clone_lock = self.operation_lock(copy.id, &copy.name).await?;
        if !self.clone_finished(source, copy.id).await? {
            self.rollback_clone(&held.record, &held.state, &held.plan, true)
                .await?;
            self.check_copy(&decode(copy)?)?;
            self.absent(&copy.name).await?;
            let _capacity = self.ensure_capacity().await?;
            self.insert_clone(&held.record, &held.plan).await?;
            return self.complete(&held.record, &held.plan).await;
        }
        self.settle(&held.record, &held.state, &held.plan).await?;
        self.get(&copy.name).await
    }

    pub async fn discard_clone(
        &self,
        source: ComputerId,
        revision: u64,
    ) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let held = self.pending_copy(source, revision).await?;
        self.abandon(&held.record, &held.state, &held.plan, true)
            .await
            .map(drop)
    }

    pub(super) async fn reconcile_clone(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        now_ms: u64,
    ) -> Result<bool, RegistryError> {
        let plan = ClonePlan::of(state)?;
        match self
            .abandon(record, state, &plan, gives_up(state, now_ms))
            .await
        {
            Err(RegistryError::Busy(_)) => Ok(false),
            other => other,
        }
    }

    pub(super) async fn reconcile_clone_target(
        &self,
        record: &ComputerRecord,
        state: &Lifecycle,
        now_ms: u64,
    ) -> Result<bool, RegistryError> {
        let source = CloneTarget::source(state)
            .ok_or_else(|| RegistryError::Invalid(NOT_CLONING.to_owned()))?;
        let held = match self.source_of(source, record.id).await {
            Err(RegistryError::Busy(_)) => return Ok(false),
            other => other?,
        };
        let Some(held) = held else {
            self.rollback_target(source, record, true).await?;
            return Ok(true);
        };
        self.remove_owned_capture(&held.record, &held.state, &held.plan)
            .await?;
        self.rollback_target(source, &held.plan.record, true)
            .await?;
        if gives_up(&held.state, now_ms) {
            self.release_source(&held.record, &held.state).await?;
        }
        Ok(true)
    }

    pub(in crate::registry) async fn prepare_control(
        &self,
        runtime: &str,
        first_boot: bool,
    ) -> Result<(), RegistryError> {
        self.run_boot_step(runtime, &control_spec(first_boot), CONTROL_FAILED)
            .await
    }

    pub(in crate::registry) async fn boot_volatile_desktop(
        &self,
        record: &ComputerRecord,
        boot: u64,
        settings: &ComputerSettings,
        runtime: &str,
        port: Option<u16>,
    ) -> Result<(), RegistryError> {
        let Some(port) = port else {
            return Ok(());
        };
        let password = self.prepare_password(record.id, boot, runtime).await?;
        #[cfg(debug_assertions)]
        if self.backend.kind() == BACKEND_KIND && settings.desktop_command.is_empty() {
            password.keep();
            return Ok(());
        }
        let mut desktop = self
            .begin_boot(record.id, runtime, settings, Some(port))
            .ok_or_else(|| RegistryError::NoDesktop(record.name.clone()))?;
        desktop.volatile_password();
        self.boot(desktop).await;
        match self.settled_desktop(record.id).await {
            Some(DesktopState::Ready) => {}
            Some(DesktopState::Failed(reason)) => return Err(RegistryError::Invalid(reason)),
            _ => return Err(RegistryError::Invalid(DESKTOP_LATE.to_owned())),
        }
        password.keep();
        Ok(())
    }

    async fn pending_copy(&self, source: ComputerId, revision: u64) -> Result<Held, RegistryError> {
        let found = self.record_of(source).await?;
        let (record, lock) = self.lease(&found.name, Some(&source)).await?;
        let state = self.lifecycle(source).await?;
        if state.revision != revision {
            return Err(LifecycleError::Changed(COMPUTER).into());
        }
        Ok(Held {
            plan: ClonePlan::of(&state)?,
            record,
            state,
            _lock: lock,
        })
    }

    async fn source_of(
        &self,
        source: ComputerId,
        target: ComputerId,
    ) -> Result<Option<Held>, RegistryError> {
        let found = match self.record_of(source).await {
            Err(RegistryError::Replaced(_)) => return Ok(None),
            other => other?,
        };
        let (record, lock) = self.lease(&found.name, Some(&source)).await?;
        let state = self.lifecycle(source).await?;
        Ok(ClonePlan::of(&state)
            .ok()
            .filter(|plan| plan.record.id == target)
            .map(|plan| Held {
                record,
                state,
                plan,
                _lock: lock,
            }))
    }

    pub(in crate::registry) async fn record_of(
        &self,
        computer: ComputerId,
    ) -> Result<ComputerRecord, RegistryError> {
        self.with_store(|store| store.list())
            .await?
            .into_iter()
            .find(|record| record.id == computer)
            .ok_or_else(|| RegistryError::Replaced(computer.to_string()))
    }

    async fn next_system(&self, computer: ComputerId) -> Result<SystemId, RegistryError> {
        self.with_store(move |store| store.resolve(computer))
            .await?
            .map(|system| system.id)
            .ok_or_else(|| LifecycleError::Changed(TEMPLATE_VERSION).into())
    }

    /// The record of a copy of `source` named `name`, which takes its administrator access from
    /// `version`'s when it copies a template version rather than `source`'s own disk.
    pub(in crate::registry) fn clone_record(
        &self,
        source: &ComputerRecord,
        kind: ComputerKind,
        name: &str,
        version: Option<AdminAccess>,
    ) -> Result<ComputerRecord, RegistryError> {
        let mut settings = decode(source)?;
        if kind != ComputerKind::Independent && settings.home_gib.is_none() {
            return Err(RegistryError::Invalid(MISSING_HOME.to_owned()));
        }
        self.check_copy(&settings)?;
        if let Some(admin) = version {
            settings.admin = admin;
        }
        settings.network = ComputerNetwork::None;
        settings.revision = 0;
        settings.volatile_desktop = true;
        let mut record = private_record(
            name,
            self.backend.kind(),
            source.image_ref.clone(),
            source.image_digest.clone(),
            &settings,
        )?;
        record.project.clone_from(&source.project);
        Ok(record)
    }

    fn check_copy(&self, settings: &ComputerSettings) -> Result<(), RegistryError> {
        match settings.home_gib {
            Some(home_gib) => self.check_disks(&settings.size(), home_gib),
            None => check_size(&settings.size(), &self.config).map(drop),
        }
    }

    pub(in crate::registry) async fn absent(&self, name: &str) -> Result<(), RegistryError> {
        let owned = name.to_owned();
        if self
            .with_store(move |store| store.get(&owned))
            .await?
            .is_some()
        {
            return Err(ComputerStoreError::NameTaken(name.to_owned()).into());
        }
        match self.backend.info(name).await {
            Ok(_) => Err(BackendError::AlreadyExists(name.to_owned()).into()),
            Err(BackendError::NotFound(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn insert_clone(
        &self,
        source: &ComputerRecord,
        plan: &ClonePlan,
    ) -> Result<(), RegistryError> {
        let record = plan.record.clone();
        let target = serde_json::to_string(&CloneTarget { source: source.id })
            .map_err(|error| RegistryError::Invalid(error.to_string()))?;
        let (source, named) = (source.id, plan.space);
        self.with_store(move |store| {
            let space = match named {
                Some(space) => space,
                None => store.space(source)?,
            };
            store.insert_as(
                &record,
                &Origin::Independent { from: None },
                space,
                &claim(Some(target)),
            )
        })
        .await?;
        Ok(())
    }

    pub(in crate::registry) async fn retire_disk_password(
        &self,
        source: &ComputerRecord,
    ) -> Result<(), RegistryError> {
        let current = self.expected(&source.name, Some(&source.id)).await?;
        let mut settings = decode(&current)?;
        if current.desktop_port.is_some() && !volatile_desktop(&settings) {
            settings.volatile_desktop = true;
            self.replace_settings(&current, &settings).await?;
        }
        secret::remove(&self.secrets_dir()?, source.id)?;
        Ok(())
    }

    async fn clone_finished(
        &self,
        source: ComputerId,
        clone: ComputerId,
    ) -> Result<bool, RegistryError> {
        Ok(self
            .with_store(move |store| store.lifecycle(clone))
            .await?
            .is_some_and(|state| CloneTarget::source(&state) != Some(source)))
    }

    async fn complete(
        &self,
        source: &ComputerRecord,
        plan: &ClonePlan,
    ) -> Result<Computer, RegistryError> {
        let state = self.lifecycle(source.id).await?;
        if let Err(error) = self.build(source, &state, plan).await {
            return Err(self.recover(source, plan, error).await);
        }
        self.settle(source, &state, plan).await?;
        self.get(&plan.record.name).await
    }

    async fn build(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
        plan: &ClonePlan,
    ) -> Result<(), RegistryError> {
        let copy = &plan.record;
        let (creating, cancel) =
            Creating::new(self, copy.id, &copy.name, Progress::of(Phase::Starting));
        let built = async {
            let home = plan.home()?;
            self.halt(source, state).await?;
            let capture = self.capture_source(source, state, plan).await?;
            still_wanted(&cancel, state, &copy.name)?;
            if home {
                self.backend
                    .copy_home(&source.id.to_string(), &copy.id.to_string())
                    .await?;
            }
            still_wanted(&cancel, state, &copy.name)?;
            let copied = self.lifecycle(copy.id).await?;
            let admin = decode(copy)?.admin;
            let fresh = (FreshSource::Capture(capture), admin);
            self.boot_private(copy, &copied, Some(fresh), None).await?;
            still_wanted(&cancel, state, &copy.name)?;
            self.retire_disk_password(source).await?;
            let lease = copied.lease().ok_or(LifecycleError::Changed(COMPUTER))?;
            self.finish_operation(lease, true).await
        }
        .await;
        drop(creating);
        built
    }

    pub(in crate::registry) async fn halt(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
    ) -> Result<(), RegistryError> {
        let target = runtime(source, state);
        match self.backend.info(&target).await {
            Ok(info) if info.state.is_up() => {}
            Ok(_) | Err(BackendError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        if volatile_desktop(&decode(source)?) {
            return self.end_boot(source, state, false).await;
        }
        self.backend.stop(&target).await?;
        self.forget_desktop(source.id);
        Ok(())
    }

    async fn capture_source(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
        plan: &ClonePlan,
    ) -> Result<Capture, RegistryError> {
        let group = match &plan.from {
            CloneFrom::Root { group } => group,
            CloneFrom::System { system } => {
                let disk = SystemDisk::read(&self.system(*system).await?)?;
                if disk.root_gib > decode(&plan.record)?.disk_gib {
                    return Err(RegistryError::Invalid(format!(
                        "the template version needs {} GiB for its system. Increase the system disk first",
                        disk.root_gib
                    )));
                }
                self.backend.validate_capture(&disk.capture).await?;
                return Ok(disk.capture);
            }
        };
        let target = runtime(source, state);
        if matches!(
            state.kind,
            ComputerKind::Independent | ComputerKind::Disposable
        ) {
            self.backend
                .prepare_node_disks(&target, source.id, plan.home()?, false)
                .await?;
        }
        if plan.home()? {
            self.backend
                .verify_home(&target, &source.id.to_string())
                .await?;
        }
        match self.backend.recover_capture(&target, group).await? {
            Some(capture) => Ok(capture),
            None => Ok(self.backend.capture(&target, group).await?),
        }
    }

    async fn settle(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
        plan: &ClonePlan,
    ) -> Result<(), RegistryError> {
        self.remove_owned_capture(source, state, plan).await?;
        self.release_source(source, state).await
    }

    async fn release_source(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
    ) -> Result<(), RegistryError> {
        let lease = state
            .lease()
            .ok_or_else(|| RegistryError::Invalid(NOT_CLONING.to_owned()))?;
        match state.kind {
            ComputerKind::Disposable => self.discard_private(source, state).await,
            ComputerKind::Linked => {
                self.end_boot(source, state, true).await?;
                self.finish_operation(lease, false).await
            }
            ComputerKind::Independent | ComputerKind::Draft => {
                self.finish_operation(lease, false).await
            }
        }
    }

    async fn abandon(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
        plan: &ClonePlan,
        discard_unfinished: bool,
    ) -> Result<bool, RegistryError> {
        let copy = &plan.record;
        let _clone_lock = self.operation_lock(copy.id, &copy.name).await?;
        if !self.clone_finished(source.id, copy.id).await? {
            if !discard_unfinished {
                return Ok(false);
            }
            self.rollback_clone(source, state, plan, true).await?;
        }
        self.settle(source, state, plan).await?;
        Ok(true)
    }

    async fn recover(
        &self,
        source: &ComputerRecord,
        plan: &ClonePlan,
        error: RegistryError,
    ) -> RegistryError {
        let ours = !matches!(
            error,
            RegistryError::Backend(BackendError::AlreadyExists(_))
        );
        let undone = async {
            let state = self.lifecycle(source.id).await?;
            self.rollback_clone(source, &state, plan, ours).await?;
            if gives_up(&state, now_millis()) {
                self.release_source(source, &state).await?;
            }
            Ok::<_, RegistryError>(())
        }
        .await;
        if let Err(cleanup) = undone {
            tracing::warn!(
                computer = %source.name,
                copy = %plan.record.name,
                error = %cleanup,
                "a failed copy left parts to retry or discard"
            );
        }
        error
    }

    async fn rollback_clone(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
        plan: &ClonePlan,
        vm_ours: bool,
    ) -> Result<(), RegistryError> {
        self.remove_owned_capture(source, state, plan).await?;
        self.rollback_target(source.id, &plan.record, vm_ours).await
    }

    async fn rollback_target(
        &self,
        source: ComputerId,
        copy: &ComputerRecord,
        vm_ours: bool,
    ) -> Result<(), RegistryError> {
        let id = copy.id;
        if let Some(copied) = self.with_store(move |store| store.lifecycle(id)).await? {
            if CloneTarget::source(&copied) != Some(source) {
                return Err(LifecycleError::Changed(COMPUTER).into());
            }
            if vm_ours {
                match self.backend.info(&copy.name).await {
                    Ok(info) => {
                        if decode(copy)?.home_gib.is_some() {
                            self.backend
                                .verify_home(&copy.name, &id.to_string())
                                .await?;
                        }
                        if info.state.is_up() {
                            self.backend.stop(&copy.name).await?;
                        }
                        self.backend.remove(&copy.name).await?;
                    }
                    Err(BackendError::NotFound(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            self.forget_desktop(id);
            secret::remove_at(self.boot_secret(id, copied.boot)?)?;
        }
        if decode(copy)?.home_gib.is_some() {
            self.backend.remove_home(&id.to_string()).await?;
        }
        let name = copy.name.clone();
        self.with_store(move |store| store.remove_if(&name, id))
            .await?;
        Ok(())
    }

    async fn remove_owned_capture(
        &self,
        source: &ComputerRecord,
        state: &Lifecycle,
        plan: &ClonePlan,
    ) -> Result<(), RegistryError> {
        if let CloneFrom::Root { group } = &plan.from
            && let Some(capture) = self
                .backend
                .recover_capture(&runtime(source, state), group)
                .await?
        {
            self.backend.remove_capture(&capture).await?;
        }
        Ok(())
    }
}

pub(in crate::registry) fn volatile_desktop(settings: &ComputerSettings) -> bool {
    settings.home_gib.is_some() || settings.volatile_desktop
}

fn gives_up(source: &Lifecycle, now_ms: u64) -> bool {
    match source.kind {
        ComputerKind::Independent | ComputerKind::Draft => true,
        ComputerKind::Disposable => expired(source, now_ms),
        ComputerKind::Linked => false,
    }
}

fn still_wanted(cancel: &Cancel, source: &Lifecycle, name: &str) -> Result<(), RegistryError> {
    if cancel.is_cancelled() {
        return Err(RegistryError::Cancelled(name.to_owned()));
    }
    check_deadline(source, now_millis())
}

fn control_spec(first_boot: bool) -> ExecSpec {
    let mode = if first_boot { FIRST_BOOT } else { LATER_BOOT };
    root_script(
        CONTROL_SCRIPT,
        &[CONTROL_ARGV0, mode, VNC_PASSWORD_GUEST_PATH],
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use caudra_config::ComputersConfig;
    use caudra_config::computers::ComputerNetwork;
    use caudra_storage::StateDir;
    use caudra_storage::auth::now_millis;
    use caudra_storage::computers::{
        ComputerKind, ComputerStore, ComputerStoreError, Intent, LifecycleError, SystemId,
    };
    use caudra_storage::id::{ComputerId, NodeId, SpaceId};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{Access, GENERAL, ItemKind, SpaceError};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CloneFrom, ClonePlan, CloneRequest, LINKED_RUNS_CAUDRA, NO_DRAFT, control_spec,
        pending_clone, runtime,
    };
    use crate::backend::{BackendError, ComputerBackend, ComputerState, FileRead, ImageInfo, Size};
    use crate::catalog::{Catalog, CatalogImage, USER_LABEL, VNC_LABEL};
    use crate::desktop::secret;
    use crate::fake::{CannedExec, FakeBackend};
    use crate::firewall::Policy;
    use crate::microsandbox::node::NodeTransport;
    use crate::registry::templates::UNSUPPORTED_BASE;
    use crate::registry::templates::disposable::{DisposableRequest, DisposableSource, NewNode};
    use crate::registry::tests::{access, space};
    use crate::registry::{
        AdminAccess, Computer, Computers, CreateRequest, DraftRequest, LinkedRequest,
        RegistryError, USER_CREATOR,
    };

    const BASE: &str = "dev-ubuntu";
    const IMAGE: &str = "ubuntu:local";
    const DESKTOP_IMAGE: &str = "ubuntu:desktop";
    const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    const IMAGE_USER: &str = "ubuntu";
    const KALI_BASE: &str = "dev-kali";
    const KALI_IMAGE: &str = "kali:local";
    const KALI_USER: &str = "kali";
    const VNC_PORT: &str = "5901";
    const DRAFT: &str = "draft";
    const LINKED: &str = "linked";
    const WORK: &str = "work";
    const COPY: &str = "copy";
    const GROUP: &str = "clone-interrupted";
    const ARCHIVE: [u8; 32] = [7; 32];
    const HOME_GIB: u32 = 2;
    const MINUTES: u32 = 30;
    const HOME_FILE: &str = "/home/ubuntu/owner";
    const ROOT_FILE: &str = "/etc/version";
    const FIRST: &[u8] = b"first";
    const SECOND: &[u8] = b"second";
    const PASSWORDS: &str = "desktop-passwords";
    const CAPACITY: &str = "capacity.lock";
    const READ: FileRead = FileRead {
        offset: 0,
        length: 64,
        max_size: None,
    };
    const SIZE: Size = Size {
        cpus: 2,
        memory_mib: 4096,
        disk_gib: 16,
    };

    struct Fixture {
        _temp: TempDir,
        state: StateDir,
        backend: Arc<FakeBackend>,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let state = StateDir::from_path(temp.path().to_owned());
            let backend = Arc::new(FakeBackend::with_capacity_lock(temp.path().join(CAPACITY)));
            backend.on_exec(control_spec(true).command, CannedExec::default());
            backend.add_image(
                IMAGE,
                ImageInfo {
                    digest: Some(DIGEST.to_owned()),
                    labels: BTreeMap::from([(USER_LABEL.to_owned(), IMAGE_USER.to_owned())]),
                    command: Vec::new(),
                },
            );
            Self {
                _temp: temp,
                state,
                backend,
            }
        }

        async fn open(&self) -> Computers {
            let store = ComputerStore::open(&self.state).unwrap();
            let backend: Arc<dyn ComputerBackend> = self.backend.clone();
            let mut computers = Computers::open(store, backend, ComputersConfig::default())
                .await
                .unwrap()
                .computers;
            computers.secrets = Some(self.secrets());
            computers.catalog = Catalog::of(vec![CatalogImage {
                id: BASE.to_owned(),
                reference: IMAGE.to_owned(),
                digest: Some(DIGEST.to_owned()),
                title: None,
                description: None,
                desktop: false,
                arch: Vec::new(),
                size_bytes: None,
                recommended_memory_mib: None,
                preview: false,
                configured: false,
            }]);
            computers
        }

        fn secrets(&self) -> PathBuf {
            self.state.path().join(PASSWORDS)
        }
    }

    fn request(source: &Computer, stop: bool) -> CloneRequest {
        CloneRequest {
            source: source.record.id,
            boot: source.lifecycle.boot,
            revision: source.lifecycle.revision,
            name: COPY.to_owned(),
            stop,
            space: None,
        }
    }

    async fn read(computers: &Computers, name: &str, path: &str) -> Vec<u8> {
        computers
            .read_file(name, path, READ, None)
            .await
            .unwrap()
            .bytes
            .to_vec()
    }

    fn unknown(result: Result<Computer, RegistryError>) -> bool {
        matches!(
            result,
            Err(RegistryError::Store(ComputerStoreError::Unknown(_)))
        )
    }

    async fn sealed(computers: &Computers) -> (ComputerId, SystemId) {
        let draft = computers
            .new_template(DraftRequest {
                name: DRAFT.to_owned(),
                image: BASE.to_owned(),
                digest: DIGEST.to_owned(),
                size: SIZE,
                home_gib: HOME_GIB,
            })
            .await
            .unwrap();
        let template = draft.record.id;
        computers
            .write_file(DRAFT, ROOT_FILE, FIRST, Some(&template))
            .await
            .unwrap();
        computers.stop(DRAFT, Some(&template)).await.unwrap();
        let revision = computers.template(template).await.unwrap().revision;
        let system = computers.seal_template(template, revision).await.unwrap();
        (template, system)
    }

    async fn preview(computers: &Computers, template: ComputerId, system: SystemId) -> Computer {
        let revision = computers.template(template).await.unwrap().revision;
        computers
            .preview_template(template, revision, system)
            .await
            .unwrap()
    }

    async fn publish(computers: &Computers, template: ComputerId, system: SystemId) -> u32 {
        let preview = preview(computers, template, system).await;
        computers
            .remove(&preview.record.name, true, Some(&preview.record.id))
            .await
            .unwrap();
        let revision = computers.template(template).await.unwrap().revision;
        computers
            .publish_template(template, revision, system, String::new())
            .await
            .unwrap()
    }

    async fn linked(computers: &Computers) -> Computer {
        let (template, system) = sealed(computers).await;
        let version = publish(computers, template, system).await;
        let linked = computers
            .new_linked(LinkedRequest {
                name: LINKED.to_owned(),
                template,
                version,
                follow: true,
                firewall: None,
                size: SIZE,
                home_gib: HOME_GIB,
                space: None,
            })
            .await
            .unwrap();
        let id = Some(&linked.record.id);
        computers
            .write_file(LINKED, HOME_FILE, FIRST, id)
            .await
            .unwrap();
        computers
            .write_file(LINKED, ROOT_FILE, SECOND, id)
            .await
            .unwrap();
        linked
    }

    #[test_case(KALI_USER, true; "its_own_user")]
    #[test_case(IMAGE_USER, false; "the_user_of_another_base")]
    #[tokio::test]
    async fn a_kali_base_makes_a_draft_only_for_its_user(user: &str, made: bool) {
        let fixture = Fixture::new();
        fixture.backend.add_image(
            KALI_IMAGE,
            ImageInfo {
                digest: Some(DIGEST.to_owned()),
                labels: BTreeMap::from([(USER_LABEL.to_owned(), user.to_owned())]),
                command: Vec::new(),
            },
        );
        let mut computers = fixture.open().await;
        computers.catalog = Catalog::of(vec![CatalogImage {
            id: KALI_BASE.to_owned(),
            reference: KALI_IMAGE.to_owned(),
            ..computers.catalog.images()[0].clone()
        }]);

        let draft = computers
            .new_template(DraftRequest {
                name: DRAFT.to_owned(),
                image: KALI_BASE.to_owned(),
                digest: DIGEST.to_owned(),
                size: SIZE,
                home_gib: HOME_GIB,
            })
            .await;

        match draft {
            Ok(draft) => {
                assert!(made);
                assert_eq!(draft.settings.capabilities.user.as_deref(), Some(KALI_USER));
            }
            Err(error) => {
                assert!(!made);
                assert_eq!(error.to_string(), UNSUPPORTED_BASE);
            }
        }
    }

    #[tokio::test]
    async fn a_linked_node_rejects_live_capture_before_stopping_and_copies_only_the_unmounted_home()
    {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let source = linked(&computers).await;
        let id = source.record.id;
        computers.stop(LINKED, Some(&id)).await.unwrap();
        let hub = NodeId::generate();
        let mut store = ComputerStore::open(&fixture.state).unwrap();
        store
            .enroll_node(
                &computers.lifecycle(id).await.unwrap(),
                hub,
                hub,
                ARCHIVE,
                now_millis(),
            )
            .unwrap();
        computers.start(LINKED, Some(&id)).await.unwrap();
        let source = computers.get(LINKED).await.unwrap();
        assert!(matches!(
            computers.clone_computer(request(&source, true)).await,
            Err(RegistryError::Invalid(reason)) if reason == LINKED_RUNS_CAUDRA
        ));
        assert!(computers.get(LINKED).await.unwrap().state.unwrap().is_up());
        computers.stop(LINKED, Some(&id)).await.unwrap();
        let stopped = computers.get(LINKED).await.unwrap();
        let copy = computers
            .clone_computer(request(&stopped, false))
            .await
            .unwrap();
        assert!(store.node_enrollment(copy.record.id).unwrap().is_none());
        assert_eq!(fixture.backend.node_disks(COPY), None);
        assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
    }

    #[test_case(true; "stopped_by_the_clone")]
    #[test_case(false; "stopped_before_with_its_system_reset")]
    #[tokio::test]
    async fn a_linked_copy_keeps_its_home_and_the_system_it_had(running: bool) {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let linked = linked(&computers).await;
        let id = linked.record.id;
        if !running {
            computers.stop(LINKED, Some(&id)).await.unwrap();
        }
        let source = computers.get(LINKED).await.unwrap();

        let copy = computers
            .clone_computer(request(&source, running))
            .await
            .unwrap();

        assert_eq!(copy.lifecycle.kind, ComputerKind::Independent);
        assert!(copy.lifecycle.pending.is_none());
        assert_ne!(copy.record.id, id);
        assert_eq!(copy.settings.home_gib, Some(HOME_GIB));
        assert_eq!(copy.settings.network, ComputerNetwork::None);
        assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
        let system = if running { SECOND } else { FIRST };
        assert_eq!(read(&computers, COPY, ROOT_FILE).await, system);
        let released = computers.get(LINKED).await.unwrap();
        assert!(released.lifecycle.pending.is_none());
        assert!(matches!(
            fixture
                .backend
                .info(&runtime(&linked.record, &linked.lifecycle))
                .await,
            Err(BackendError::NotFound(_))
        ));
        computers.start(LINKED, Some(&id)).await.unwrap();
        assert_eq!(read(&computers, LINKED, HOME_FILE).await, FIRST);
        assert_eq!(read(&computers, LINKED, ROOT_FILE).await, FIRST);
        computers.remove(LINKED, true, Some(&id)).await.unwrap();
        assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
    }

    #[test_case(&[AdminAccess::Restricted]; "restricted_by_the_next_version")]
    #[test_case(&[AdminAccess::Restricted, AdminAccess::Allowed]; "allowed_again_by_the_next_version")]
    #[tokio::test]
    async fn a_stopped_linked_copy_takes_administrator_access_from_the_version_it_copies(
        versions: &[AdminAccess],
    ) {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let linked = linked(&computers).await;
        let id = Some(&linked.record.id);
        let template = linked.lifecycle.template.unwrap();
        computers.stop(LINKED, id).await.unwrap();
        for admin in versions {
            computers.start(LINKED, id).await.unwrap();
            computers.stop(LINKED, id).await.unwrap();
            computers.set_admin(DRAFT, &template, *admin).await.unwrap();
            let revision = computers.template(template).await.unwrap().revision;
            let system = computers.seal_template(template, revision).await.unwrap();
            publish(&computers, template, system).await;
        }
        let source = computers.get(LINKED).await.unwrap();

        let copy = computers
            .clone_computer(request(&source, false))
            .await
            .unwrap();

        let expected = *versions.last().unwrap();
        assert_ne!(source.settings.admin, expected);
        assert_eq!(copy.settings.admin, expected);
        assert_eq!(
            fixture
                .backend
                .restricted(&runtime(&copy.record, &copy.lifecycle)),
            !expected.is_allowed()
        );
    }

    #[tokio::test]
    async fn a_copy_is_refused_before_anything_changes() {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        linked(&computers).await;
        let source = computers.get(LINKED).await.unwrap();
        let draft = computers.get(DRAFT).await.unwrap();
        let stale_revision = CloneRequest {
            revision: source.lifecycle.revision + 1,
            ..request(&source, true)
        };
        let stale_boot = CloneRequest {
            boot: source.lifecycle.boot + 1,
            ..request(&source, true)
        };
        let taken = CloneRequest {
            name: DRAFT.to_owned(),
            ..request(&source, true)
        };

        assert!(matches!(
            computers.clone_computer(request(&source, false)).await,
            Err(RegistryError::Running(name)) if name == LINKED
        ));
        for stale in [stale_revision, stale_boot] {
            assert!(matches!(
                computers.clone_computer(stale).await,
                Err(RegistryError::Lifecycle(error)) if matches!(*error, LifecycleError::Changed(_))
            ));
        }
        assert!(matches!(
            computers.clone_computer(taken).await,
            Err(RegistryError::Store(ComputerStoreError::NameTaken(_)))
        ));
        assert!(matches!(
            computers.clone_computer(request(&draft, true)).await,
            Err(RegistryError::Invalid(reason)) if reason == NO_DRAFT
        ));
        assert_eq!(
            computers.get(LINKED).await.unwrap().lifecycle,
            source.lifecycle
        );
        assert!(unknown(computers.get(COPY).await));
    }

    #[test_case(true, false; "retried")]
    #[test_case(false, false; "discarded")]
    #[test_case(true, true; "retried_after_freeing_space")]
    #[tokio::test]
    async fn a_failed_copy_keeps_the_linked_system_until_retried_or_discarded(
        retry: bool,
        full: bool,
    ) {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let id = linked(&computers).await.record.id;
        let source = computers.get(LINKED).await.unwrap();
        if full {
            fixture.backend.fill_disk_on_copy();
        } else {
            fixture.backend.fail_next_create();
        }

        assert!(
            computers
                .clone_computer(request(&source, true))
                .await
                .is_err()
        );

        let pending = computers.get(LINKED).await.unwrap();
        let intent = pending
            .lifecycle
            .pending
            .as_ref()
            .map(|pending| pending.intent);
        assert_eq!(intent, Some(Intent::Clone));
        let planned = pending_clone(&pending.lifecycle).map(|copy| copy.name);
        assert_eq!(planned.as_deref(), Some(COPY));
        assert!(unknown(computers.get(COPY).await));
        let root = runtime(&pending.record, &pending.lifecycle);
        assert_eq!(
            fixture.backend.info(&root).await.unwrap().state,
            ComputerState::Stopped
        );
        assert!(
            !computers
                .reconcile_clone(&pending.record, &pending.lifecycle, now_millis())
                .await
                .unwrap()
        );
        assert!(computers.start(LINKED, Some(&id)).await.is_err());
        let revision = pending.lifecycle.revision;
        if retry {
            computers.retry_clone(id, revision).await.unwrap();
            assert_eq!(read(&computers, COPY, ROOT_FILE).await, SECOND);
            assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
        } else {
            computers.discard_clone(id, revision).await.unwrap();
            assert!(unknown(computers.get(COPY).await));
        }
        assert!(
            computers
                .get(LINKED)
                .await
                .unwrap()
                .lifecycle
                .pending
                .is_none()
        );
        assert!(matches!(
            fixture.backend.info(&root).await,
            Err(BackendError::NotFound(_))
        ));
        computers.start(LINKED, Some(&id)).await.unwrap();
        assert_eq!(read(&computers, LINKED, HOME_FILE).await, FIRST);
    }

    #[test_case(false; "kept")]
    #[test_case(true; "expired_after_a_failed_copy")]
    #[tokio::test]
    async fn a_disposable_ends_once_its_copy_runs_or_its_deadline_passes(fail: bool) {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let (template, system) = sealed(&computers).await;
        let disposable = preview(&computers, template, system).await;
        let name = disposable.record.name.clone();
        computers
            .write_file(&name, HOME_FILE, FIRST, Some(&disposable.record.id))
            .await
            .unwrap();
        if fail {
            fixture.backend.fail_next_create();
        }

        let copied = computers.clone_computer(request(&disposable, true)).await;

        if fail {
            assert!(copied.is_err());
            let pending = computers.get(&name).await.unwrap();
            let deadline = pending.lifecycle.launch.deadline_ms.unwrap();
            let (record, state) = (&pending.record, &pending.lifecycle);
            assert!(
                !computers
                    .reconcile_clone(record, state, deadline - 1)
                    .await
                    .unwrap()
            );
            assert!(
                computers
                    .reconcile_clone(record, state, deadline)
                    .await
                    .unwrap()
            );
            assert!(unknown(computers.get(COPY).await));
        } else {
            assert_eq!(copied.unwrap().lifecycle.kind, ComputerKind::Independent);
            assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
        }
        assert!(unknown(computers.get(&name).await));
    }

    #[tokio::test]
    async fn a_disposable_that_runs_caudra_can_be_kept() {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let hub = NodeId::generate();
        let disposable = computers
            .new_enrolled_disposable(
                DisposableRequest {
                    source: DisposableSource::Image {
                        image: BASE.to_owned(),
                        digest: DIGEST.to_owned(),
                        admin: AdminAccess::Allowed,
                    },
                    size: SIZE,
                    home_gib: HOME_GIB,
                    minutes: MINUTES,
                    firewall: Policy::offline(),
                    space: None,
                },
                NewNode {
                    hub,
                    host: hub,
                    archive_sha256: ARCHIVE,
                },
            )
            .await
            .unwrap();
        let (name, id) = (&disposable.record.name, disposable.record.id);
        assert_eq!(
            fixture.backend.launches().last().unwrap().node,
            Some((id, NodeTransport::Pipe))
        );
        for (path, content) in [(HOME_FILE, FIRST), (ROOT_FILE, SECOND)] {
            computers
                .write_file(name, path, content, Some(&id))
                .await
                .unwrap();
        }

        let copy = computers
            .clone_computer(request(&disposable, true))
            .await
            .unwrap();

        let store = ComputerStore::open(&fixture.state).unwrap();
        assert!(store.node_enrollment(copy.record.id).unwrap().is_none());
        assert_eq!(fixture.backend.node_disks(COPY), None);
        assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
        assert_eq!(read(&computers, COPY, ROOT_FILE).await, SECOND);
        assert!(unknown(computers.get(name).await));
    }

    #[tokio::test]
    async fn an_independent_copy_detaches_node_disks_before_capturing_the_root() {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let created = computers
            .create(CreateRequest {
                name: WORK.to_owned(),
                image: IMAGE.to_owned(),
                created_by: USER_CREATOR.to_owned(),
                ..CreateRequest::default()
            })
            .await
            .unwrap();
        let id = created.record.id;
        let hub = NodeId::generate();
        let mut store = ComputerStore::open(&fixture.state).unwrap();
        store
            .enroll_node(&created.lifecycle, hub, hub, ARCHIVE, now_millis())
            .unwrap();
        computers.stop(WORK, Some(&id)).await.unwrap();
        computers.start(WORK, Some(&id)).await.unwrap();
        let source = computers.get(WORK).await.unwrap();
        assert_eq!(fixture.backend.node_disks(WORK), Some(id));
        let copy = computers
            .clone_computer(request(&source, true))
            .await
            .unwrap();
        assert!(store.node_enrollment(copy.record.id).unwrap().is_none());
        assert_eq!(fixture.backend.node_disks(COPY), None);
        assert_eq!(fixture.backend.node_disks(WORK), None);
        computers.start(WORK, Some(&id)).await.unwrap();
        assert_eq!(fixture.backend.node_disks(WORK), Some(id));
    }

    #[tokio::test]
    async fn clone_inherits_home_not_shares() {
        let fixture = Fixture::new();
        let state = &fixture.state;
        let (release, client) = (space(state, "Release"), space(state, "Client"));
        let computers = fixture.open().await;
        let source = computers
            .create(CreateRequest {
                name: WORK.to_owned(),
                image: IMAGE.to_owned(),
                space: Some(release),
                created_by: USER_CREATOR.to_owned(),
                ..CreateRequest::default()
            })
            .await
            .unwrap();
        let id = source.record.id.to_string();
        SessionDatabase::open_state(state)
            .unwrap()
            .spaces()
            .share(
                ItemKind::Computer,
                &id,
                client,
                Some(Access::Use),
                USER_CREATOR,
            )
            .unwrap();

        let copy = computers
            .clone_computer(request(&source, true))
            .await
            .unwrap();

        let held = [release, client].map(|space| access(state, space, copy.record.id));
        assert_eq!(held, [Some(Access::Home), None]);
    }

    #[test_case(false; "at_once")]
    #[test_case(true; "after_a_retry")]
    #[tokio::test]
    async fn a_copy_belongs_to_the_space_it_names(fail: bool) {
        let fixture = Fixture::new();
        let release = space(&fixture.state, "Release");
        let computers = fixture.open().await;
        linked(&computers).await;
        let source = computers.get(LINKED).await.unwrap();
        if fail {
            fixture.backend.fail_next_create();
        }

        let named = CloneRequest {
            space: Some(release),
            ..request(&source, true)
        };
        let mut copied = computers.clone_computer(named).await;
        if fail {
            assert!(copied.is_err());
            let revision = computers.get(LINKED).await.unwrap().lifecycle.revision;
            copied = computers.retry_clone(source.record.id, revision).await;
        }

        let copy = copied.unwrap().record.id;
        let held = [release, GENERAL].map(|space| access(&fixture.state, space, copy));
        assert_eq!(held, [Some(Access::Home), None]);
    }

    #[tokio::test]
    async fn a_copy_for_an_unknown_space_leaves_its_source_running() {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        linked(&computers).await;
        let source = computers.get(LINKED).await.unwrap();

        let named = CloneRequest {
            space: Some(SpaceId::generate()),
            ..request(&source, true)
        };
        let refused = computers.clone_computer(named).await;

        assert!(matches!(
            refused,
            Err(RegistryError::Store(ComputerStoreError::Space(error)))
                if matches!(*error, SpaceError::NotFound(_))
        ));
        assert!(unknown(computers.get(COPY).await));
        let source = computers.get(LINKED).await.unwrap();
        assert!(source.lifecycle.pending.is_none());
        assert!(source.state.unwrap().is_up());
    }

    #[tokio::test]
    async fn an_independent_copy_keeps_home_on_its_disk_and_retires_the_source_disk_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(
            DESKTOP_IMAGE,
            ImageInfo {
                digest: None,
                labels: BTreeMap::from([
                    (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
                    (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
                ]),
                command: Vec::new(),
            },
        );
        let computers = fixture.open().await;
        let created = computers
            .create(CreateRequest {
                name: WORK.to_owned(),
                image: DESKTOP_IMAGE.to_owned(),
                created_by: USER_CREATOR.to_owned(),
                ..CreateRequest::default()
            })
            .await
            .unwrap();
        let id = created.record.id;
        let disk_password = secret::password_path(&fixture.secrets(), id).unwrap();
        assert!(disk_password.exists());
        computers
            .write_file(WORK, HOME_FILE, FIRST, Some(&id))
            .await
            .unwrap();
        let source = computers.get(WORK).await.unwrap();

        let copy = computers
            .clone_computer(request(&source, true))
            .await
            .unwrap();

        assert_eq!(copy.settings.home_gib, None);
        assert!(copy.settings.volatile_desktop);
        assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
        assert!(
            computers
                .boot_secret(copy.record.id, copy.lifecycle.boot)
                .unwrap()
                .exists()
        );
        let published: Vec<u16> = fixture
            .backend
            .ports_of(COPY)
            .iter()
            .map(|port| port.host)
            .collect();
        assert_eq!(published, Vec::from_iter(copy.record.desktop_port));
        assert_ne!(copy.record.desktop_port, source.record.desktop_port);
        assert!(!disk_password.exists());
        let released = computers.get(WORK).await.unwrap();
        assert!(released.settings.volatile_desktop);
        assert!(released.lifecycle.pending.is_none());
        computers.remove(WORK, true, Some(&id)).await.unwrap();
        assert_eq!(read(&computers, COPY, HOME_FILE).await, FIRST);
    }

    enum Recovery {
        Retry,
        Discard,
        Reconcile,
    }

    #[test_case(Recovery::Retry; "retry")]
    #[test_case(Recovery::Discard; "discard")]
    #[test_case(Recovery::Reconcile; "reconcile")]
    #[tokio::test]
    async fn recovery_leaves_a_completed_copy_and_its_next_operation_alone(recovery: Recovery) {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let source = linked(&computers).await;
        fixture.backend.fill_disk_on_copy();
        assert!(
            computers
                .clone_computer(request(&source, true))
                .await
                .is_err()
        );
        let pending = computers.get(LINKED).await.unwrap();
        let plan = ClonePlan::of(&pending.lifecycle).unwrap();
        computers
            .insert_clone(&pending.record, &plan)
            .await
            .unwrap();
        computers
            .build(&pending.record, &pending.lifecycle, &plan)
            .await
            .unwrap();
        let copy = computers.get(COPY).await.unwrap();
        let lock = computers
            .operation_lock(copy.record.id, COPY)
            .await
            .unwrap()
            .unwrap();
        let stopping = computers
            .begin_operation(&copy.lifecycle, Intent::Stop, None)
            .await
            .unwrap();
        let reopened = fixture.open().await;
        let id = pending.record.id;
        let revision = pending.lifecycle.revision;
        assert!(
            !reopened
                .reconcile_private(&pending, now_millis())
                .await
                .unwrap()
        );
        assert!(matches!(
            reopened.retry_clone(id, revision).await,
            Err(RegistryError::Busy(_))
        ));
        assert!(matches!(
            reopened.discard_clone(id, revision).await,
            Err(RegistryError::Busy(_))
        ));
        drop(lock);

        match recovery {
            Recovery::Retry => assert_eq!(
                reopened.retry_clone(id, revision).await.unwrap().record.id,
                copy.record.id
            ),
            Recovery::Discard => reopened.discard_clone(id, revision).await.unwrap(),
            Recovery::Reconcile => assert!(
                reopened
                    .reconcile_private(&pending, now_millis())
                    .await
                    .unwrap()
            ),
        }

        assert!(reopened.lifecycle(id).await.unwrap().pending.is_none());
        assert_eq!(
            reopened.lifecycle(copy.record.id).await.unwrap().lease(),
            Some(stopping.clone())
        );
        computers.finish_operation(stopping, true).await.unwrap();
        assert_eq!(read(&reopened, COPY, HOME_FILE).await, FIRST);
        assert_eq!(read(&reopened, COPY, ROOT_FILE).await, SECOND);
    }

    #[test_case(true; "from_the_copy")]
    #[test_case(false; "from_the_source")]
    #[tokio::test]
    async fn a_copy_its_process_left_unfinished_is_undone(from_copy: bool) {
        let fixture = Fixture::new();
        let computers = fixture.open().await;
        let created = computers
            .create(CreateRequest {
                name: WORK.to_owned(),
                image: IMAGE.to_owned(),
                created_by: USER_CREATOR.to_owned(),
                ..CreateRequest::default()
            })
            .await
            .unwrap();
        computers
            .stop(WORK, Some(&created.record.id))
            .await
            .unwrap();
        let source = computers.get(WORK).await.unwrap();
        let plan = ClonePlan {
            record: computers
                .clone_record(&source.record, ComputerKind::Independent, COPY, None)
                .unwrap(),
            from: CloneFrom::Root {
                group: GROUP.to_owned(),
            },
            space: None,
        };
        computers
            .begin_operation(
                &source.lifecycle,
                Intent::Clone,
                Some(plan.encode().unwrap()),
            )
            .await
            .unwrap();
        computers.insert_clone(&source.record, &plan).await.unwrap();
        fixture.backend.capture(WORK, GROUP).await.unwrap();
        let reopened = fixture.open().await;

        let undone = if from_copy {
            let copy = reopened.get(COPY).await.unwrap();
            reopened
                .reconcile_clone_target(&copy.record, &copy.lifecycle, now_millis())
                .await
        } else {
            let pending = reopened.get(WORK).await.unwrap();
            reopened
                .reconcile_clone(&pending.record, &pending.lifecycle, now_millis())
                .await
        };

        assert!(undone.unwrap());
        assert!(unknown(reopened.get(COPY).await));
        assert!(
            reopened
                .get(WORK)
                .await
                .unwrap()
                .lifecycle
                .pending
                .is_none()
        );
        assert_eq!(
            fixture.backend.recover_capture(WORK, GROUP).await.unwrap(),
            None
        );
    }
}
