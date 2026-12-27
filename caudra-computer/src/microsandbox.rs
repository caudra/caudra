//! Computers as microsandbox VMs, kept in Caudra's private home through an explicit context, so
//! neither `MSB_HOME` nor the user's own `~/.microsandbox` settings take part.

mod homes;
mod initial_home;
mod loads;
pub mod node;
mod policy;
mod templates;

use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::ARCH;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use async_trait::async_trait;
use bytes::Bytes;
use caudra_storage::id::ComputerId;
use microsandbox::jobs::{JobEvent, JobReplay};
use microsandbox::logs::LogOptions;
use microsandbox::protocol::exec::{ExecFailed, ExecFailureKind};
use microsandbox::sandbox::{
    ExecOptionsBuilder, FsEntryKind, FsMetadata, FsOpenOptions, MAX_SANDBOX_LIST_LIMIT,
    ModificationDisposition, OciRootfsSource, PlannedChange, PortProtocol, PublishedPortKey,
    RootDisk, RootfsSource, SandboxConfig, SandboxModificationBuilder, SandboxModificationPlan,
    SandboxStatus,
};
use microsandbox::{
    Context, CreationProgress, ExecEvent as SdkExecEvent, ExecHandle, Image, JobAttachment,
    JobError, LocalContext, MicrosandboxError, Sandbox, Sandboxes,
};
use microsandbox_image::{
    GlobalCache, ImageError, ImageLoadOptions, PullProgress, Reference, load_archive_with,
    progress_channel,
};
use oci_client::errors::{OciDistributionError, OciErrorCode};
use rustix::fs::statvfs;
use serde::Deserialize;
use thiserror::Error;
use tokio::task::{JoinHandle, spawn_blocking};

use self::homes::Homes;
use self::node::{BuildPin, GuestTarget, NodeDevices, NodeLaunch, NodeProcess, matching_builds};
pub(crate) use self::policy::host_addresses;
use crate::backend::{
    BackendError, Cancel, Capture, ComputerBackend, ComputerInfo, ComputerState, CreateSpec,
    Digests, ExecEvent, ExecRun, ExecSpec, FileRead, FileSlice, FreshSpec, ImageInfo, JobSummary,
    LogTail, ProcessSpec, PtyAttachment, PtyEvent, PtyJob, PtySize, PtySpec, PublishedPort, Resize,
    ResizeEffect, ResizePlan, Size, SizeField, Usage, disk_id, guest_cpus,
};
use crate::catalog::oci_arch;
use crate::firewall::Policy;
use crate::machine;
use crate::progress::{Layers, Meter, Moved, Phase, Progress, Report};
use crate::runtime::home::{self, HomeError};
use crate::runtime::kernel::{self, KernelError, KernelOffer, KernelStatus};
#[cfg(target_os = "linux")]
use crate::runtime::kvm;

pub const BACKEND_KIND: &str = "microsandbox";
/// Never created: naming it keeps `~/.microsandbox/config.json` and `MSB_CONFIG_PATH` out.
const CONFIG_FILE: &str = "config.json";
const CAPACITY_LOCK_FILE: &str = "caudra-capacity.lock";
const MIB_PER_GIB: u32 = 1024;
const STAT_BLOCK_BYTES: u64 = 512;
/// Where the SDK publishes a port unless told otherwise.
const PUBLISHED_HOST: &str = "127.0.0.1";
/// Files Caudra hands a guest hold secrets, readable by root alone.
const GUEST_FILE_MODE: u32 = 0o600;
const EMPTY_TERMINAL: &str = "a terminal needs at least one row and one column";
/// The most log entries one read holds in memory, whatever its byte budget.
const MAX_LOG_ENTRIES: usize = 4096;
/// How the host's OS words a port another process holds, for an SDK error that carries neither
/// an `errno` nor an `io::Error`.
const ADDRESS_IN_USE: &str = "Address already in use";
/// How microsandbox words a directory above its storage that it refuses, and what comes before
/// the directory's path.
const PATH_SUBSTITUTION: &str = " permits path substitution";
const ANCESTOR: &str = "ancestor ";
const GROUP_OR_WORLD_WRITE: u32 = 0o022;
const PERMISSION_BITS: u32 = 0o7777;
/// The sticky bit with world write: a directory every account shares, as `/tmp` is.
const SHARED_DIRECTORY: u32 = 0o1002;
const TOO_MANY_REQUESTS: u16 = 429;
/// The most characters of the registry's own words a refusal carries.
const MAX_REGISTRY_DETAIL_CHARS: usize = 200;
const NOT_AUTHORIZED: &str = "not authorized";
/// The root disk microsandbox gives a sandbox whose config names no size.
const DEFAULT_ROOT_DISK_MIB: u32 = 4 * MIB_PER_GIB;
/// The fields of microsandbox's modification plans that Caudra changes.
const CPUS_FIELD: &str = "cpus";
const MEMORY_FIELD: &str = "memory";
const ROOT_DISK_FIELD: &str = "root_disk_size";
const TRANSITIONING: &str = "it is starting or stopping; try again once it settles";

#[derive(Debug, Error)]
pub enum OpenError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error("computers need their guest kernel, which is not installed yet")]
    KernelMissing(KernelOffer),
    #[error("cannot open the computers directory {}: {source}", home.display())]
    Context {
        home: PathBuf,
        #[source]
        source: MicrosandboxError,
    },
    #[error(transparent)]
    Exposed(#[from] ExposedDirectory),
}

/// A directory above the computers' storage that other accounts may write in, so one of them
/// could swap what lies below it.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "computers refuse to keep files below {path}, whose mode {mode:04o} lets other accounts write in it. {}",
    fix(.path, *.mode)
)]
pub struct ExposedDirectory {
    pub path: String,
    pub mode: u32,
}

/// How to protect the computers' files below `path`: a shared directory such as `/tmp`, sticky
/// and open to everyone by design, stays so, and Caudra's data directory moves out of it.
fn fix(path: &str, mode: u32) -> String {
    match mode & SHARED_DIRECTORY == SHARED_DIRECTORY {
        true => format!(
            "{path} is meant for every account to share, so point XDG_DATA_HOME at a directory only you can write"
        ),
        false => format!("Remove group and world write, for example with `chmod g-w,o-w {path}`"),
    }
}

impl ExposedDirectory {
    /// The directory microsandbox's refusal `message` names, when its mode now lets the group or
    /// others write in it.
    fn named_in(message: &str) -> Option<Self> {
        let before = &message[..message.find(PATH_SUBSTITUTION)?];
        let path = before[before.rfind(ANCESTOR)? + ANCESTOR.len()..].trim_matches('`');
        let mode = fs::symlink_metadata(path).ok()?.mode() & PERMISSION_BITS;
        (mode & GROUP_OR_WORLD_WRITE != 0).then(|| Self {
            path: path.to_owned(),
            mode,
        })
    }
}

pub struct MicrosandboxBackend {
    context: LocalContext,
    sandboxes: Sandboxes,
    capacity_lock: PathBuf,
    homes: Homes,
}

impl MicrosandboxBackend {
    /// Opens the backend in `<data dir>/msb`.
    pub fn open() -> Result<Self, OpenError> {
        Self::open_in(home::resolve()?)
    }

    /// Opens the backend in `home`, refusing a home too long for its sockets and one without a
    /// kernel. [`OpenError::KernelMissing`] carries the download to offer the user.
    pub fn open_in(home: PathBuf) -> Result<Self, OpenError> {
        let home = home::check_length(home)?;
        if let KernelStatus::Missing(offer) = kernel::status(&home)? {
            return Err(OpenError::KernelMissing(offer));
        }
        let capacity_lock = home.join(CAPACITY_LOCK_FILE);
        let homes = Homes::new(&home);
        let context = LocalContext::builder()
            .home(&home)
            .config_path(home.join(CONFIG_FILE))
            .build()
            .map_err(
                |source| match ExposedDirectory::named_in(&source.to_string()) {
                    Some(exposed) => OpenError::Exposed(exposed),
                    None => OpenError::Context { home, source },
                },
            )?;
        let sandboxes = context.sandboxes();
        Ok(Self {
            context,
            sandboxes,
            capacity_lock,
            homes,
        })
    }

    async fn sandbox(&self, name: &str) -> Result<Sandbox, BackendError> {
        self.sandboxes.get(name).await.map_err(backend_error)
    }

    /// The SDK starts a stopped sandbox for a command, owned by this process; only a running
    /// one may take commands.
    async fn running(&self, name: &str) -> Result<Sandbox, BackendError> {
        let sandbox = self.sandbox(name).await?;
        if !state(sandbox.status().await.map_err(backend_error)?).is_up() {
            return Err(BackendError::NotRunning(name.to_owned()));
        }
        Ok(sandbox)
    }

    /// The config the next start of computer `name` uses, and the one it booted with while it
    /// runs.
    async fn configs(
        &self,
        name: &str,
    ) -> Result<(SandboxConfig, Option<SandboxConfig>), BackendError> {
        let record = self
            .sandboxes
            .get_for_control(name)
            .await
            .map_err(backend_error)?;
        let saved = record.config().map_err(backend_error)?;
        let active = record.active_config().map_err(backend_error)?;
        Ok((saved, active))
    }

    async fn info_of(&self, sandbox: &Sandbox) -> Result<ComputerInfo, BackendError> {
        let info = sandbox.info().await.map_err(backend_error)?;
        let state = state(info.status);
        let running = match state.is_up() {
            true => self.running_size(&info.name).await,
            false => None,
        };
        Ok(ComputerInfo {
            name: info.name,
            state,
            running,
        })
    }

    async fn running_size(&self, name: &str) -> Option<Size> {
        match self.configs(name).await {
            Ok((_, active)) => active.as_ref().map(size_of),
            Err(error) => {
                tracing::debug!(computer = %name, %error, "could not read the size the computer runs with");
                None
            }
        }
    }

    async fn modification(
        &self,
        name: &str,
        resize: &Resize,
    ) -> Result<SandboxModificationBuilder, BackendError> {
        let mut builder = self.sandbox(name).await?.modify();
        if let Some(cpus) = resize.cpus {
            builder = builder.cpus(guest_cpus(cpus)?);
        }
        if let Some(memory_mib) = resize.memory_mib {
            builder = builder.memory(memory_mib);
        }
        if let Some(disk_gib) = resize.disk_gib {
            builder = builder.root_disk_size(disk_gib.saturating_mul(MIB_PER_GIB));
        }
        Ok(builder)
    }
}

/// The bytes the regular files under `path` take on disk, following no links.
fn allocated(path: &Path) -> io::Result<u64> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    if metadata.is_file() {
        return Ok(metadata.blocks().saturating_mul(STAT_BLOCK_BYTES));
    }
    if !metadata.is_dir() {
        return Ok(0);
    }
    fs::read_dir(path)?.try_fold(0u64, |sum, entry| {
        Ok(sum.saturating_add(allocated(&entry?.path())?))
    })
}

/// The most CPUs and memory a computer of `cpus` and `memory_mib` may grow to while it runs:
/// what this machine has, never less than the computer's own. The room costs the VM little
/// until the guest takes it.
fn headroom(cpus: u8, memory_mib: u32) -> (u8, u32) {
    match machine::machine() {
        Some(machine) => (
            u8::try_from(machine.cpus).unwrap_or(u8::MAX).max(cpus),
            machine.memory_mib.max(memory_mib),
        ),
        None => (cpus, memory_mib),
    }
}

fn size_of(config: &SandboxConfig) -> Size {
    let resources = &config.spec.resources;
    let disk_mib = match &config.spec.image {
        RootfsSource::Oci(OciRootfsSource {
            root_disk: Some(RootDisk::Managed { size_mib } | RootDisk::Flat { size_mib, .. }),
            ..
        }) => size_mib.unwrap_or(DEFAULT_ROOT_DISK_MIB),
        _ => DEFAULT_ROOT_DISK_MIB,
    };
    Size {
        cpus: u32::from(resources.cpus),
        memory_mib: resources.memory_mib,
        disk_gib: disk_mib / MIB_PER_GIB,
    }
}

/// The fields Caudra changes in `plan`, and when each takes effect.
fn resize_plan(plan: &SandboxModificationPlan) -> ResizePlan {
    let mut conflicts: Vec<String> = plan
        .conflicts
        .iter()
        .map(|conflict| conflict.message.clone())
        .collect();
    let mut effects = Vec::new();
    for change in &plan.changes {
        let PlannedChange::Config(change) = change else {
            continue;
        };
        let field = match change.field.as_str() {
            CPUS_FIELD => SizeField::Cpus,
            MEMORY_FIELD => SizeField::MemoryMib,
            ROOT_DISK_FIELD => SizeField::DiskGib,
            _ => continue,
        };
        let effect = match change.disposition {
            ModificationDisposition::Live => ResizeEffect::Now,
            ModificationDisposition::RequiresRestart => ResizeEffect::AfterRestart,
            ModificationDisposition::NextStart => ResizeEffect::NextStart,
            ModificationDisposition::Unsupported => {
                conflicts.push(TRANSITIONING.to_owned());
                continue;
            }
        };
        effects.push((field, effect));
    }
    conflicts.dedup();
    ResizePlan { effects, conflicts }
}

#[async_trait]
impl ComputerBackend for MicrosandboxBackend {
    fn kind(&self) -> &'static str {
        BACKEND_KIND
    }

    fn supports_templates(&self) -> bool {
        cfg!(feature = "net")
    }

    async fn capture(&self, name: &str, group: &str) -> Result<Capture, BackendError> {
        self.capture_stopped(name, group).await
    }

    async fn recover_capture(
        &self,
        name: &str,
        group: &str,
    ) -> Result<Option<Capture>, BackendError> {
        self.recover_stopped(name, group).await
    }

    async fn validate_capture(&self, capture: &Capture) -> Result<(), BackendError> {
        self.checked_capture(capture).await.map(drop)
    }

    async fn remove_capture(&self, capture: &Capture) -> Result<(), BackendError> {
        self.delete_capture(capture).await
    }

    fn transfer_root(&self) -> Result<PathBuf, BackendError> {
        Ok(self.capacity_lock.with_file_name("caudra-transfers"))
    }

    fn free_bytes(&self) -> Result<u64, BackendError> {
        let space = statvfs(self.capacity_lock.with_file_name("."))
            .map_err(|error| BackendError::Runtime(error.to_string()))?;
        Ok(space.f_bavail.saturating_mul(space.f_frsize))
    }

    async fn digests(&self) -> Result<Digests, BackendError> {
        self.local_digests().await
    }

    async fn save_capture(
        &self,
        capture: &Capture,
        path: &Path,
        images: &[String],
    ) -> Result<(), BackendError> {
        self.archive(capture, path, images).await
    }

    async fn load_capture(
        &self,
        capture: &Capture,
        path: &Path,
        limit: u64,
    ) -> Result<(), BackendError> {
        self.unarchive(capture, path, limit).await
    }

    async fn discard_staged_capture(&self, group: &str) -> Result<(), BackendError> {
        self.discard_group(group).await
    }

    async fn usage(&self, disk: Usage<'_>) -> Result<u64, BackendError> {
        let path = match disk {
            Usage::Computer(name) => {
                disk_id(name)?;
                self.context.sandboxes_dir().join(name)
            }
            Usage::Home(id) => self.homes.existing(id)?,
            Usage::Capture(capture) => {
                disk_id(&capture.group)?;
                self.context.snapshots_dir().join(&capture.group)
            }
        };
        spawn_blocking(move || allocated(&path))
            .await
            .map_err(|error| BackendError::Runtime(error.to_string()))?
            .map_err(|error| BackendError::Runtime(format!("cannot measure a disk: {error}")))
    }

    async fn save_home(&self, id: &str, path: &Path) -> Result<(), BackendError> {
        self.homes.export(id, path.to_owned()).await
    }

    async fn load_home(&self, id: &str, path: &Path, limit: u64) -> Result<(), BackendError> {
        self.homes.receive(path.to_owned(), id, limit).await
    }

    async fn create_home(&self, id: &str, disk_gib: u32) -> Result<(), BackendError> {
        self.homes.create(id, disk_gib).await
    }

    async fn copy_home(&self, source: &str, target: &str) -> Result<(), BackendError> {
        self.homes.copy(source, target).await
    }

    async fn verify_home(&self, name: &str, home: &str) -> Result<(), BackendError> {
        self.verify_attachment(name, home, None).await
    }

    async fn verify_boot_home(&self, name: &str, id: ComputerId) -> Result<(), BackendError> {
        self.verify_attachment(name, &id.to_string(), Some(id))
            .await
    }

    async fn prepare_node_disks(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        enabled: bool,
    ) -> Result<(), BackendError> {
        NodeDevices::configure_stopped(
            &self.sandboxes,
            &self.context.config().home(),
            name,
            id,
            private_home,
            enabled,
        )
        .await
    }

    async fn remove_node_disks(&self, id: ComputerId) -> Result<(), BackendError> {
        NodeDevices::remove_after_stop(&self.context.config().home(), id).await
    }

    async fn verify_node_disks(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
    ) -> Result<(), BackendError> {
        self.check_node_devices(name, id, private_home).await
    }

    async fn start_node(
        &self,
        name: &str,
        launch: NodeLaunch,
    ) -> Result<NodeProcess, BackendError> {
        self.launch_node(name, launch).await
    }

    async fn node_builds(&self) -> Result<Vec<[u8; 32]>, BackendError> {
        let home = self.context.config().home();
        match spawn_blocking(move || matching_builds(&home)).await {
            Ok(Ok(builds)) => Ok(builds),
            Ok(Err(error)) => Err(BackendError::Invalid(error.to_string())),
            Err(error) => Err(BackendError::Invalid(error.to_string())),
        }
    }

    async fn reconcile_local_node(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        user: &str,
        digest: [u8; 32],
    ) -> Result<(), BackendError> {
        let pin = GuestTarget::native()
            .and_then(|target| BuildPin::for_local_hub(target, digest))
            .map_err(|error| BackendError::Invalid(error.to_string()))?;
        self.install_cached_node(name, id, private_home, user, pin)
            .await
            .map(drop)
    }

    async fn remove_home(&self, id: &str) -> Result<(), BackendError> {
        self.homes.remove(id)
    }

    async fn launch(&self, spec: &FreshSpec) -> Result<ComputerInfo, BackendError> {
        self.launch_fresh(spec).await
    }

    async fn initial_home(
        &self,
        name: &str,
        user: &str,
        request: Vec<u8>,
    ) -> Result<Bytes, BackendError> {
        self.run_home_helper(name, user, request).await
    }

    fn supports_firewall(&self) -> bool {
        cfg!(feature = "net")
    }

    async fn replace_policy(
        &self,
        name: &str,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        self.apply_policy(name, policy, desktop).await
    }

    async fn verify_policy(
        &self,
        name: &str,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        self.check_policy(name, policy, desktop).await
    }

    fn capacity_lock(&self) -> Option<&Path> {
        Some(&self.capacity_lock)
    }

    async fn create(
        &self,
        spec: &CreateSpec,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<ComputerInfo, BackendError> {
        check_virtualization()?;
        let (max_cpus, max_memory_mib) = headroom(spec.cpus, spec.memory_mib);
        let mut builder = self
            .sandboxes
            .builder(&spec.name)
            .image(spec.image.as_str())
            .root_disk(spec.disk_gib.saturating_mul(MIB_PER_GIB))
            .cpus(spec.cpus)
            .max_cpus(max_cpus)
            .memory(spec.memory_mib)
            .max_memory(max_memory_mib);
        builder = match &spec.firewall {
            None => builder.disable_network(),
            Some(firewall) => {
                let policy = policy::compile_policy(firewall, spec.ports.first())?;
                policy::with_policy(builder, policy)
            }
        };
        for port in &spec.ports {
            builder = builder.port(port.host, port.guest);
        }
        for (key, value) in &spec.env {
            builder = builder.env(key, value);
        }
        if !spec.files.is_empty() {
            builder = builder.patch(|patches| {
                spec.files.iter().fold(patches, |patches, file| {
                    patches.copy_file(&file.host, &file.guest, Some(GUEST_FILE_MODE), true)
                })
            });
        }
        let pull_error = |error| pull_error(error, &spec.image);
        let (mut events, creating) = builder
            .create_detached_with_progress()
            .map_err(pull_error)?;
        let mut creating = AbortOnDrop(creating);
        let (mut tally, mut meter) = (Tally::default(), Meter::default());
        report(Progress::of(Phase::Preparing));
        let told = async {
            while let Some(event) = events.recv().await {
                let moved = match event {
                    CreationProgress::Pull(event) => tally.add(&event),
                    CreationProgress::Startup(startup) => Some(Moved {
                        phase: Phase::Starting,
                        done: startup.completed_bytes,
                        fresh: startup.completed_bytes,
                        total: startup.total_bytes,
                        layers: None,
                    }),
                };
                if let Some(moved) = moved {
                    report(meter.measure(moved, Instant::now()));
                }
            }
        };
        let done = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            done = async { told.await; (&mut creating.0).await } => Some(done),
        };
        let Some(done) = done else {
            creating.0.abort();
            let _ = (&mut creating.0).await;
            return Err(BackendError::Cancelled(spec.name.clone()));
        };
        let sandbox = done
            .map_err(|error| BackendError::Runtime(error.to_string()))?
            .map_err(pull_error)?;
        self.info_of(&sandbox).await
    }

    async fn start(&self, name: &str) -> Result<(), BackendError> {
        check_virtualization()?;
        self.sandboxes
            .start_detached(name)
            .await
            .map(drop)
            .map_err(backend_error)
    }

    async fn stop(&self, name: &str) -> Result<(), BackendError> {
        let sandbox = self.sandbox(name).await?;
        if !state(sandbox.status().await.map_err(backend_error)?).is_up() {
            return Ok(());
        }
        sandbox.stop().await.map_err(backend_error)
    }

    async fn move_port(
        &self,
        name: &str,
        port: PublishedPort,
        to: u16,
    ) -> Result<(), BackendError> {
        let published = PublishedPortKey {
            host_bind: PUBLISHED_HOST.to_owned(),
            host_port: port.host,
            protocol: PortProtocol::Tcp,
        };
        self.sandbox(name)
            .await?
            .modify()
            .remove_port(published)
            .port(to, port.guest)
            .next_start()
            .apply()
            .await
            .map(drop)
            .map_err(backend_error)
    }

    async fn size(&self, name: &str) -> Result<Size, BackendError> {
        let (saved, _) = self.configs(name).await?;
        Ok(size_of(&saved))
    }

    async fn plan_resize(&self, name: &str, resize: &Resize) -> Result<ResizePlan, BackendError> {
        let plan = self
            .modification(name, resize)
            .await?
            .dry_run()
            .await
            .map_err(backend_error)?;
        Ok(resize_plan(&plan))
    }

    async fn resize_live(&self, name: &str, resize: &Resize) -> Result<(), BackendError> {
        self.modification(name, resize)
            .await?
            .apply()
            .await
            .map(drop)
            .map_err(backend_error)
    }

    /// Also gives the computer room to grow while it runs from its next boot on, when it has
    /// less than [`headroom`].
    async fn save_size(&self, name: &str, resize: &Resize) -> Result<(), BackendError> {
        let mut builder = self.modification(name, resize).await?;
        let (saved, _) = self.configs(name).await?;
        let resources = &saved.spec.resources;
        let cpus = resize.cpus.map_or(Ok(resources.cpus), guest_cpus)?;
        let memory_mib = resize.memory_mib.unwrap_or(resources.memory_mib);
        let (max_cpus, max_memory_mib) = headroom(cpus, memory_mib);
        if max_cpus > resources.max_cpus {
            builder = builder.max_cpus(max_cpus);
        }
        if max_memory_mib > resources.max_memory_mib {
            builder = builder.max_memory(max_memory_mib);
        }
        builder
            .next_start()
            .apply()
            .await
            .map(drop)
            .map_err(backend_error)
    }

    async fn remove(&self, name: &str) -> Result<(), BackendError> {
        self.sandboxes.remove(name).await.map_err(backend_error)
    }

    async fn info(&self, name: &str) -> Result<ComputerInfo, BackendError> {
        self.info_of(&self.sandbox(name).await?).await
    }

    async fn list(&self) -> Result<Vec<ComputerInfo>, BackendError> {
        let mut computers = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .sandboxes
                .list_with(|list| {
                    let list = list.limit(MAX_SANDBOX_LIST_LIMIT);
                    match cursor.take() {
                        Some(cursor) => list.cursor(cursor),
                        None => list,
                    }
                })
                .await
                .map_err(backend_error)?;
            for sandbox in &page.sandboxes {
                computers.push(self.info_of(sandbox).await?);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(computers),
            }
        }
    }

    async fn exec(&self, name: &str, spec: &ExecSpec) -> Result<Box<dyn ExecRun>, BackendError> {
        let sandbox = self.running(name).await?;
        let (program, args) = spec.command.program_and_args()?;
        let handle = sandbox
            .exec_stream_with(program, |options| {
                let options = process_options(options.args(args), &spec.process);
                match spec.timeout {
                    Some(timeout) => options.timeout(timeout),
                    None => options,
                }
            })
            .await
            .map_err(backend_error)?;
        Ok(Box::new(MicrosandboxRun {
            handle,
            exited: false,
        }))
    }

    async fn start_pty(&self, name: &str, spec: &PtySpec) -> Result<PtyJob, BackendError> {
        if spec.size.rows == 0 || spec.size.cols == 0 {
            return Err(BackendError::Invalid(EMPTY_TERMINAL.to_owned()));
        }
        let sandbox = self.running(name).await?;
        let (program, args) = spec.command.program_and_args()?;
        let job = sandbox
            .exec_detached_with(program, |options| {
                process_options(options.args(args), &spec.process).tty(true)
            })
            .await
            .map_err(job_error)?;
        let attachment = MicrosandboxAttachment(job.attach().await.map_err(job_error)?);
        attachment.resize(&spec.size).await?;
        Ok(PtyJob {
            id: job.id().to_string(),
            attachment: Box::new(attachment),
        })
    }

    async fn attach_pty(
        &self,
        name: &str,
        job: &str,
        replay_bytes: usize,
    ) -> Result<Box<dyn PtyAttachment>, BackendError> {
        let job = self
            .running(name)
            .await?
            .get_job(job)
            .await
            .map_err(job_error)?;
        let replay = match replay_bytes {
            0 => JobReplay::None,
            max_bytes => JobReplay::Recent { max_bytes },
        };
        let attachment = job
            .attach_with(|options| options.replay(replay))
            .await
            .map_err(job_error)?;
        Ok(Box::new(MicrosandboxAttachment(attachment)))
    }

    async fn jobs(&self, name: &str) -> Result<Vec<JobSummary>, BackendError> {
        let page = self
            .sandbox(name)
            .await?
            .list_jobs()
            .await
            .map_err(job_error)?;
        Ok(page
            .items
            .into_iter()
            .map(|job| JobSummary {
                id: job.id.to_string(),
                running: job.state.is_active(),
                command: job.command,
                tty: job.tty,
            })
            .collect())
    }

    /// Reads `length` bytes at `offset` through one open handle, checking the path and then the
    /// opened object are a regular file, so a page costs its own length whatever the file's size.
    async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
        user: Option<&str>,
    ) -> Result<FileSlice, BackendError> {
        let sandbox = self.running(name).await?;
        let fs = sandbox.fs();
        regular_file(path, &fs.stat(path).await.map_err(backend_error)?)?;
        let options = FsOpenOptions {
            read: true,
            user: user.map(str::to_owned),
            ..FsOpenOptions::default()
        };
        let handle = fs.open_file(path, options).await.map_err(backend_error)?;
        let read_handle = async {
            let metadata = fs.stat_handle(&handle).await.map_err(backend_error)?;
            regular_file(path, &metadata)?;
            read.check(path, metadata.size)?;
            let bytes = fs
                .read_handle(&handle, read.offset, Some(read.length as u64))
                .await
                .map_err(backend_error)?;
            Ok(FileSlice {
                bytes: bytes.slice(..bytes.len().min(read.length)),
                size: metadata.size,
            })
        }
        .await;
        let closed = fs.close_handle(handle).await.map_err(backend_error);
        let slice = read_handle?;
        closed?;
        Ok(slice)
    }

    async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
        user: Option<&str>,
    ) -> Result<(), BackendError> {
        let sandbox = self.running(name).await?;
        let fs = sandbox.fs();
        let options = FsOpenOptions {
            write: true,
            create: true,
            truncate: true,
            user: user.map(str::to_owned),
            ..FsOpenOptions::default()
        };
        let handle = fs.open_file(path, options).await.map_err(backend_error)?;
        let written = fs.write_handle(&handle, 0, contents).await;
        let closed = fs.close_handle(handle).await;
        written.and(closed).map_err(backend_error)
    }

    async fn copy_from_host(
        &self,
        name: &str,
        host: &Path,
        guest: &str,
    ) -> Result<(), BackendError> {
        let sandbox = self.running(name).await?;
        sandbox
            .fs()
            .copy_from_host(host, guest)
            .await
            .map_err(backend_error)
    }

    async fn copy_to_host(&self, name: &str, guest: &str, host: &Path) -> Result<(), BackendError> {
        let sandbox = self.running(name).await?;
        sandbox
            .fs()
            .copy_to_host(guest, host)
            .await
            .map_err(backend_error)
    }

    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo, BackendError> {
        let detail =
            match Image::inspect_local(&self.context, &stored_reference(reference)).await {
                Err(MicrosandboxError::ImageNotFound(_)) => {
                    Image::inspect_local(&self.context, reference).await
                }
                inspected => inspected,
            }
            .map_err(backend_error)?;
        check_platform(detail.handle.os(), detail.handle.architecture())?;
        let config = detail.config;
        let command = config
            .iter()
            .flat_map(|config| [&config.entrypoint, &config.cmd])
            .flatten()
            .flatten()
            .cloned()
            .collect();
        let labels = config
            .and_then(|config| config.labels)
            .and_then(|labels| match labels {
                serde_json::Value::Object(labels) => Some(labels),
                _ => None,
            })
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, value)| match value {
                serde_json::Value::String(value) => Some((key, value)),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        Ok(ImageInfo {
            digest: detail.handle.manifest_digest().map(str::to_owned),
            labels,
            command,
        })
    }

    /// What [`Image::load_local`] does, with its progress told.
    async fn load_image(
        &self,
        archive: &Path,
        tags: &[String],
        report: Report<'_>,
    ) -> Result<Vec<String>, BackendError> {
        let cache = GlobalCache::new(&self.context.cache_dir())
            .map_err(|error| backend_error(error.into()))?;
        let tmp = cache.tmp_dir().to_path_buf();
        spawn_blocking(move || loads::sweep_abandoned(&tmp))
            .await
            .map_err(|error| BackendError::Runtime(error.to_string()))?;
        let (mut events, sender) = progress_channel();
        let options = ImageLoadOptions {
            tags: tags.to_vec(),
            progress: Some(sender),
        };
        let local = &self.context;
        let loading = load_archive_with(&cache, archive, options, |image| async move {
            let platform: Platform = serde_json::from_str(&image.metadata.raw_config_json)
                .map_err(|error| ImageError::Io(io::Error::other(error)))?;
            check_platform(platform.os, platform.architecture)
                .map_err(|error| ImageError::Io(io::Error::other(error)))?;
            Image::persist(local, &image.reference, image.metadata)
                .await
                .map(drop)
                .map_err(|error| ImageError::Io(io::Error::other(error)))
        });
        let (mut tally, mut meter) = (Tally::default(), Meter::default());
        report(Progress::of(Phase::Reading));
        let telling = async {
            while let Some(event) = events.recv().await {
                if let Some(moved) = tally.add(&event) {
                    report(meter.measure(moved, Instant::now()));
                }
            }
        };
        let (loaded, ()) = tokio::join!(loading, telling);
        Ok(loaded
            .map_err(|error| backend_error(error.into()))?
            .into_iter()
            .map(|image| image.reference)
            .collect())
    }

    async fn logs(&self, name: &str, max_bytes: usize) -> Result<LogTail, BackendError> {
        let tail = max_bytes.min(MAX_LOG_ENTRIES);
        let options = LogOptions {
            tail: Some(tail),
            ..LogOptions::default()
        };
        let chunks: Vec<Bytes> = self
            .sandbox(name)
            .await?
            .logs(&options)
            .await
            .map_err(backend_error)?
            .into_iter()
            .map(|entry| entry.data)
            .collect();
        let older = chunks.len() >= tail;
        Ok(LogTail::of(&chunks, max_bytes, older))
    }
}

struct MicrosandboxRun {
    handle: ExecHandle,
    exited: bool,
}

#[async_trait]
impl ExecRun for MicrosandboxRun {
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError> {
        if self.exited {
            return Ok(None);
        }
        while let Some(event) = self.handle.recv().await {
            match event {
                SdkExecEvent::Stdout(chunk) => return Ok(Some(ExecEvent::Stdout(chunk))),
                SdkExecEvent::Stderr(chunk) => return Ok(Some(ExecEvent::Stderr(chunk))),
                SdkExecEvent::Exited { code } => {
                    self.exited = true;
                    self.handle.wait().await.map_err(backend_error)?;
                    return Ok(Some(ExecEvent::Exited(code)));
                }
                SdkExecEvent::Failed(failure) => {
                    return Err(BackendError::SpawnFailed(spawn_failure(&failure)));
                }
                SdkExecEvent::Started { .. } | SdkExecEvent::StdinError(_) => {}
            }
        }
        Err(BackendError::Runtime(
            "the command's output ended before it exited".to_owned(),
        ))
    }

    async fn kill(&mut self) -> Result<(), BackendError> {
        self.handle.kill().await.map_err(backend_error)
    }
}

struct MicrosandboxAttachment(JobAttachment);

#[async_trait]
impl PtyAttachment for MicrosandboxAttachment {
    async fn write(&self, input: &[u8]) -> Result<(), BackendError> {
        self.0.write_stdin(input).await.map_err(job_error)
    }

    async fn resize(&self, size: &PtySize) -> Result<(), BackendError> {
        self.0.resize(size.rows, size.cols).await.map_err(job_error)
    }

    async fn recv(&self) -> Result<Option<PtyEvent>, BackendError> {
        loop {
            match self.0.recv().await.map_err(job_error)? {
                Some(JobEvent::Output(entry)) => return Ok(Some(PtyEvent::Output(entry.data))),
                Some(JobEvent::Completed(info)) => {
                    return Ok(Some(PtyEvent::Exited(info.exit_code)));
                }
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    async fn detach(&self) -> Result<(), BackendError> {
        self.0.detach().await.map_err(job_error)
    }
}

fn process_options(options: ExecOptionsBuilder, process: &ProcessSpec) -> ExecOptionsBuilder {
    let mut options = options;
    if let Some(cwd) = &process.cwd {
        options = options.cwd(cwd);
    }
    if let Some(user) = &process.user {
        options = options.user(user);
    }
    for (key, value) in &process.env {
        options = options.env(key, value);
    }
    options
}

#[derive(Deserialize)]
struct Platform<'a> {
    os: Option<&'a str>,
    architecture: Option<&'a str>,
}

fn check_platform(os: Option<&str>, architecture: Option<&str>) -> Result<(), BackendError> {
    let native = oci_arch(ARCH);
    if os != Some("linux") || architecture != Some(native) {
        return Err(BackendError::Invalid(format!(
            "this machine needs a linux/{native} image"
        )));
    }
    Ok(())
}

fn state(status: SandboxStatus) -> ComputerState {
    match status {
        SandboxStatus::Starting => ComputerState::Starting,
        SandboxStatus::Running | SandboxStatus::Draining => ComputerState::Running,
        SandboxStatus::Paused => ComputerState::Paused,
        SandboxStatus::Created | SandboxStatus::Stopped => ComputerState::Stopped,
        SandboxStatus::Crashed => ComputerState::Crashed,
    }
}

/// The SDK records a pulled image under its normalized reference, `docker.io/library/ubuntu:24.04`
/// for `ubuntu:24.04`, and a loaded archive under the reference the archive names.
fn stored_reference(reference: &str) -> String {
    reference
        .parse::<Reference>()
        .map_or_else(|_| reference.to_owned(), |parsed| parsed.to_string())
}

fn regular_file(path: &str, metadata: &FsMetadata) -> Result<(), BackendError> {
    match metadata.kind {
        FsEntryKind::File => Ok(()),
        _ => Err(BackendError::NotAFile(path.to_owned())),
    }
}

/// A create that stops when the call waiting on it is dropped, as the SDK's own task does not.
/// Only a cancel waits for it to end.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What each layer of a pull or an archive load has moved so far.
#[derive(Default)]
struct Tally {
    layer_count: Option<usize>,
    download_total: Option<u64>,
    downloads: BTreeMap<usize, Layer>,
    unpacks: BTreeMap<usize, Layer>,
    unpacked: BTreeSet<usize>,
}

/// A layer's bytes when first seen, now, and in all.
struct Layer {
    first: u64,
    now: u64,
    total: Option<u64>,
}

impl Tally {
    /// Counts `event`, and answers what its phase moved when it says something new.
    fn add(&mut self, event: &PullProgress) -> Option<Moved> {
        match event {
            PullProgress::Resolving { .. } => Some(Moved::of(Phase::Preparing)),
            PullProgress::Resolved {
                layer_count,
                total_download_bytes,
                ..
            } => {
                self.layer_count = Some(*layer_count);
                self.download_total = *total_download_bytes;
                None
            }
            PullProgress::LayerDownloadProgress {
                layer_index,
                downloaded_bytes,
                total_bytes,
                ..
            } => {
                seen(
                    &mut self.downloads,
                    *layer_index,
                    *downloaded_bytes,
                    *total_bytes,
                );
                Some(self.downloading())
            }
            PullProgress::LayerDownloadComplete {
                layer_index,
                downloaded_bytes,
                ..
            } => {
                let total = Some(*downloaded_bytes);
                seen(&mut self.downloads, *layer_index, *downloaded_bytes, total);
                Some(self.downloading())
            }
            PullProgress::LayerMaterializeProgress {
                layer_index,
                bytes_read,
                total_bytes,
            } => {
                seen(
                    &mut self.unpacks,
                    *layer_index,
                    *bytes_read,
                    Some(*total_bytes),
                );
                Some(self.unpacking())
            }
            PullProgress::LayerMaterializeComplete { layer_index, .. } => {
                self.unpacked.insert(*layer_index);
                Some(self.unpacking())
            }
            PullProgress::LayerMaterializeStarted { .. }
            | PullProgress::LayerMaterializeWriting { .. }
            | PullProgress::StitchMergingTrees { .. }
            | PullProgress::StitchWritingFsmeta
            | PullProgress::StitchWritingVmdk
            | PullProgress::StitchComplete => Some(self.unpacking()),
            PullProgress::LayerDownloadVerifying { .. } | PullProgress::Complete { .. } => None,
        }
    }

    fn downloading(&self) -> Moved {
        let total = self
            .download_total
            .or_else(|| self.total_of(&self.downloads));
        moved(Phase::Downloading, &self.downloads, total)
    }

    fn unpacking(&self) -> Moved {
        Moved {
            layers: self.layer_count.map(|count| Layers {
                done: self.unpacked.len(),
                count,
            }),
            ..moved(
                Phase::Unpacking,
                &self.unpacks,
                self.total_of(&self.unpacks),
            )
        }
    }

    /// The sum of the layers' totals, once every layer told its own.
    fn total_of(&self, layers: &BTreeMap<usize, Layer>) -> Option<u64> {
        if self.layer_count != Some(layers.len()) {
            return None;
        }
        layers.values().map(|layer| layer.total).sum()
    }
}

fn seen(layers: &mut BTreeMap<usize, Layer>, index: usize, now: u64, total: Option<u64>) {
    let layer = layers.entry(index).or_insert(Layer {
        first: now,
        now,
        total,
    });
    layer.now = now.max(layer.now);
    layer.total = total.or(layer.total);
}

fn moved(phase: Phase, layers: &BTreeMap<usize, Layer>, total: Option<u64>) -> Moved {
    Moved {
        phase,
        done: layers.values().map(|layer| layer.now).sum(),
        fresh: layers.values().map(|layer| layer.now - layer.first).sum(),
        total,
        layers: None,
    }
}

/// [`backend_error`], naming `reference` when the registry refused it or is rate-limiting.
fn pull_error(error: MicrosandboxError, reference: &str) -> BackendError {
    let MicrosandboxError::Image(ImageError::Registry(registry)) = &error else {
        return backend_error(error);
    };
    let (busy, refused) = (rate_limited(registry), refused(registry));
    tracing::warn!(reference, busy, refused, error = %registry, "a pull failed at the registry");
    if busy {
        BackendError::RegistryBusy(reference.to_owned())
    } else if refused {
        BackendError::ImageRefused {
            reference: reference.to_owned(),
            detail: registry_detail(registry),
        }
    } else {
        backend_error(error)
    }
}

/// Whether the registry answered HTTP 429 or `TOOMANYREQUESTS`.
fn rate_limited(error: &OciDistributionError) -> bool {
    match error {
        OciDistributionError::ServerError { code, .. } => *code == TOO_MANY_REQUESTS,
        OciDistributionError::RequestError(error) => {
            error.status().map(|status| status.as_u16()) == Some(TOO_MANY_REQUESTS)
        }
        OciDistributionError::RegistryError { envelope, .. } => envelope
            .errors
            .iter()
            .any(|error| error.code == OciErrorCode::Toomanyrequests),
        _ => false,
    }
}

/// What the registry said, on one line of at most [`MAX_REGISTRY_DETAIL_CHARS`].
fn registry_detail(error: &OciDistributionError) -> String {
    let said = match error {
        OciDistributionError::RegistryError { envelope, .. } => envelope
            .errors
            .iter()
            .map(|error| {
                let code = serde_json::to_value(&error.code)
                    .ok()
                    .and_then(|code| code.as_str().map(str::to_owned))
                    .unwrap_or_default();
                match error.message.trim() {
                    "" => code,
                    message => format!("{code}: {message}"),
                }
            })
            .collect::<Vec<_>>()
            .join("; "),
        OciDistributionError::UnauthorizedError { .. } => NOT_AUTHORIZED.to_owned(),
        OciDistributionError::AuthenticationFailure(message)
        | OciDistributionError::ImageManifestNotFoundError(message) => message.clone(),
        other => other.to_string(),
    };
    let line = said.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_REGISTRY_DETAIL_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    }
}

/// Whether the registry said the image does not exist or this machine may not pull it.
fn refused(error: &OciDistributionError) -> bool {
    match error {
        OciDistributionError::UnauthorizedError { .. }
        | OciDistributionError::AuthenticationFailure(_)
        | OciDistributionError::ImageManifestNotFoundError(_) => true,
        OciDistributionError::RegistryError { envelope, .. } => {
            envelope.errors.iter().any(|error| {
                matches!(
                    error.code,
                    OciErrorCode::Unauthorized
                        | OciErrorCode::Denied
                        | OciErrorCode::NameUnknown
                        | OciErrorCode::ManifestUnknown
                        | OciErrorCode::NotFound
                )
            })
        }
        _ => false,
    }
}

/// Refuses a boot this machine cannot run, before anything is downloaded for it.
fn check_virtualization() -> Result<(), BackendError> {
    #[cfg(target_os = "linux")]
    kvm::check().map_err(BackendError::Kvm)?;
    Ok(())
}

fn backend_error(error: MicrosandboxError) -> BackendError {
    match error {
        MicrosandboxError::SandboxNotFound(name) => BackendError::NotFound(name),
        MicrosandboxError::SandboxAlreadyExists(name) => BackendError::AlreadyExists(name),
        MicrosandboxError::SandboxNotRunning(name) => BackendError::NotRunning(name),
        MicrosandboxError::SandboxStillRunning(name) => BackendError::StillRunning(name),
        MicrosandboxError::ImageNotFound(reference) => BackendError::ImageNotFound(reference),
        MicrosandboxError::ExecTimeout(limit) => BackendError::TimedOut(limit),
        MicrosandboxError::ExecFailed(failure) => {
            BackendError::SpawnFailed(spawn_failure(&failure))
        }
        MicrosandboxError::BootStart { err, .. } if err.errno == Some(libc::EADDRINUSE) => {
            BackendError::AddressInUse
        }
        MicrosandboxError::Io(error) if error.kind() == io::ErrorKind::AddrInUse => {
            BackendError::AddressInUse
        }
        other => {
            let text = other.to_string();
            if text.contains(ADDRESS_IN_USE) {
                return BackendError::AddressInUse;
            }
            match ExposedDirectory::named_in(&text) {
                Some(exposed) => BackendError::Runtime(exposed.to_string()),
                None => BackendError::Runtime(text),
            }
        }
    }
}

/// Why a command did not start, told by its kind and `errno` alone, since the message the guest's
/// agent wrote is the guest's own text.
fn spawn_failure(failure: &ExecFailed) -> String {
    let kind = match failure.kind {
        ExecFailureKind::NotFound => "the program was not found",
        ExecFailureKind::PermissionDenied => "permission to run it was denied",
        ExecFailureKind::NotExecutable => "the file cannot be run",
        ExecFailureKind::BadCwd => "its working directory is unusable",
        ExecFailureKind::BadArgs => "its arguments or environment are invalid",
        ExecFailureKind::ResourceLimit => "a resource limit stopped it",
        ExecFailureKind::UserSetupFailed => "its user could not be set up",
        ExecFailureKind::OutOfMemory => "the computer is out of memory",
        ExecFailureKind::PtySetupFailed => "its terminal could not be set up",
        ExecFailureKind::Other => "it failed to start",
    };
    match failure.errno {
        Some(errno) => format!("{kind} (errno {errno})"),
        None => kind.to_owned(),
    }
}

fn job_error(error: JobError) -> BackendError {
    match error {
        JobError::Sandbox(error) => backend_error(error),
        other => BackendError::Runtime(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use microsandbox::MicrosandboxError;
    use microsandbox::sandbox::{
        ChangeKind, ConfigPlannedChange, ModificationConflict, ModificationDisposition,
        ModificationPolicy, PlannedChange, SandboxModificationPlan,
    };
    use microsandbox_image::{ImageError, PullProgress};
    use oci_client::errors::{OciDistributionError, OciEnvelope, OciError, OciErrorCode};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CPUS_FIELD, ExposedDirectory, MAX_REGISTRY_DETAIL_CHARS, MEMORY_FIELD, NOT_AUTHORIZED,
        ROOT_DISK_FIELD, TOO_MANY_REQUESTS, TRANSITIONING, Tally, check_platform, pull_error,
        registry_detail, resize_plan, stored_reference,
    };
    use crate::backend::{BackendError, ResizeEffect, ResizePlan, SizeField};
    use crate::progress::{Layers, Moved, Phase};

    const LONG_REGISTRY_CHAR: &str = "é";
    const SHARED_MODE: u32 = 0o777;
    const PRIVATE_MODE: u32 = 0o755;
    const FIX: &str = "chmod g-w,o-w";
    const STICKY_SHARED_MODE: u32 = 0o1777;
    const MOVE: &str = "point XDG_DATA_HOME at";
    const REFERENCE: &str = "ghcr.io/caudra/computer-desktop-ubuntu:latest";
    const URL: &str = "https://ghcr.io/v2/caudra/computer-desktop-ubuntu/manifests/latest";
    const LAYER_DIGEST: &str = "sha256:00";
    const MIB: u64 = 1024 * 1024;
    const MAX_CPUS_FIELD: &str = "max_cpus";
    const SHRINK: &str = "root disk size 1 GiB is smaller than the current 4 GiB";

    fn download(layer_index: usize, downloaded_bytes: u64) -> PullProgress {
        PullProgress::LayerDownloadProgress {
            layer_index,
            digest: Arc::from(LAYER_DIGEST),
            downloaded_bytes,
            total_bytes: Some(4 * MIB),
        }
    }

    fn resolved(layer_count: usize, total_download_bytes: Option<u64>) -> PullProgress {
        PullProgress::Resolved {
            reference: Arc::from(REFERENCE),
            manifest_digest: Arc::from(LAYER_DIGEST),
            layer_count,
            total_download_bytes,
        }
    }

    fn unpack(layer_index: usize, bytes_read: u64) -> PullProgress {
        PullProgress::LayerMaterializeProgress {
            layer_index,
            bytes_read,
            total_bytes: 2 * MIB,
        }
    }

    fn unpacked(layer_index: usize) -> PullProgress {
        PullProgress::LayerMaterializeComplete {
            layer_index,
            diff_id: Arc::from(LAYER_DIGEST),
        }
    }

    fn tallied(events: &[PullProgress]) -> Option<Moved> {
        let mut tally = Tally::default();
        events.iter().fold(None, |_, event| tally.add(event))
    }

    #[test_case(
        &[resolved(2, Some(8 * MIB)), download(0, MIB), download(0, 3 * MIB)],
        Moved { phase: Phase::Downloading, done: 3 * MIB, fresh: 2 * MIB, total: Some(8 * MIB), layers: None };
        "a_layer_counts_only_what_it_moved_since_first_seen"
    )]
    #[test_case(
        &[
            resolved(2, Some(8 * MIB)),
            PullProgress::LayerDownloadComplete { layer_index: 1, digest: Arc::from(LAYER_DIGEST), downloaded_bytes: 4 * MIB },
            download(0, MIB),
        ],
        Moved { phase: Phase::Downloading, done: 5 * MIB, fresh: 0, total: Some(8 * MIB), layers: None };
        "a_cached_layer_counts_as_done_but_not_fresh"
    )]
    #[test_case(
        &[resolved(2, None), unpack(0, MIB), unpacked(0), unpack(1, MIB)],
        Moved { phase: Phase::Unpacking, done: 2 * MIB, fresh: 0, total: Some(4 * MIB), layers: Some(Layers { done: 1, count: 2 }) };
        "unpacking_totals_once_every_layer_told_its_own"
    )]
    #[test_case(
        &[unpack(0, MIB), unpack(0, 2 * MIB)],
        Moved { phase: Phase::Unpacking, done: 2 * MIB, fresh: MIB, total: None, layers: None };
        "an_archive_load_unpacks_without_a_total"
    )]
    fn a_tally_sums_the_layers_of_a_phase(events: &[PullProgress], expected: Moved) {
        assert_eq!(tallied(events), Some(expected));
    }

    fn envelope(code: OciErrorCode, message: &str) -> OciDistributionError {
        OciDistributionError::RegistryError {
            envelope: OciEnvelope {
                errors: vec![OciError {
                    code,
                    message: message.to_owned(),
                    detail: serde_json::Value::Null,
                }],
            },
            url: URL.to_owned(),
        }
    }

    #[test_case(OciDistributionError::UnauthorizedError { url: URL.to_owned() }, NOT_AUTHORIZED; "not_authorized")]
    #[test_case(OciDistributionError::ImageManifestNotFoundError(URL.to_owned()), URL; "no_manifest")]
    #[test_case(envelope(OciErrorCode::Denied, ""), "DENIED"; "access_denied")]
    #[test_case(envelope(OciErrorCode::NameUnknown, " repository\n name not known "), "NAME_UNKNOWN: repository name not known"; "unknown_name")]
    fn a_registry_refusal_names_the_image_and_what_the_registry_said(
        refusal: OciDistributionError,
        said: &str,
    ) {
        let error = MicrosandboxError::Image(ImageError::Registry(refusal));

        assert!(matches!(
            pull_error(error, REFERENCE),
            BackendError::ImageRefused { reference, detail } if reference == REFERENCE && detail == said
        ));
    }

    #[test_case(Some("linux"), Some("unsupported"); "foreign processor")]
    #[test_case(Some("linux"), None; "missing architecture")]
    #[test_case(None, None; "missing platform")]
    fn refuses_non_native_image_metadata(os: Option<&str>, architecture: Option<&str>) {
        assert!(matches!(
            check_platform(os, architecture),
            Err(BackendError::Invalid(_))
        ));
    }

    #[test]
    fn what_the_registry_said_is_bounded() {
        let message = LONG_REGISTRY_CHAR.repeat(2 * MAX_REGISTRY_DETAIL_CHARS);

        let detail = registry_detail(&OciDistributionError::AuthenticationFailure(message));

        assert_eq!(detail.chars().count(), MAX_REGISTRY_DETAIL_CHARS + 1);
        assert!(detail.ends_with('…'));
    }

    #[test_case(envelope(OciErrorCode::Toomanyrequests, "too many requests"); "an_oci_rate_limit")]
    #[test_case(OciDistributionError::ServerError { code: TOO_MANY_REQUESTS, url: URL.to_owned(), message: String::new() }; "http_429")]
    fn a_rate_limited_pull_says_to_try_again_later(limited: OciDistributionError) {
        let error = MicrosandboxError::Image(ImageError::Registry(limited));

        assert!(matches!(
            pull_error(error, REFERENCE),
            BackendError::RegistryBusy(named) if named == REFERENCE
        ));
    }

    fn planned(field: &str, disposition: ModificationDisposition) -> PlannedChange {
        PlannedChange::Config(ConfigPlannedChange {
            field: field.to_owned(),
            change: ChangeKind::Updated,
            before: None,
            after: None,
            disposition,
            reason: None,
        })
    }

    #[test]
    fn a_plan_keeps_the_size_fields_and_when_each_changes() {
        let plan = SandboxModificationPlan {
            sandbox: REFERENCE.to_owned(),
            status: String::new(),
            applied: false,
            policy: ModificationPolicy::NoRestart,
            changes: vec![
                planned(CPUS_FIELD, ModificationDisposition::Live),
                planned(MAX_CPUS_FIELD, ModificationDisposition::RequiresRestart),
                planned(MEMORY_FIELD, ModificationDisposition::RequiresRestart),
                planned(ROOT_DISK_FIELD, ModificationDisposition::NextStart),
            ],
            conflicts: vec![ModificationConflict {
                field: ROOT_DISK_FIELD.to_owned(),
                message: SHRINK.to_owned(),
            }],
            warnings: Vec::new(),
            resize_status: Vec::new(),
        };

        assert_eq!(
            resize_plan(&plan),
            ResizePlan {
                effects: vec![
                    (SizeField::Cpus, ResizeEffect::Now),
                    (SizeField::MemoryMib, ResizeEffect::AfterRestart),
                    (SizeField::DiskGib, ResizeEffect::NextStart),
                ],
                conflicts: vec![SHRINK.to_owned()],
            }
        );
    }

    #[test]
    fn a_change_while_starting_or_stopping_conflicts() {
        let plan = SandboxModificationPlan {
            sandbox: REFERENCE.to_owned(),
            status: String::new(),
            applied: false,
            policy: ModificationPolicy::NoRestart,
            changes: vec![
                planned(CPUS_FIELD, ModificationDisposition::Unsupported),
                planned(MEMORY_FIELD, ModificationDisposition::Unsupported),
            ],
            conflicts: Vec::new(),
            warnings: Vec::new(),
            resize_status: Vec::new(),
        };

        assert_eq!(
            resize_plan(&plan),
            ResizePlan {
                effects: Vec::new(),
                conflicts: vec![TRANSITIONING.to_owned()],
            }
        );
    }

    #[test_case("ubuntu:24.04", "docker.io/library/ubuntu:24.04"; "docker_hub_short_name")]
    #[test_case("ghcr.io/caudra/computer-dev-ubuntu:latest", "ghcr.io/caudra/computer-dev-ubuntu:latest"; "registry_reference")]
    fn stored_reference_matches_what_a_pull_records(reference: &str, expected: &str) {
        assert_eq!(stored_reference(reference), expected);
    }

    #[test_case("catalog ancestor {} permits path substitution; use a storage root protected from other accounts", SHARED_MODE, Some(FIX) ; "the_catalog")]
    #[test_case("secret store ancestor `{}` permits path substitution; use a storage root protected from other accounts", SHARED_MODE, Some(FIX) ; "the_secret_store")]
    #[test_case("catalog ancestor {} permits path substitution", STICKY_SHARED_MODE, Some(MOVE) ; "a_directory_shared_like_tmp")]
    #[test_case("catalog ancestor {} permits path substitution", PRIVATE_MODE, None ; "a_directory_refused_for_its_owner")]
    #[test_case("catalog directory {} changed", SHARED_MODE, None ; "another_refusal")]
    fn a_refused_ancestor_is_named_with_its_mode_and_the_fix(
        template: &str,
        mode: u32,
        fix: Option<&str>,
    ) {
        let home = TempDir::new().unwrap();
        let shared = home.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, Permissions::from_mode(mode)).unwrap();
        let path = shared.display().to_string();

        let exposed = ExposedDirectory::named_in(&template.replace("{}", &path));

        assert_eq!(exposed.is_some(), fix.is_some(), "{exposed:?}");
        if let (Some(exposed), Some(fix)) = (exposed, fix) {
            assert_eq!((exposed.path.as_str(), exposed.mode), (path.as_str(), mode));
            let message = exposed.to_string();
            assert!(message.contains(&format!("{mode:04o}")), "{message}");
            assert!(message.contains(fix), "{message}");
        }
    }
}
