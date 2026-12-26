//! Caudra's computers: its records in `caudra.db` joined with the VMs the backend runs. A record
//! is the source of truth for who made a computer and how; the backend says whether it runs.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{File, TryLockError, remove_file};
use std::future::Future;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;

use caudra_config::ComputersConfig;
use caudra_config::computers::ComputerNetwork;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    BootPurpose, ComputerKind, ComputerRecord, ComputerStore, ComputerStoreError, Lifecycle,
    LifecycleError,
};
use caudra_storage::id::{ComputerId, SpaceId};
use caudra_storage::spaces::GENERAL;
use microsandbox_image::Reference;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{
    Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard, RwLock as AsyncRwLock, watch,
};
use tokio::time::{sleep, timeout};

use crate::archive::{Archive, ArchiveError, file_name};
use crate::backend::{
    BackendError, Cancel, Canceller, Command, ComputerBackend, ComputerInfo, ComputerState,
    CreateSpec, ExecEvent, ExecRun, ExecSpec, FileRead, FileSlice, GuestFile, ImageInfo, LogTail,
    ProcessSpec, PtyJob, PtySpec, PublishedPort, Resize, ResizeEffect, Size, SizeField,
};
use crate::catalog::{
    Availability, Catalog, CatalogError, CatalogImage, ImageCapabilities, ResolvedImage,
    memory_warning, recommended_memory_mib,
};
use crate::desktop::secret::{self, SecretError};
use crate::desktop::{DesktopError, DesktopTarget, rfb};
use crate::firewall::Policy;
use crate::machine::Machine;
use crate::name::{self, NameError};
use crate::progress::{Phase, Progress};

mod admin;
mod guest;
mod network;
mod nodes;
mod templates;
pub mod transfer;
mod update;

pub use admin::AdminAccess;
#[cfg(test)]
use admin::restrict_spec;
#[cfg(debug_assertions)]
pub(crate) use admin::restricts_admin;
pub use network::{
    AdoptedProfile, ComputerOutcome, FIREWALL_PROTOCOL, FirewallAction, FirewallTarget, HubProfile,
    MirrorOutcome, MirrorReport, UnreadHubProfile, sync_stored_hub_profiles,
};
pub use nodes::{NodeBuild, NodeUpdate, NodeUpdateResult};
pub use templates::DETACHED_MIRROR;
pub use templates::actions::{
    ADMIN_PROTOCOL, LifecycleView, SystemView, TEMPLATE_PROTOCOL, TRANSFER_PROTOCOL,
    TemplateAction, TemplateResult, TemplateView,
};
#[cfg(debug_assertions)]
pub(crate) use templates::cloning::CONTROL_SCRIPT;
use templates::cloning::volatile_desktop;
pub use templates::cloning::{CloneRequest, PendingClone, pending_clone};
pub use templates::disposable::{
    DEFAULT_LIFETIME_MINUTES, DisposableRequest, DisposableSource, MAX_LIFETIME_MINUTES, NewNode,
    UNSUPPORTED_ACCOUNT,
};
pub use templates::initial_home::InitialHomeRequest;
pub use templates::jobs::ForegroundJob;
use templates::runtime;
pub use templates::{DraftRequest, LinkedRequest};
#[cfg(debug_assertions)]
pub use update::{CHECK as UPDATE_CHECK, DIRECT as UPDATE_DIRECT, update_command};
pub use update::{
    FollowerRestart, RestartOutcome, UpdatePhase, UpdatePlan, UpdateProgress, UpdateReport,
    UpdateResult, UpdateSkip, UpdateTarget,
};

/// `created_by` for a computer a person made rather than a session.
pub const USER_CREATOR: &str = "user";
/// `created_by` for a computer an agent made outside any session.
pub const AGENT_CREATOR: &str = "agent";
/// The `[computers]` keys that limit a computer's size.
const MAX_CPUS_KEY: &str = "max_cpus";
const MAX_MEMORY_KEY: &str = "max_memory_mib";
const MAX_DISK_KEY: &str = "max_disk_gib";
/// Long enough for a registry host, a repository path, a tag and a digest.
pub const MAX_IMAGE_REF_BYTES: usize = 512;
pub const MAX_PROJECT_BYTES: usize = 4096;
const HOME_ROOT: &str = "/home";
const NO_IMAGE: &str = "a computer needs an image: a catalog id or an image reference";
const NO_MEMORY_OR_DISK: &str = "a computer needs some memory and some disk";
/// Where a desktop image's start script finds its VNC password, and the variable naming it.
pub const VNC_PASSWORD_GUEST_PATH: &str = "/etc/caudra-vnc-password";
pub const VNC_PASSWORD_FILE_ENV: &str = "VNC_PASSWORD_FILE";
const BOOT_SHELL: &str = "/bin/sh";
const SHELL_SCRIPT_FLAG: &str = "-c";
/// Starts the command its arguments name in a session of its own and returns at once, so the
/// command outlives the exec that started it.
const DETACH_SCRIPT: &str = r#"setsid -f "$@" </dev/null >/dev/null 2>&1"#;
const DETACH_ARGV0: &str = "caudra-desktop";
const ROOT_USER: &str = "root";
const GUEST_ROOT: &str = "/";
/// How long the backend may take to start a desktop's boot command, and the command to end: it
/// detaches the desktop and returns at once.
const DESKTOP_LAUNCH_WAIT: Duration = Duration::from_secs(10);
const DESKTOP_BOOT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long killing a boot command that overran may take.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// The most output a desktop's boot command may write before it is killed.
const MAX_BOOT_OUTPUT: usize = 64 * 1024;
/// How long a desktop that just booted has to greet before it counts as failed.
const DESKTOP_READY_WAIT: Duration = Duration::from_secs(30);
const READY_POLL: Duration = Duration::from_millis(250);
/// How many times a start moves a desktop's port that another process took, before or during
/// the boot.
const PORT_MOVES: usize = 2;
const KILLED_START: &str = "its start command was killed";
const LAUNCH_TIMED_OUT: &str = "its start command did not start in time";
const NO_GREETING: &str = "its VNC server did not greet in time";
const TOO_MUCH_OUTPUT: &str = "it wrote too much output";
const RAN_TOO_LONG: &str = "it ran too long";
const CAPACITY_LOCK_MODE: u32 = 0o600;
const STREAM_FAILED: &str = "its output stream failed";
const NOTHING_TO_CHANGE: &str = "the new size is the computer's size already";
const LIVE_ONLY: &str = "a disposable cannot restart. Choose a size it can use while running";
const RESET_REQUIRED: &str = "save the size for the next start, then stop and start the computer. Stopping resets everything outside /home";
const SETTINGS: &str = "computer's settings";
/// [`RegistryError::TooManyRunning`] for someone who may not hear of every computer.
pub const NO_ROOM: &str = "this machine runs as many computers as `[computers] max_running` allows. Stop one you use, or ask the user to stop one";

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error(transparent)]
    Name(#[from] NameError),
    #[error(transparent)]
    Store(#[from] ComputerStoreError),
    #[error(transparent)]
    Lifecycle(Box<LifecycleError>),
    #[error(transparent)]
    Backend(#[from] BackendError),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("the settings of computer `{name}` are unreadable: {source}")]
    Settings {
        name: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("{0}")]
    Invalid(String),
    #[error(
        "{max} computers are running, the most `[computers] max_running` allows: {}. Stop one first",
        running.join(", ")
    )]
    TooManyRunning { max: u32, running: Vec<String> },
    #[error("computer `{0}` is running; stop it first")]
    Running(String),
    #[error("computer `{0}` has no VM anymore; remove it and create it again")]
    Missing(String),
    #[error("a computer storage task stopped: {0}")]
    Task(String),
    #[error("computer `{0}` was removed and another took its name")]
    Replaced(String),
    #[error("computer `{0}`'s image has no desktop; use exec and terminals on it")]
    NoDesktop(String),
    #[error(
        "computer `{0}` was created before its desktop could be reached; remove it and create it again"
    )]
    DesktopUnpublished(String),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error(
        "image `{0}` is not published for this machine, and it has no local copy. Load it from an archive with `caudra computer image load <archive> --tag {0}`"
    )]
    Unavailable(String),
    #[error("creating computer `{0}` was cancelled")]
    Cancelled(String),
    #[error("computer `{0}` is still being created")]
    Creating(String),
    #[error("another operation is changing computer `{0}`. Try again when it finishes")]
    Busy(String),
    #[error("this transfer already registered its computer, so it can no longer be undone")]
    TransferCommitted,
    #[error("could not lock computer `{name}`: {source}")]
    OperationLock {
        name: String,
        #[source]
        source: io::Error,
    },
    #[error("no loopback port is free for the computer's desktop: {0}")]
    DesktopPort(#[source] io::Error),
    #[error("could not take the lock that keeps `[computers] max_running`, {path}: {source}")]
    CapacityLock {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("computer `{name}` changed meanwhile, and now has {size}")]
    SizeChanged { name: String, size: Size },
    #[error(
        "computer `{0}` takes this size only when it restarts; save it for its next start or restart it"
    )]
    NeedsRestart(String),
    #[error(
        "computer `{name}` did not start with its new size, so it restarted with its old one, {size}: {error}"
    )]
    RolledBack {
        name: String,
        size: Size,
        error: BackendError,
    },
    #[error(
        "computer `{name}` did not start with its new size, nor with its old one, and is stopped: {error}"
    )]
    RestartFailed { name: String, error: BackendError },
    #[error(
        "computer `{name}` changed while it restarted, so it was left stopped with the size it has now, {size}"
    )]
    ChangedWhileRestarting { name: String, size: Size },
}

impl From<LifecycleError> for RegistryError {
    fn from(error: LifecycleError) -> Self {
        match error {
            LifecycleError::Store(error) => Self::Store(error),
            other => Self::Lifecycle(Box::new(other)),
        }
    }
}

/// When a change of size reaches a running computer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizePolicy {
    /// What can change while it runs changes now; a change that needs a restart is refused.
    #[default]
    Now,
    NextStart,
    /// It restarts with the new size, or with its old one when that fails.
    Restart,
}

/// What a change of size would do to a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizePlan {
    /// The computer it plans for, which carrying out the plan names.
    pub id: ComputerId,
    /// The size its next start takes now.
    pub size: Size,
    pub revision: u64,
    pub running: bool,
    pub effects: Vec<(SizeField, ResizeEffect)>,
    pub conflicts: Vec<String>,
    /// The memory its image recommends, as [`Computer::recommended_memory_mib`].
    pub recommended_memory_mib: Option<u32>,
}

/// What a new computer asks for. Unset fields take the `[computers]` defaults, and unset memory at
/// least what the image recommends.
#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    pub name: String,
    /// A catalog id or an OCI reference.
    pub image: String,
    pub cpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub disk_gib: Option<u32>,
    pub network: Option<ComputerNetwork>,
    pub firewall: Option<Policy>,
    pub project: Option<String>,
    /// The space it belongs to, General when unset.
    pub space: Option<SpaceId>,
    /// [`USER_CREATOR`], [`AGENT_CREATOR`] or a session id.
    pub created_by: String,
    /// An image archive on this machine to load first, its first image named `image`.
    pub archive: Option<PathBuf>,
    pub admin: AdminAccess,
}

/// The settings JSON of a computer's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    pub cpus: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_gib: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub volatile_desktop: bool,
    pub network: ComputerNetwork,
    #[serde(default)]
    pub capabilities: ImageCapabilities,
    /// The image's own command, which starts a desktop image's desktop at each boot, since the
    /// backend boots a computer without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub desktop_command: Vec<String>,
    /// Counts the changes of its size, so an edit made from an older one is refused.
    #[serde(default)]
    pub revision: u64,
    /// Whether its user may become root. A template draft is never restricted itself: the
    /// versions sealed from it next take its setting.
    #[serde(default, skip_serializing_if = "AdminAccess::is_allowed")]
    pub admin: AdminAccess,
}

impl ComputerSettings {
    pub fn size(&self) -> Size {
        Size {
            cpus: self.cpus,
            memory_mib: self.memory_mib,
            disk_gib: self.disk_gib,
        }
    }

    /// The home of the image's user, where its commands and terminals start.
    pub fn home(&self) -> Option<String> {
        let user = self.capabilities.user.as_deref()?;
        Some(format!("{HOME_ROOT}/{user}"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Computer {
    pub record: ComputerRecord,
    pub lifecycle: Lifecycle,
    pub settings: ComputerSettings,
    /// `None` when the backend no longer has the computer's VM.
    pub state: Option<ComputerState>,
    /// How the desktop of a running desktop computer this process booted stands.
    pub desktop: Option<DesktopState>,
    /// While this process creates the computer, how that goes.
    pub progress: Option<Progress>,
    /// The size it runs with, while it runs.
    pub running: Option<Size>,
    /// The memory its image recommends: its own label, else the catalog's until it is pulled.
    pub recommended_memory_mib: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkDevice {
    None,
    Public,
    Managed,
}

impl Computer {
    /// The warning for running with less memory than its image recommends.
    pub fn memory_warning(&self) -> Option<String> {
        memory_warning(self.recommended_memory_mib, self.size().memory_mib)
    }

    pub fn network_device(&self) -> NetworkDevice {
        if self.lifecycle.firewall_revision > 0 {
            return NetworkDevice::Managed;
        }
        match self.settings.network {
            ComputerNetwork::None => NetworkDevice::None,
            ComputerNetwork::Public => NetworkDevice::Public,
        }
    }

    /// The size it has now: the one it runs with, else the one its next start takes.
    pub fn size(&self) -> Size {
        self.running.clone().unwrap_or_else(|| self.settings.size())
    }

    /// The size its next start takes, when that differs from the one it runs with.
    pub fn next_start(&self) -> Option<Size> {
        let saved = self.settings.size();
        self.running
            .as_ref()
            .is_some_and(|running| *running != saved)
            .then_some(saved)
    }
}

/// The computers this process is creating, and how each create goes.
type Creates = watch::Sender<HashMap<ComputerId, Progress>>;

/// A create under way, told in [`Creates`] and cancellable by name until it is dropped.
struct Creating<'a> {
    computers: &'a Computers,
    computer: ComputerId,
    name: String,
}

impl<'a> Creating<'a> {
    /// The create, starting at `progress`, and what tells it [`Computers::cancel_create`].
    fn new(
        computers: &'a Computers,
        computer: ComputerId,
        name: &str,
        progress: Progress,
    ) -> (Self, Cancel) {
        computers.creates.send_modify(|creating| {
            creating.insert(computer, progress);
        });
        let (canceller, cancel) = Cancel::new();
        computers.cancels().insert(name.to_owned(), canceller);
        let creating = Self {
            computers,
            computer,
            name: name.to_owned(),
        };
        (creating, cancel)
    }
}

impl Drop for Creating<'_> {
    fn drop(&mut self) {
        self.computers.creates.send_modify(|creating| {
            creating.remove(&self.computer);
        });
        self.computers.cancels().remove(&self.name);
    }
}

/// What a create holds from the moment its VM is made until its desktop boots.
struct Made<'a> {
    lifecycle: AsyncMutexGuard<'a, ()>,
    _capacity: Option<File>,
    settings: ComputerSettings,
    desktop_port: Option<u16>,
}

/// Why a create failed once its computer was recorded, and whether a VM of its name may be
/// its own by then.
struct Unmade {
    error: RegistryError,
    vm_made: bool,
}

/// An archive a create holds open from its checks until its image loaded.
struct HeldArchive {
    archive: Archive,
    /// What the computer starts from once it loaded.
    reference: String,
    /// What the load names the archive's first image by besides its own references.
    tags: Vec<String>,
    recommended_memory_mib: Option<u32>,
}

impl Unmade {
    fn before_vm(error: impl Into<RegistryError>) -> Self {
        Self {
            error: error.into(),
            vm_made: false,
        }
    }

    fn after_vm(error: impl Into<RegistryError>) -> Self {
        Self {
            error: error.into(),
            vm_made: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopState {
    /// Booted, and its VNC server has not greeted yet.
    Starting,
    /// Its VNC server greets.
    Ready,
    Failed(String),
}

/// A desktop's state and the boot it belongs to, so a later boot's state is never overwritten
/// by an earlier boot's wait.
type DesktopStates = watch::Sender<HashMap<ComputerId, (u64, DesktopState)>>;

/// A desktop's boot, which a session that fails marks not ready unless a later boot took over.
#[derive(Clone)]
pub struct Readiness {
    states: Arc<DesktopStates>,
    token: Option<u64>,
    store: Arc<Mutex<ComputerStore>>,
    pub(crate) boot: u64,
}

impl Readiness {
    /// Marks `computer`'s desktop failed for `error` when it is this boot's and ready.
    pub fn lost(&self, computer: ComputerId, error: &DesktopError) {
        self.states
            .send_if_modified(|states| match states.get_mut(&computer) {
                Some((token, state))
                    if Some(*token) == self.token && *state == DesktopState::Ready =>
                {
                    *state = DesktopState::Failed(error.to_string());
                    true
                }
                _ => false,
            });
    }

    pub(crate) async fn current(&self, computer: ComputerId) -> bool {
        let store = Arc::clone(&self.store);
        let boot = self.boot;
        tokio::task::spawn_blocking(move || {
            let store = store.lock().unwrap_or_else(PoisonError::into_inner);
            matches!(store.lifecycle(computer), Ok(Some(state)) if state.boot == boot && state.pending.is_none() && state.launch.deadline_ms.is_none_or(|end| end > now_millis()))
        }).await.unwrap_or(false)
    }
}

impl PartialEq for Readiness {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.states, &other.states)
            && self.boot == other.boot
            && self.token == other.token
    }
}

impl Eq for Readiness {}

impl fmt::Debug for Readiness {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Readiness")
            .field("boot", &self.boot)
            .finish()
    }
}

/// A desktop boot marked starting under the lifecycle lock, and launched once it is released.
struct Boot {
    computer: ComputerId,
    name: String,
    command: Vec<String>,
    port: Option<u16>,
    token: u64,
}

pub struct Opened {
    pub computers: Computers,
    /// Computers whose VM the backend no longer has. Their records stay until removed.
    pub missing: Vec<String>,
}

pub struct Computers {
    store: Arc<Mutex<ComputerStore>>,
    work_locks: PathBuf,
    backend: Arc<dyn ComputerBackend>,
    config: ComputersConfig,
    catalog: Catalog,
    /// Held through each create, start, stop and remove, so `max_running` holds and none of
    /// them finds another half done.
    lifecycle: AsyncMutex<()>,
    /// Held to write through each remove, and to read from the check of which computer a name
    /// names until the call on it started, so no call lands in another computer that took the
    /// name in between.
    removal: AsyncRwLock<()>,
    /// Where desktop passwords live, when not under Caudra's data directory.
    secrets: Option<PathBuf>,
    desktops: Arc<DesktopStates>,
    boots: AtomicU64,
    ready_wait: Duration,
    activity: Arc<Activity>,
    creates: Creates,
    /// What cancels each create under way, by the computer's name.
    cancels: Mutex<HashMap<String, Canceller>>,
    /// The boots of restricted computers whose restriction this process enforced.
    restricted_boots: Mutex<HashSet<(ComputerId, u64)>>,
    underway: transfer::Underway,
}

/// The operations under way on each computer, by name, and when the last one on each ended.
#[derive(Default)]
struct Activity(Mutex<HashMap<String, Use>>);

#[derive(Default)]
struct Use {
    running: usize,
    ended_ms: u64,
}

impl Activity {
    fn uses(&self) -> MutexGuard<'_, HashMap<String, Use>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When the last operation on computer `name` in this process ended, `None` while one runs.
    fn last_ended(&self, name: &str) -> Option<u64> {
        match self.uses().get(name) {
            Some(Use { running: 1.., .. }) => None,
            Some(Use { ended_ms, .. }) => Some(*ended_ms),
            None => Some(0),
        }
    }
}

/// An operation on a computer under way, which keeps the idle stop from stopping it. Dropping
/// the last one of a computer counts as using it then.
pub struct InUse {
    activity: Arc<Activity>,
    name: String,
}

struct NodeWork {
    _lock: OperationLock,
    in_use: InUse,
}

impl Drop for InUse {
    fn drop(&mut self) {
        if let Some(entry) = self.activity.uses().get_mut(&self.name) {
            entry.running = entry.running.saturating_sub(1);
            if entry.running == 0 {
                entry.ended_ms = now_millis();
            }
        }
    }
}

/// A command run that keeps its computer [`InUse`] until it is dropped.
struct BusyRun {
    run: Box<dyn ExecRun>,
    _in_use: InUse,
}

struct OperationLock {
    _held: File,
    unlink: Option<PathBuf>,
}

pub struct ReviewedAccess {
    _lock: Option<OperationLock>,
}

impl Drop for OperationLock {
    fn drop(&mut self) {
        if let Some(path) = &self.unlink
            && let Err(error) = remove_file(path)
        {
            tracing::warn!(%error, path = %path.display(), "could not remove the computer lock file");
        }
    }
}

#[async_trait]
impl ExecRun for BusyRun {
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError> {
        self.run.next().await
    }

    async fn kill(&mut self) -> Result<(), BackendError> {
        self.run.kill().await
    }
}

impl Computers {
    /// Joins the records with the backend and reports the computers whose VM is gone. VMs the
    /// backend has without a record are not Caudra's and stay out of every listing.
    pub async fn open(
        store: ComputerStore,
        backend: Arc<dyn ComputerBackend>,
        config: ComputersConfig,
    ) -> Result<Opened, RegistryError> {
        let computers = Self {
            work_locks: store.state_dir().path().to_owned(),
            store: Arc::new(Mutex::new(store)),
            backend,
            catalog: Catalog::new(&config.images)?,
            config,
            lifecycle: AsyncMutex::default(),
            removal: AsyncRwLock::default(),
            secrets: None,
            desktops: Arc::default(),
            boots: AtomicU64::default(),
            ready_wait: DESKTOP_READY_WAIT,
            activity: Arc::default(),
            creates: Creates::default(),
            cancels: Mutex::default(),
            restricted_boots: Mutex::default(),
            underway: transfer::Underway::default(),
        };
        if computers.supports_templates()
            && let Err(error) = computers.expire_transfers().await
        {
            tracing::warn!(%error, "could not clean up expired computer transfers");
        }
        let missing: Vec<String> = computers
            .list()
            .await?
            .into_iter()
            .filter(|computer| computer.state.is_none())
            .map(|computer| computer.record.name)
            .collect();
        for name in &missing {
            tracing::warn!(computer = %name, "the backend no longer has this computer's VM");
        }
        Ok(Opened { computers, missing })
    }

    pub fn config(&self) -> &ComputersConfig {
        &self.config
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn backend(&self) -> &Arc<dyn ComputerBackend> {
        &self.backend
    }

    /// The creates under way in this process, which change as each goes on.
    pub fn creates(&self) -> watch::Receiver<HashMap<ComputerId, Progress>> {
        self.creates.subscribe()
    }

    /// Whether a new computer can start from catalog image `image`: here when pulled at its
    /// digest, or loaded from an archive under its reference.
    pub async fn availability(&self, image: &CatalogImage) -> Availability {
        let local = self
            .local_image(&image.pull_reference(), &image.reference)
            .await
            .is_some();
        image.availability(local)
    }

    /// The memory catalog image `image` recommends: the label of its copy on this machine, else
    /// the catalog's.
    pub async fn recommended_memory_mib(&self, image: &CatalogImage) -> Option<u32> {
        self.local_image(&image.pull_reference(), &image.reference)
            .await
            .and_then(|(_, local)| recommended_memory_mib(&local.labels))
            .or(image.recommended_memory_mib)
    }

    /// The reference this machine has an image under, `reference` or else `tag`, and what it
    /// declares.
    async fn local_image(&self, reference: &str, tag: &str) -> Option<(String, ImageInfo)> {
        for candidate in [reference, tag] {
            if let Ok(info) = self.backend.inspect_image(candidate).await {
                return Some((candidate.to_owned(), info));
            }
        }
        None
    }

    /// Opens the archive at `path` and chooses the one image in it that is `wanted`, which a
    /// load names `wanted` when the archive has it first.
    async fn open_archive(
        &self,
        path: PathBuf,
        wanted: &str,
    ) -> Result<HeldArchive, RegistryError> {
        let archive = tokio::task::spawn_blocking(move || Archive::open(&path))
            .await
            .map_err(|error| RegistryError::Task(error.to_string()))??;
        let chosen = archive.summary().choose(archive.path(), wanted)?;
        let (reference, tags) = match chosen.index {
            0 => (wanted.to_owned(), vec![wanted.to_owned()]),
            _ => (chosen.reference, Vec::new()),
        };
        let recommended_memory_mib = archive.summary().images[chosen.index].recommended_memory_mib;
        Ok(HeldArchive {
            archive,
            reference,
            tags,
            recommended_memory_mib,
        })
    }

    /// The memory a new computer from `image` gets when its request names none.
    async fn default_memory_mib(
        &self,
        image: &ResolvedImage,
        archive: Option<&HeldArchive>,
    ) -> u32 {
        let label = match archive {
            Some(held) => held.recommended_memory_mib,
            None => self
                .local_image(&image.reference, &image.tag)
                .await
                .and_then(|(_, local)| recommended_memory_mib(&local.labels)),
        };
        let recommended = label.or_else(|| {
            self.catalog
                .image(image.catalog_id.as_deref()?)?
                .recommended_memory_mib
        });
        self.config
            .memory_mib
            .max(recommended.unwrap_or(0).min(self.config.max_memory_mib))
    }

    /// Records the computer, then creates and boots it, forgetting the record if that fails.
    pub async fn create(&self, request: CreateRequest) -> Result<Computer, RegistryError> {
        self.create_then(request, |_| {}, |_, _| {}).await
    }

    /// [`Self::create`], calling `accepted` with the computer once it is recorded and lists as
    /// being created. Every refusal that needs no download comes before. A create that fails
    /// after calls `failed` with why and whether it downloaded any of the image before it
    /// forgets the computer, unless it was cancelled. Until the VM is made,
    /// [`Self::cancel_create`] cancels it.
    pub async fn create_then(
        &self,
        request: CreateRequest,
        accepted: impl FnOnce(Computer),
        failed: impl FnOnce(&RegistryError, bool),
    ) -> Result<Computer, RegistryError> {
        name::validate(&request.name)?;
        if request
            .project
            .as_ref()
            .is_some_and(|project| project.len() > MAX_PROJECT_BYTES)
        {
            return Err(RegistryError::Invalid(format!(
                "a computer's project has at most {MAX_PROJECT_BYTES} bytes"
            )));
        }
        let image = self.catalog.resolve(&request.image);
        validate_image(&image.reference)?;
        let archive = match &request.archive {
            Some(path) => Some(self.open_archive(path.clone(), &image.tag).await?),
            None => None,
        };
        let memory_mib = match request.memory_mib {
            Some(memory_mib) => memory_mib,
            None => self.default_memory_mib(&image, archive.as_ref()).await,
        };
        let settings = ComputerSettings {
            image_id: image.catalog_id,
            cpus: request.cpus.unwrap_or(self.config.cpus),
            memory_mib,
            disk_gib: request.disk_gib.unwrap_or(self.config.disk_gib),
            home_gib: None,
            volatile_desktop: false,
            network: request.network.unwrap_or(self.config.network),
            capabilities: ImageCapabilities::default(),
            desktop_command: Vec::new(),
            revision: 0,
            admin: request.admin,
        };
        let mut spec = create_spec(&request.name, &image.reference, &settings, &self.config)?;
        if let Some(policy) = request.firewall {
            if !self.backend.supports_firewall() || spec.firewall.is_none() {
                return Err(RegistryError::Invalid(
                    "A starting firewall requires a managed network device.".to_owned(),
                ));
            }
            spec.firewall = Some(policy.normalize()?.policy);
        }
        self.check_capacity(None).await?;
        let id = ComputerId::generate();
        let _lease = self.operation_lock(id, &request.name).await?;
        let local_desktop = match &archive {
            Some(held) => {
                spec.image = held.reference.clone();
                None
            }
            None => match self.local_image(&image.reference, &image.tag).await {
                Some((reference, info)) => {
                    spec.image = reference;
                    ImageCapabilities::from_labels(&info.labels).vnc_port
                }
                None if !image.published => return Err(RegistryError::Unavailable(request.image)),
                None => None,
            },
        };
        let mut password = NewPassword::default();
        let desktop_port = match local_desktop {
            Some(guest) => Some(self.provision_desktop(id, &mut spec, guest, &mut password)?),
            None => None,
        };
        let now = now_millis();
        let record = ComputerRecord {
            id,
            name: request.name.clone(),
            backend: self.backend.kind().to_owned(),
            image_ref: spec.image.clone(),
            image_digest: None,
            project: request.project,
            created_by: request.created_by,
            created_ms: now,
            used_ms: now,
            desktop_port,
            settings: encode(&request.name, &settings)?,
        };
        let space = request.space.unwrap_or(GENERAL);
        self.with_store(move |store| store.insert(&record, space))
            .await?;
        let started = Progress {
            archive: archive.as_ref().map(|held| file_name(held.archive.path())),
            ..Progress::of(match archive {
                Some(_) => Phase::Reading,
                None => Phase::Preparing,
            })
        };
        let (creating, cancel) = Creating::new(self, id, &spec.name, started);
        match self.get(&spec.name).await {
            Ok(listed) => accepted(listed),
            Err(error) => {
                self.forget_failed(id, &spec.name, false).await;
                return Err(error);
            }
        }
        let downloaded = AtomicBool::new(false);
        let made = self
            .make(
                id,
                &mut spec,
                settings,
                desktop_port,
                &mut password,
                archive.as_ref(),
                &downloaded,
                &cancel,
            )
            .await;
        let made = match made {
            Ok(made) => made,
            Err(Unmade { error, vm_made }) => {
                if !matches!(error, RegistryError::Cancelled(_)) {
                    failed(&error, downloaded.load(Ordering::Relaxed));
                }
                self.forget_failed(id, &spec.name, vm_made).await;
                return Err(error);
            }
        };
        password.keep();
        drop(creating);
        let boot = self.begin_boot(id, &spec.name, &made.settings, made.desktop_port);
        drop(made.lifecycle);
        if let Some(boot) = boot {
            self.boot(boot).await;
        }
        self.get(&spec.name).await
    }

    /// Cancels the create of computer `name` under way in this process, and says whether one was.
    pub fn cancel_create(&self, name: &str) -> bool {
        self.cancels().get(name).is_some_and(Canceller::cancel)
    }

    fn cancels(&self) -> MutexGuard<'_, HashMap<String, Canceller>> {
        self.cancels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Refuses computer `name` while this process creates it, which has no VM to act on yet.
    fn not_creating(&self, name: &str) -> Result<(), RegistryError> {
        match self.cancels().contains_key(name) {
            true => Err(RegistryError::Creating(name.to_owned())),
            false => Ok(()),
        }
    }

    /// Loads `archive` when there is one, makes the VM of recorded computer `computer` and
    /// publishes its desktop, setting `downloaded` once any of the image was downloaded. Until
    /// the VM is made, `cancel` stops it, and the backend's create ends before this answers.
    #[expect(clippy::too_many_arguments)]
    async fn make(
        &self,
        computer: ComputerId,
        spec: &mut CreateSpec,
        settings: ComputerSettings,
        mut desktop_port: Option<u16>,
        password: &mut NewPassword,
        archive: Option<&HeldArchive>,
        downloaded: &AtomicBool,
        cancel: &Cancel,
    ) -> Result<Made<'_>, Unmade> {
        let name = spec.name.clone();
        let cancelled = || Unmade::before_vm(RegistryError::Cancelled(name.clone()));
        let shown = archive.map(|held| file_name(held.archive.path()));
        let report = |progress: Progress| {
            if progress.phase == Phase::Downloading && progress.done_bytes > 0 {
                downloaded.store(true, Ordering::Relaxed);
            }
            // The image is on this machine once its archive loaded, so finding it is no step.
            if shown.is_some() && progress.phase == Phase::Preparing {
                return;
            }
            self.creates.send_modify(|creating| {
                creating.insert(
                    computer,
                    Progress {
                        archive: shown.clone(),
                        ..progress
                    },
                );
            });
        };
        if let Some(held) = archive {
            let held_path = until_cancelled(cancel, held.archive.held_path())
                .await
                .ok_or_else(cancelled)?
                .map_err(Unmade::before_vm)?;
            let loading = self
                .backend
                .load_image(held_path.as_ref(), &held.tags, &report);
            until_cancelled(cancel, loading)
                .await
                .ok_or_else(cancelled)?
                .map_err(Unmade::before_vm)?;
            drop(held_path);
            desktop_port = self
                .provision_loaded(computer, spec, password)
                .await
                .map_err(Unmade::before_vm)?;
        }
        let lifecycle = until_cancelled(cancel, self.lifecycle.lock())
            .await
            .ok_or_else(cancelled)?;
        let capacity = until_cancelled(cancel, self.ensure_capacity())
            .await
            .ok_or_else(cancelled)?
            .map_err(Unmade::before_vm)?;
        match self.backend.info(&name).await {
            Ok(_) => return Err(Unmade::before_vm(BackendError::AlreadyExists(name.clone()))),
            Err(BackendError::NotFound(_)) => {}
            Err(error) => return Err(Unmade::before_vm(error)),
        }
        let firewall = if spec.firewall.is_some() && self.backend.supports_firewall() {
            Some(
                self.fresh_policy(computer, spec.firewall.clone().map(Into::into))
                    .await
                    .map_err(Unmade::before_vm)?,
            )
        } else {
            None
        };
        match self.backend.create(spec, &report, cancel).await {
            Ok(_) => {}
            Err(error @ BackendError::AlreadyExists(_)) => return Err(Unmade::before_vm(error)),
            Err(BackendError::Cancelled(_)) => {
                return Err(Unmade::after_vm(RegistryError::Cancelled(name.clone())));
            }
            Err(error) => return Err(Unmade::after_vm(error)),
        }
        let settings = self
            .record_image(&spec.name, &spec.image, settings)
            .await
            .map_err(Unmade::after_vm)?;
        let desktop_port = match (desktop_port, settings.capabilities.vnc_port) {
            (None, Some(guest)) => Some(
                self.publish_desktop(computer, spec, guest, password)
                    .await
                    .map_err(Unmade::after_vm)?,
            ),
            (port, _) => port,
        };
        let state = self.lifecycle(computer).await.map_err(Unmade::after_vm)?;
        self.enforce_admin(&name, &state, &settings)
            .await
            .map_err(Unmade::after_vm)?;
        if let Some((policy, revision)) = firewall {
            self.backend
                .verify_policy(&name, &policy, spec.ports.first())
                .await
                .map_err(Unmade::after_vm)?;
            self.confirm_policy(computer, state.boot, revision)
                .await
                .map_err(Unmade::after_vm)?;
        }
        Ok(Made {
            lifecycle,
            _capacity: capacity,
            settings,
            desktop_port,
        })
    }

    /// Provisions the desktop the image a create just loaded declares, from its own labels
    /// rather than those of an image the machine had under the same reference before, and
    /// returns its port.
    async fn provision_loaded(
        &self,
        computer: ComputerId,
        spec: &mut CreateSpec,
        password: &mut NewPassword,
    ) -> Result<Option<u16>, RegistryError> {
        let loaded = self.backend.inspect_image(&spec.image).await?;
        let Some(guest) = ImageCapabilities::from_labels(&loaded.labels).vnc_port else {
            return Ok(None);
        };
        let port = self.provision_desktop(computer, spec, guest, password)?;
        let name = spec.name.clone();
        self.with_store(move |store| store.set_desktop_port(&name, Some(port)))
            .await?;
        Ok(Some(port))
    }

    /// Gives a new desktop computer its VNC password and a loopback port that reaches its VNC
    /// server at `guest`, and returns that port.
    fn provision_desktop(
        &self,
        computer: ComputerId,
        spec: &mut CreateSpec,
        guest: u16,
        password: &mut NewPassword,
    ) -> Result<u16, RegistryError> {
        let host = free_loopback_port()?;
        let file = secret::create(&self.secrets_dir()?, computer)?;
        password.0 = Some(file.clone());
        spec.ports.push(PublishedPort { host, guest });
        spec.env.push((
            VNC_PASSWORD_FILE_ENV.to_owned(),
            VNC_PASSWORD_GUEST_PATH.to_owned(),
        ));
        spec.files.push(GuestFile {
            host: file,
            guest: VNC_PASSWORD_GUEST_PATH.to_owned(),
        });
        Ok(host)
    }

    fn secrets_dir(&self) -> Result<PathBuf, SecretError> {
        match &self.secrets {
            Some(directory) => Ok(directory.clone()),
            None => secret::directory(),
        }
    }

    /// Creates the VM again with its desktop published, for an image whose labels only showed
    /// once the create pulled it.
    async fn publish_desktop(
        &self,
        computer: ComputerId,
        spec: &mut CreateSpec,
        guest: u16,
        password: &mut NewPassword,
    ) -> Result<u16, RegistryError> {
        self.backend.stop(&spec.name).await?;
        self.backend.remove(&spec.name).await?;
        let port = self.provision_desktop(computer, spec, guest, password)?;
        self.backend.create(spec, &|_| {}, &Cancel::never()).await?;
        let name = spec.name.clone();
        self.with_store(move |store| store.set_desktop_port(&name, Some(port)))
            .await?;
        Ok(port)
    }

    /// Publishes computer `name`'s desktop on a free loopback port instead of `from`, which
    /// another process took while the computer was stopped.
    async fn move_desktop_port(
        &self,
        name: &str,
        target: &str,
        from: u16,
        guest: u16,
    ) -> Result<u16, RegistryError> {
        let to = free_loopback_port()?;
        let owned = name.to_owned();
        self.with_store(move |store| store.set_desktop_port(&owned, Some(to)))
            .await?;
        let published = PublishedPort { host: from, guest };
        if let Err(error) = self.backend.move_port(target, published, to).await {
            let owned = name.to_owned();
            if let Err(restore) = self
                .with_store(move |store| store.set_desktop_port(&owned, Some(from)))
                .await
            {
                tracing::warn!(computer = %name, from, to, error = %restore, "the computer's record kept a desktop port its runtime does not publish");
            }
            return Err(gone(name)(error));
        }
        tracing::info!(computer = %name, from, to, "moved the computer's desktop to a free port");
        Ok(to)
    }

    /// Marks the desktop of computer `computer` starting for a new boot, which [`Self::boot`]
    /// then launches. `None` for an image without a desktop command.
    fn begin_boot(
        &self,
        computer: ComputerId,
        name: &str,
        settings: &ComputerSettings,
        port: Option<u16>,
    ) -> Option<Boot> {
        if settings.desktop_command.is_empty() {
            return None;
        }
        let token = self.boots.fetch_add(1, Ordering::Relaxed) + 1;
        self.desktops.send_modify(|states| {
            states.insert(computer, (token, DesktopState::Starting));
        });
        Some(Boot {
            computer,
            name: name.to_owned(),
            command: settings.desktop_command.clone(),
            port,
            token,
        })
    }

    /// Runs a desktop image's own command as root, detached, which starts its desktop, then
    /// waits in the background for its VNC server on the host's port to greet. A desktop that
    /// fails to start leaves the computer running, and its state and the desktop calls report it.
    /// Runs without the lifecycle lock, and a later boot or a stop takes over from it.
    async fn boot(&self, boot: Boot) {
        let state = match (
            launch_desktop(self.backend.as_ref(), &boot).await,
            boot.port,
        ) {
            (Err(reason), _) => Some(DesktopState::Failed(reason)),
            (Ok(()), None) => None,
            (Ok(()), Some(port)) => {
                if self.boots_now(boot.computer, boot.token) {
                    tokio::spawn(await_desktop(
                        Arc::clone(&self.desktops),
                        boot.computer,
                        boot.token,
                        port,
                        self.ready_wait,
                    ));
                }
                return;
            }
        };
        self.desktops.send_if_modified(|states| {
            if !states
                .get(&boot.computer)
                .is_some_and(|(token, _)| *token == boot.token)
            {
                return false;
            }
            match state {
                Some(state) => states.insert(boot.computer, (boot.token, state)),
                None => states.remove(&boot.computer),
            };
            true
        });
    }

    /// Whether boot `token` is still the one of `computer`'s desktop.
    fn boots_now(&self, computer: ComputerId, token: u64) -> bool {
        self.desktops
            .borrow()
            .get(&computer)
            .is_some_and(|(boot, _)| *boot == token)
    }

    /// How computer `computer`'s desktop stands, once it is no longer starting. `None` when this
    /// process booted no desktop on it, or the computer stopped.
    pub async fn settled_desktop(&self, computer: ComputerId) -> Option<DesktopState> {
        let mut states = self.desktops.subscribe();
        let settled = states
            .wait_for(|states| !matches!(states.get(&computer), Some((_, DesktopState::Starting))));
        match timeout(self.ready_wait + READY_POLL, settled).await {
            Ok(Ok(states)) => states.get(&computer).map(|(_, state)| state.clone()),
            _ => Some(DesktopState::Starting),
        }
    }

    fn desktop_state(&self, computer: ComputerId) -> Option<DesktopState> {
        self.desktops
            .borrow()
            .get(&computer)
            .map(|(_, state)| state.clone())
    }

    fn forget_desktop(&self, computer: ComputerId) {
        self.desktops
            .send_if_modified(|states| states.remove(&computer).is_some());
    }

    /// Drops what a create of `computer` that failed left: its record, and the VM of its name
    /// when `vm_made` says that is its own. Leaves both when the name no longer records
    /// `computer`, as they are another's then.
    async fn forget_failed(&self, computer: ComputerId, name: &str, vm_made: bool) {
        let _lifecycle = self.lifecycle.lock().await;
        let ours = self
            .record(name)
            .await
            .is_ok_and(|record| record.id == computer);
        if vm_made && ours {
            let _ = self.backend.stop(name).await;
            if let Err(error) = self.backend.remove(name).await
                && !matches!(error, BackendError::NotFound(_))
            {
                tracing::warn!(computer = %name, %error, "a failed computer kept its VM");
            }
        }
        let owned = name.to_owned();
        if let Err(error) = self
            .with_store(move |store| store.remove_if(&owned, computer))
            .await
        {
            tracing::warn!(computer = %name, %error, "a failed computer kept its record");
        }
        self.forget_desktop(computer);
    }

    /// Starts the computer `name`, refused when `expected` names another computer.
    pub async fn start(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        self.start_at(name, expected, None).await
    }

    pub async fn start_at(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<(), RegistryError> {
        self.start_checked(name, expected, boot, None, None, BootPurpose::Normal)
            .await
    }

    pub async fn start_reviewed(
        &self,
        name: &str,
        expected: &ComputerId,
        boot: u64,
        version: Option<u32>,
        firewall_revision: u64,
    ) -> Result<(), RegistryError> {
        self.start_checked(
            name,
            Some(expected),
            Some(boot),
            version,
            Some(firewall_revision),
            BootPurpose::Normal,
        )
        .await
    }

    async fn start_checked(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
        version: Option<u32>,
        firewall_revision: Option<u64>,
        purpose: BootPurpose,
    ) -> Result<(), RegistryError> {
        self.not_creating(name)?;
        let _in_use = self.in_use(name);
        let lifecycle = self.lifecycle.lock().await;
        let (record, _lease) = self.lease(name, expected).await?;
        let state = self.at_boot(record.id, boot).await?;
        if let Some(revision) = firewall_revision {
            if (state.kind == ComputerKind::Linked) != version.is_some() {
                return Err(LifecycleError::Changed(templates::TEMPLATE_VERSION).into());
            }
            if state.firewall_revision != revision {
                return Err(LifecycleError::Changed(network::FIREWALL).into());
            }
        }
        let settings = decode(&record)
            .inspect_err(|error| {
                tracing::warn!(computer = %name, %error, "the computer's desktop is not started");
            })
            .ok();
        if state.kind != ComputerKind::Independent
            || settings.as_ref().is_some_and(volatile_desktop)
        {
            return self.start_private(&record, &state, version, purpose).await;
        }
        let desktop = settings
            .as_ref()
            .and_then(|settings| settings.capabilities.vnc_port.zip(record.desktop_port));
        let up = self
            .backend
            .info(name)
            .await
            .map_err(gone(name))?
            .state
            .is_up();
        if up && purpose == BootPurpose::Maintenance {
            return Err(RegistryError::Busy(name.to_owned()));
        }
        if up && let Some(settings) = &settings {
            self.ensure_admin(name, &state, settings).await?;
        }
        let port = match (up, self.desktop_state(record.id)) {
            (true, Some(DesktopState::Starting)) => return self.touch(name).await,
            (true, Some(DesktopState::Ready)) => match record.desktop_port {
                Some(port) if rfb::greets(port).await.is_ok() => return self.touch(name).await,
                port => port,
            },
            (true, _) => record.desktop_port,
            (false, _) => {
                let _capacity = self.ensure_capacity().await?;
                self.start_independent(&record, desktop, purpose)
                    .await?
                    .or(record.desktop_port)
            }
        };
        let boot = settings
            .as_ref()
            .and_then(|settings| self.begin_boot(record.id, name, settings, port));
        drop(lifecycle);
        if let Some(boot) = boot {
            self.boot(boot).await;
        }
        self.touch(name).await
    }

    /// Boots stopped computer `name`, first moving its desktop's host port when another process
    /// holds it, and moving it again when the boot found the port taken, up to [`PORT_MOVES`]
    /// times in all. Returns the port the desktop moved to.
    async fn start_published(
        &self,
        name: &str,
        target: &str,
        desktop: Option<(u16, u16)>,
    ) -> Result<Option<u16>, RegistryError> {
        let Some((guest, mut port)) = desktop else {
            self.backend.start(target).await.map_err(gone(name))?;
            return Ok(None);
        };
        let mut moved = None;
        let mut moves = 0;
        if port_taken(port) {
            port = self.move_desktop_port(name, target, port, guest).await?;
            moved = Some(port);
            moves += 1;
        }
        loop {
            match self.backend.start(target).await {
                Err(BackendError::AddressInUse) if moves < PORT_MOVES => {
                    tracing::warn!(computer = %name, port, "the computer's desktop port was taken at boot");
                    port = self.move_desktop_port(name, target, port, guest).await?;
                    moved = Some(port);
                    moves += 1;
                }
                started => return started.map(|()| moved).map_err(gone(name)),
            }
        }
    }

    pub async fn stop(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        self.stop_at(name, expected, None).await
    }

    async fn at_boot(&self, id: ComputerId, boot: Option<u64>) -> Result<Lifecycle, RegistryError> {
        let state = self.lifecycle(id).await?;
        if boot.is_some_and(|expected| state.boot != expected) {
            return Err(LifecycleError::Changed("computer boot").into());
        }
        Ok(state)
    }

    pub async fn stop_at(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<(), RegistryError> {
        self.not_creating(name)?;
        let _lifecycle = self.lifecycle.lock().await;
        let (record, _lease) = self.lease(name, expected).await?;
        let state = self.at_boot(record.id, boot).await?;
        if state.kind != ComputerKind::Independent
            || decode(&record).as_ref().is_ok_and(volatile_desktop)
        {
            return self.stop_private(&record, &state).await;
        }
        self.backend.stop(name).await.map_err(gone(name))?;
        self.forget_desktop(record.id);
        Ok(())
    }

    /// Stops running computer `name` when it is still `computer`, no operation of this process
    /// is under way on it, `busy` sees nothing else using it, and nothing used it after
    /// `unused_since_ms`. Everything is read again under the lifecycle lock, so no start, stop
    /// or create interleaves. Whether it stopped.
    pub async fn stop_if_idle(
        &self,
        name: &str,
        computer: ComputerId,
        unused_since_ms: u64,
        busy: impl FnOnce() -> bool,
    ) -> Result<bool, RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let (record, _lease) = match self.lease(name, Some(&computer)).await {
            Err(RegistryError::Busy(_)) => return Ok(false),
            other => other?,
        };
        let Some(ended_ms) = self.activity.last_ended(name) else {
            return Ok(false);
        };
        let state = self.lifecycle(computer).await?;
        if state.kind == ComputerKind::Disposable
            || state.pending.is_some()
            || record.used_ms.max(ended_ms) > unused_since_ms
            || busy()
            || !self
                .backend
                .info(&runtime(&record, &state))
                .await
                .map_err(gone(name))?
                .state
                .is_up()
        {
            return Ok(false);
        }
        let _idle = match self.work_lock(computer, name, true).await {
            Err(RegistryError::Busy(_)) => return Ok(false),
            other => other?,
        };
        if state.kind == ComputerKind::Independent
            && !decode(&record).as_ref().is_ok_and(volatile_desktop)
        {
            self.backend.stop(name).await.map_err(gone(name))?;
            self.forget_desktop(record.id);
        } else {
            self.stop_private(&record, &state).await?;
        }
        Ok(true)
    }

    /// Marks an operation on computer `name` under way until the guard drops.
    pub fn in_use(&self, name: &str) -> InUse {
        self.activity
            .uses()
            .entry(name.to_owned())
            .or_default()
            .running += 1;
        InUse {
            activity: Arc::clone(&self.activity),
            name: name.to_owned(),
        }
    }

    /// Removes the computer and its disk, and returns the id it had. A running one is refused
    /// unless `stop_first`.
    pub async fn remove(
        &self,
        name: &str,
        stop_first: bool,
        expected: Option<&ComputerId>,
    ) -> Result<ComputerId, RegistryError> {
        self.remove_at(name, stop_first, expected, None).await
    }

    pub async fn remove_at(
        &self,
        name: &str,
        stop_first: bool,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<ComputerId, RegistryError> {
        self.not_creating(name)?;
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let (record, _lease) = self.lease(name, expected).await?;
        let state = self.at_boot(record.id, boot).await?;
        if state.kind != ComputerKind::Independent
            || decode(&record).as_ref().is_ok_and(volatile_desktop)
        {
            return self.remove_private(&record, &state, stop_first).await;
        }
        match self.backend.info(name).await {
            Ok(info) if info.state.is_up() && !stop_first => {
                return Err(RegistryError::Running(name.to_owned()));
            }
            Ok(info) if info.state.is_up() => self.backend.stop(name).await?,
            Ok(_) | Err(BackendError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        match self.backend.remove(name).await {
            Ok(()) | Err(BackendError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        self.with_store(move |store| {
            if let Some(node) = store.node_enrollment(record.id)? {
                store.revoke_node(&node)?;
            }
            Ok::<_, LifecycleError>(())
        })
        .await?;
        self.backend.remove_node_disks(record.id).await?;
        let name = name.to_owned();
        if !self
            .with_store(move |store| store.remove_if(&name, record.id))
            .await?
        {
            return Err(RegistryError::Replaced(record.name));
        }
        self.forget_desktop(record.id);
        let removed = self
            .secrets_dir()
            .and_then(|directory| secret::remove(&directory, record.id));
        if let Err(error) = removed {
            tracing::warn!(computer = %record.name, %error, "a removed computer kept its desktop password");
        }
        Ok(record.id)
    }

    /// Where the desktop of running computer `name` listens, refused for an image without one.
    pub async fn desktop(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<DesktopTarget, RegistryError> {
        self.desktop_at(name, expected, None).await
    }

    pub async fn desktop_at(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<DesktopTarget, RegistryError> {
        let record = self.expected(name, expected).await?;
        let state = self.ready_at(&record, boot).await?;
        let settings = decode(&record)?;
        let guest_port = settings
            .capabilities
            .vnc_port
            .ok_or_else(|| RegistryError::NoDesktop(name.to_owned()))?;
        let port = record
            .desktop_port
            .ok_or_else(|| RegistryError::DesktopUnpublished(name.to_owned()))?;
        if !self
            .backend
            .info(&runtime(&record, &state))
            .await
            .map_err(gone(name))?
            .state
            .is_up()
        {
            return Err(BackendError::NotRunning(name.to_owned()).into());
        }
        let password_file = if volatile_desktop(&settings) {
            self.boot_secret(record.id, state.boot)?
        } else {
            secret::password_path(&self.secrets_dir()?, record.id)?
        };
        Ok(DesktopTarget {
            computer: record.id,
            port,
            guest_port,
            password_file,
            home: settings.home(),
            a11y: settings.capabilities.a11y.clone(),
            windows: settings.capabilities.windows,
            readiness: Some(Readiness {
                states: Arc::clone(&self.desktops),
                token: self
                    .desktops
                    .borrow()
                    .get(&record.id)
                    .map(|(token, _)| *token),
                store: Arc::clone(&self.store),
                boot: state.boot,
            }),
        })
    }

    /// Every computer, oldest first, with what the backend says of it now.
    pub async fn list(&self) -> Result<Vec<Computer>, RegistryError> {
        self.list_of(|_| true).await
    }

    /// The computers of [`Self::list`] that are `wanted`, whatever the others hold.
    pub async fn list_of(
        &self,
        wanted: impl Fn(ComputerId) -> bool,
    ) -> Result<Vec<Computer>, RegistryError> {
        let mut records = self.with_store(|store| store.list()).await?;
        records.retain(|record| wanted(record.id));
        let mut states: HashMap<_, _> = self
            .with_store(|store| store.lifecycles())
            .await?
            .into_iter()
            .map(|state| (state.computer, state))
            .collect();
        let mut infos: HashMap<String, ComputerInfo> = self
            .backend
            .list()
            .await?
            .into_iter()
            .map(|info| (info.name.clone(), info))
            .collect();
        records
            .into_iter()
            .filter_map(|record| {
                let state = states.remove(&record.id)?;
                let info = infos.remove(&runtime(&record, &state));
                Some(self.computer(record, state, info))
            })
            .collect()
    }

    /// The ID of computer `name`, without a look at the computer itself.
    pub async fn id_of(&self, name: &str) -> Result<Option<ComputerId>, RegistryError> {
        let name = name.to_owned();
        let record = self.with_store(move |store| store.get(&name)).await?;
        Ok(record.map(|record| record.id))
    }

    pub async fn get(&self, name: &str) -> Result<Computer, RegistryError> {
        let record = self.record(name).await?;
        let id = record.id;
        let state = self
            .with_store(move |store| store.lifecycle(id))
            .await?
            .ok_or_else(|| ComputerStoreError::Unknown(name.to_owned()))?;
        let info = match self.backend.info(&runtime(&record, &state)).await {
            Ok(info) => Some(info),
            Err(BackendError::NotFound(_)) => None,
            Err(error) => return Err(error.into()),
        };
        self.computer(record, state, info)
    }

    fn computer(
        &self,
        record: ComputerRecord,
        lifecycle: Lifecycle,
        info: Option<ComputerInfo>,
    ) -> Result<Computer, RegistryError> {
        let state = match (&info, lifecycle.kind) {
            (None, ComputerKind::Linked) => Some(ComputerState::Stopped),
            _ => info.as_ref().map(|info| info.state),
        };
        let desktop = state
            .is_some_and(ComputerState::is_up)
            .then(|| self.desktop_state(record.id))
            .flatten();
        let settings = decode(&record)?;
        let recommended_memory_mib = self.recommended_memory_of(&settings);
        Ok(Computer {
            settings,
            lifecycle,
            progress: self.creates.borrow().get(&record.id).cloned(),
            record,
            state,
            desktop,
            running: info.and_then(|info| info.running),
            recommended_memory_mib,
        })
    }

    /// The memory the image of a computer with `settings` recommends: its own label, else the
    /// catalog's.
    fn recommended_memory_of(&self, settings: &ComputerSettings) -> Option<u32> {
        settings.capabilities.recommended_memory_mib.or_else(|| {
            self.catalog
                .image(settings.image_id.as_deref()?)?
                .recommended_memory_mib
        })
    }

    /// The machine the computers run on, `None` when it cannot be read.
    pub fn machine(&self) -> Option<Machine> {
        self.backend.machine()
    }

    /// What changing computer `name`'s size by `resize` would do, refused when `expected`
    /// names another computer. A field outside the limits or a disk that would shrink is a
    /// conflict.
    pub async fn plan_resize(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        resize: Resize,
    ) -> Result<SizePlan, RegistryError> {
        let record = self.expected(name, expected).await?;
        let settings = decode(&record)?;
        let state = self.ready(&record).await?;
        let target = runtime(&record, &state);
        let running = self.running_for_size(&target, &state).await?;
        let mut plan = SizePlan {
            id: record.id,
            size: settings.size(),
            revision: settings.revision,
            running,
            effects: Vec::new(),
            conflicts: Vec::new(),
            recommended_memory_mib: self.recommended_memory_of(&settings),
        };
        match self.size_changes(name, &settings, resize) {
            Ok(resize) if state.kind == ComputerKind::Linked && !running => {
                for (field, value) in [
                    (SizeField::Cpus, resize.cpus),
                    (SizeField::MemoryMib, resize.memory_mib),
                    (SizeField::DiskGib, resize.disk_gib),
                ] {
                    if value.is_some() {
                        plan.effects.push((field, ResizeEffect::NextStart));
                    }
                }
            }
            Ok(resize) => {
                let planned = self
                    .backend
                    .plan_resize(&target, &resize)
                    .await
                    .map_err(gone(name))?;
                plan.effects = planned.effects;
                plan.conflicts = planned.conflicts;
                if state.kind == ComputerKind::Disposable
                    && (!running
                        || plan
                            .effects
                            .iter()
                            .any(|(_, effect)| *effect != ResizeEffect::Now))
                {
                    plan.conflicts.push(LIVE_ONLY.to_owned());
                }
            }
            Err(RegistryError::Invalid(conflict)) if conflict != NOTHING_TO_CHANGE => {
                plan.conflicts.push(conflict);
            }
            Err(RegistryError::Invalid(_)) => {}
            Err(error) => return Err(error),
        }
        Ok(plan)
    }

    fn size_changes(
        &self,
        name: &str,
        settings: &ComputerSettings,
        resize: Resize,
    ) -> Result<Resize, RegistryError> {
        let size = settings.size();
        let resize = changes(name, &size, resize, &self.config)?;
        if let Some(home) = settings.home_gib {
            self.check_disks(&resize.applied_to(&size), home)?;
        }
        Ok(resize)
    }

    async fn running_for_size(
        &self,
        target: &str,
        state: &Lifecycle,
    ) -> Result<bool, RegistryError> {
        match self.backend.info(target).await {
            Ok(info) => Ok(info.state.is_up()),
            Err(BackendError::NotFound(_)) if state.kind == ComputerKind::Linked => Ok(false),
            Err(error) => Err(gone(target)(error)),
        }
    }

    /// Changes computer `name`'s size by `resize`, refused when `expected` names another
    /// computer or `revision` is not the size's revision now. A running computer takes it as
    /// `policy` says. Records the size the backend then has before it answers, whatever it
    /// answers.
    pub async fn resize(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        revision: Option<u64>,
        resize: Resize,
        policy: ResizePolicy,
    ) -> Result<Computer, RegistryError> {
        self.not_creating(name)?;
        let _in_use = self.in_use(name);
        let lifecycle = self.lifecycle.lock().await;
        let (record, _lease) = self.lease(name, expected).await?;
        let settings = decode(&record)?;
        if revision.is_some_and(|revision| revision != settings.revision) {
            return Err(RegistryError::SizeChanged {
                name: name.to_owned(),
                size: settings.size(),
            });
        }
        let resize = self.size_changes(name, &settings, resize)?;
        let state = self.ready(&record).await?;
        let target = runtime(&record, &state);
        let running = self.running_for_size(&target, &state).await?;
        if state.kind == ComputerKind::Disposable && (!running || policy != ResizePolicy::Now) {
            return Err(RegistryError::Invalid(LIVE_ONLY.to_owned()));
        }
        if state.kind == ComputerKind::Linked {
            if !running {
                let wanted = resize.applied_to(&settings.size());
                self.store_size(&record, settings, wanted).await?;
                return self.get(name).await;
            }
            if policy == ResizePolicy::Restart {
                return Err(RegistryError::Invalid(RESET_REQUIRED.to_owned()));
            }
        }
        let mut boot = None;
        let resized = match (running, policy) {
            (false, _) | (true, ResizePolicy::NextStart) => self
                .backend
                .save_size(&target, &resize)
                .await
                .map_err(gone(name)),
            (true, ResizePolicy::Now) => self.resize_live(&target, &resize).await,
            (true, ResizePolicy::Restart) if volatile_desktop(&settings) => {
                self.backend.save_size(&target, &resize).await?;
                let saved = self.backend.size(&target).await?;
                self.store_size(&record, settings, saved).await?;
                self.stop_private(&record, &state).await?;
                let current = self.expected(name, Some(&record.id)).await?;
                self.start_private(
                    &current,
                    &self.lifecycle(record.id).await?,
                    None,
                    BootPurpose::Normal,
                )
                .await?;
                return self.get(name).await;
            }
            (true, ResizePolicy::Restart) => {
                self.restart_resized(&record, &settings, &resize, &mut boot)
                    .await
            }
        };
        let recorded = match self.backend.size(&target).await {
            Ok(size) => self.store_size(&record, settings, size).await,
            Err(error) => Err(gone(name)(error)),
        };
        drop(lifecycle);
        if let Some(boot) = boot {
            self.boot(boot).await;
        }
        resized?;
        recorded?;
        self.get(name).await
    }

    async fn resize_live(&self, name: &str, resize: &Resize) -> Result<(), RegistryError> {
        let plan = self
            .backend
            .plan_resize(name, resize)
            .await
            .map_err(gone(name))?;
        if let Some(conflict) = plan.conflicts.into_iter().next() {
            return Err(RegistryError::Invalid(conflict));
        }
        if plan
            .effects
            .iter()
            .any(|(_, effect)| *effect != ResizeEffect::Now)
        {
            return Err(RegistryError::NeedsRestart(name.to_owned()));
        }
        self.backend
            .resize_live(name, resize)
            .await
            .map_err(gone(name))
    }

    /// Saves `resize` for the next start of running computer `record`, then stops and starts
    /// it. When the start fails, saves its old CPUs and memory back and starts it again, unless
    /// its size changed meanwhile. Sets `boot` to its desktop's boot once it runs.
    async fn restart_resized(
        &self,
        record: &ComputerRecord,
        settings: &ComputerSettings,
        resize: &Resize,
        boot: &mut Option<Boot>,
    ) -> Result<(), RegistryError> {
        let name = record.name.as_str();
        let before = settings.size();
        let wanted = resize.applied_to(&before);
        self.backend
            .save_size(name, resize)
            .await
            .map_err(gone(name))?;
        self.backend.stop(name).await.map_err(gone(name))?;
        self.forget_desktop(record.id);
        let desktop = settings.capabilities.vnc_port.zip(record.desktop_port);
        let _capacity = self.ensure_capacity().await?;
        let error = match self
            .start_independent(record, desktop, BootPurpose::Normal)
            .await
        {
            Ok(moved) => {
                *boot = self.begin_boot(record.id, name, settings, moved.or(record.desktop_port));
                return Ok(());
            }
            Err(RegistryError::Backend(error)) => error,
            Err(error) => return Err(error),
        };
        tracing::warn!(computer = %name, %error, "the computer did not start with its new size");
        let now = self.backend.size(name).await.map_err(gone(name))?;
        if now != wanted {
            return Err(RegistryError::ChangedWhileRestarting {
                name: name.to_owned(),
                size: now,
            });
        }
        let back = Resize {
            cpus: (before.cpus != wanted.cpus).then_some(before.cpus),
            memory_mib: (before.memory_mib != wanted.memory_mib).then_some(before.memory_mib),
            disk_gib: None,
        };
        let restored = match back.is_empty() {
            true => Ok(()),
            false => self.backend.save_size(name, &back).await,
        };
        let restarted = match restored {
            Ok(()) => self
                .start_independent(record, desktop, BootPurpose::Normal)
                .await
                .map_err(|error| match error {
                    RegistryError::Backend(error) => error,
                    other => BackendError::Runtime(other.to_string()),
                }),
            Err(restore) => Err(restore),
        };
        match restarted {
            Ok(moved) => {
                *boot = self.begin_boot(record.id, name, settings, moved.or(record.desktop_port));
                Err(RegistryError::RolledBack {
                    name: name.to_owned(),
                    size: back.applied_to(&wanted),
                    error,
                })
            }
            Err(again) => {
                tracing::warn!(computer = %name, error = %again, "the computer did not start with its old size either");
                Err(RegistryError::RestartFailed {
                    name: name.to_owned(),
                    error,
                })
            }
        }
    }

    /// Records the size the backend now saves for computer `record`, `settings` its settings
    /// then, counting a change in its revision. Refused when another process changed its
    /// record meanwhile.
    async fn store_size(
        &self,
        record: &ComputerRecord,
        mut settings: ComputerSettings,
        size: Size,
    ) -> Result<(), RegistryError> {
        let name = record.name.as_str();
        if size == settings.size() {
            return Ok(());
        }
        settings.cpus = size.cpus;
        settings.memory_mib = size.memory_mib;
        settings.disk_gib = size.disk_gib;
        settings.revision += 1;
        let encoded = encode(name, &settings)?;
        let (owned, id, read) = (name.to_owned(), record.id, record.settings.clone());
        let replaced = self
            .with_store(move |store| store.set_settings_if(&owned, id, &read, &encoded))
            .await?;
        if replaced {
            return Ok(());
        }
        let now = decode(&self.expected(name, Some(&record.id)).await?)?;
        Err(RegistryError::SizeChanged {
            name: name.to_owned(),
            size: now.size(),
        })
    }

    /// Saves `settings` for computer `record`. Refused when another process changed its record
    /// meanwhile.
    pub(super) async fn replace_settings(
        &self,
        record: &ComputerRecord,
        settings: &ComputerSettings,
    ) -> Result<(), RegistryError> {
        let encoded = encode(&record.name, settings)?;
        let (name, id, read) = (record.name.clone(), record.id, record.settings.clone());
        if self
            .with_store(move |store| store.set_settings_if(&name, id, &read, &encoded))
            .await?
        {
            Ok(())
        } else {
            Err(LifecycleError::Changed(SETTINGS).into())
        }
    }

    /// The end of the output the computer's commands wrote, at most `max_bytes`.
    pub async fn logs(&self, name: &str, max_bytes: usize) -> Result<LogTail, RegistryError> {
        let record = self.record(name).await?;
        let target = runtime(&record, &self.ready(&record).await?);
        self.backend
            .logs(&target, max_bytes)
            .await
            .map_err(gone(name))
    }

    /// Marks the computer used now, which the idle stop reads.
    pub async fn touch(&self, name: &str) -> Result<(), RegistryError> {
        let name = name.to_owned();
        self.with_store(move |store| store.touch(&name, now_millis()))
            .await
    }

    /// Runs a command, as the image's user in their home when the image names one and the
    /// spec does not.
    pub async fn exec(
        &self,
        name: &str,
        spec: ExecSpec,
        expected: Option<&ComputerId>,
    ) -> Result<Box<dyn ExecRun>, RegistryError> {
        self.exec_at(name, spec, expected, None).await
    }

    pub async fn exec_at(
        &self,
        name: &str,
        mut spec: ExecSpec,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<Box<dyn ExecRun>, RegistryError> {
        let in_use = self.in_use(name);
        let _removal = self.removal.read().await;
        let (target, _guard) = self
            .prepare(name, &mut spec.process, expected, boot, false)
            .await?;
        let run = self
            .backend
            .exec(&target, &spec)
            .await
            .map_err(gone(name))?;
        Ok(Box::new(BusyRun {
            run,
            _in_use: in_use,
        }))
    }

    pub async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
        expected: Option<&ComputerId>,
    ) -> Result<FileSlice, RegistryError> {
        self.read_file_at(name, path, read, expected, None).await
    }

    pub async fn read_file_at(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<FileSlice, RegistryError> {
        let _in_use = self.in_use(name);
        let _removal = self.removal.read().await;
        let (target, user, _guard) = self.file_target(name, expected, boot).await?;
        self.backend
            .read_file(&target, path, read, user.as_deref())
            .await
            .map_err(gone(name))
    }

    pub async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        self.write_file_at(name, path, contents, expected, None)
            .await
    }

    pub async fn write_file_at(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<(), RegistryError> {
        let _in_use = self.in_use(name);
        let _removal = self.removal.read().await;
        let (target, user, _guard) = self.file_target(name, expected, boot).await?;
        self.backend
            .write_file(&target, path, contents, user.as_deref())
            .await
            .map_err(gone(name))
    }

    /// The runtime that holds computer `name`'s files and the image user who reads and writes
    /// them, as its commands run.
    async fn file_target(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
    ) -> Result<(String, Option<String>, Option<OperationLock>), RegistryError> {
        let (record, guard) = self.access(name, expected).await?;
        let state = self.ready_at(&record, boot).await?;
        let user = decode(&record)?.capabilities.user;
        Ok((runtime(&record, &state), user, guard))
    }

    /// Starts a terminal job, with the same user defaults as [`Computers::exec`].
    pub async fn start_pty(
        &self,
        name: &str,
        spec: PtySpec,
        expected: Option<&ComputerId>,
    ) -> Result<PtyJob, RegistryError> {
        self.start_pty_at(name, spec, expected, None, false).await
    }

    pub async fn start_pty_at(
        &self,
        name: &str,
        mut spec: PtySpec,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
        admin: bool,
    ) -> Result<PtyJob, RegistryError> {
        let _in_use = self.in_use(name);
        let _removal = self.removal.read().await;
        let (target, _guard) = self
            .prepare(name, &mut spec.process, expected, boot, admin)
            .await?;
        self.backend
            .start_pty(&target, &spec)
            .await
            .map_err(gone(name))
    }

    async fn prepare(
        &self,
        name: &str,
        process: &mut ProcessSpec,
        expected: Option<&ComputerId>,
        boot: Option<u64>,
        admin: bool,
    ) -> Result<(String, Option<OperationLock>), RegistryError> {
        let (record, guard) = self.access(name, expected).await?;
        let state = self.ready_at(&record, boot).await?;
        let settings = decode(&record)?;
        if admin {
            if state.kind != ComputerKind::Draft || expected.is_none() || boot.is_none() {
                return Err(RegistryError::Invalid(
                    "open the administrator terminal on a running template draft".to_owned(),
                ));
            }
            process.user = Some(ROOT_USER.to_owned());
            process.cwd = Some(GUEST_ROOT.to_owned());
        } else if process.user.is_none() || settings.admin.restricts(state.kind) {
            settings.admin.check(&settings.capabilities)?;
            self.ensure_admin(&runtime(&record, &state), &state, &settings)
                .await?;
            if let Some(home) = settings.home() {
                process.cwd.get_or_insert(home);
            }
            process.user = settings.capabilities.user;
        }
        self.touch(name).await?;
        Ok((runtime(&record, &state), guard))
    }

    /// Reads what the pulled image declares. An image the backend cannot describe still runs,
    /// with terminals and commands only.
    async fn record_image(
        &self,
        name: &str,
        reference: &str,
        mut settings: ComputerSettings,
    ) -> Result<ComputerSettings, RegistryError> {
        let image = match self.backend.inspect_image(reference).await {
            Ok(image) => image,
            Err(error) => {
                tracing::warn!(computer = %name, image = %reference, %error, "the computer's image labels are unreadable");
                return Ok(settings);
            }
        };
        settings.capabilities = ImageCapabilities::from_labels(&image.labels);
        if settings.capabilities.has_desktop() {
            settings.desktop_command = image.command;
        }
        let encoded = encode(name, &settings)?;
        let name = name.to_owned();
        self.with_store(move |store| {
            store.set_settings(&name, &encoded)?;
            match image.digest {
                Some(digest) => store.set_image_digest(&name, &digest),
                None => Ok(()),
            }
        })
        .await?;
        Ok(settings)
    }

    /// Refuses another running computer past `[computers] max_running`. Returns the backend's
    /// capacity lock, which the caller holds until the computer it starts runs, so a start in
    /// another process waits to count it.
    async fn ensure_capacity(&self) -> Result<Option<File>, RegistryError> {
        self.capacity_after_stop(None).await
    }

    async fn capacity_after_stop(
        &self,
        stopping: Option<&str>,
    ) -> Result<Option<File>, RegistryError> {
        let capacity = match self.backend.capacity_lock() {
            Some(path) => Some(lock_capacity(path.to_owned()).await?),
            None => None,
        };
        self.check_capacity(stopping).await?;
        Ok(capacity)
    }

    /// Refuses when `[computers] max_running` computers run, without the lock that keeps it, so
    /// a create waiting for another refuses before it is recorded.
    async fn check_capacity(&self, stopping: Option<&str>) -> Result<(), RegistryError> {
        let max = self.config.max_running;
        let running: Vec<String> = self
            .backend
            .list()
            .await?
            .into_iter()
            .filter(|info| info.state.is_up() && Some(info.name.as_str()) != stopping)
            .map(|info| info.name)
            .collect();
        if running.len() >= usize::try_from(max).unwrap_or(usize::MAX) {
            return Err(RegistryError::TooManyRunning { max, running });
        }
        Ok(())
    }

    async fn operation_lock(
        &self,
        id: ComputerId,
        name: &str,
    ) -> Result<Option<OperationLock>, RegistryError> {
        self.lock_computer(id, name, true).await
    }

    async fn lock_computer(
        &self,
        id: ComputerId,
        name: &str,
        exclusive: bool,
    ) -> Result<Option<OperationLock>, RegistryError> {
        let Some(capacity) = self.backend.capacity_lock() else {
            return Ok(None);
        };
        let path = capacity.with_file_name(format!("{id}.lock"));
        Self::lock_path(path, name, exclusive).await.map(Some)
    }

    async fn work_lock(
        &self,
        id: ComputerId,
        name: &str,
        exclusive: bool,
    ) -> Result<OperationLock, RegistryError> {
        let path = self.work_locks.join(format!("{id}.work.lock"));
        Self::lock_path(path, name, exclusive).await
    }

    async fn lock_path(
        path: PathBuf,
        name: &str,
        exclusive: bool,
    ) -> Result<OperationLock, RegistryError> {
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let failed = |source| RegistryError::OperationLock {
                name: name.clone(),
                source,
            };
            let file = File::options()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(CAPACITY_LOCK_MODE)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
                .map_err(failed)?;
            let locked = if exclusive {
                file.try_lock()
            } else {
                file.try_lock_shared()
            };
            match locked {
                Ok(()) if file.metadata().map_err(failed)?.nlink() == 1 => Ok(OperationLock {
                    _held: file,
                    unlink: exclusive.then_some(path),
                }),
                Ok(()) | Err(TryLockError::WouldBlock) => Err(RegistryError::Busy(name)),
                Err(TryLockError::Error(source)) => Err(failed(source)),
            }
        })
        .await
        .map_err(|error| RegistryError::Task(error.to_string()))?
    }

    async fn lease(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<(ComputerRecord, Option<OperationLock>), RegistryError> {
        let held = self.lock_expected(name, expected, true).await?;
        if transfer::fenced(&self.lifecycle(held.0.id).await?) {
            return Err(RegistryError::Busy(name.to_owned()));
        }
        Ok(held)
    }

    async fn access(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<(ComputerRecord, Option<OperationLock>), RegistryError> {
        self.lock_expected(name, expected, false).await
    }

    pub async fn reviewed_access(
        &self,
        computer: &Computer,
        revision: u64,
    ) -> Result<ReviewedAccess, RegistryError> {
        let id = computer.record.id;
        let (record, lock) = self.access(&computer.record.name, Some(&id)).await?;
        let state = self
            .ready_at(&record, Some(computer.lifecycle.boot))
            .await?;
        if state.firewall_revision != revision {
            return Err(LifecycleError::Changed(network::FIREWALL).into());
        }
        Ok(ReviewedAccess { _lock: lock })
    }

    async fn lock_expected(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
        exclusive: bool,
    ) -> Result<(ComputerRecord, Option<OperationLock>), RegistryError> {
        let record = self.expected(name, expected).await?;
        let lock = self.lock_computer(record.id, name, exclusive).await?;
        if lock.is_none() {
            return Ok((record, None));
        }
        Ok((self.expected(name, Some(&record.id)).await?, lock))
    }

    /// The record of computer `name`, refused when `expected` names another computer: the one
    /// a caller resolved the name to was removed and another took the name.
    async fn expected(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<ComputerRecord, RegistryError> {
        self.not_creating(name)?;
        let record = self.record(name).await?;
        match expected.is_none_or(|expected| *expected == record.id) {
            true => Ok(record),
            false => Err(RegistryError::Replaced(name.to_owned())),
        }
    }

    async fn record(&self, name: &str) -> Result<ComputerRecord, RegistryError> {
        let name = name.to_owned();
        self.with_store(move |store| store.get(&name)?.ok_or(ComputerStoreError::Unknown(name)))
            .await
    }

    /// Runs database work off the async executor.
    async fn with_store<T: Send + 'static, E: Into<RegistryError> + Send + 'static>(
        &self,
        work: impl FnOnce(&mut ComputerStore) -> Result<T, E> + Send + 'static,
    ) -> Result<T, RegistryError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            work(&mut store.lock().unwrap_or_else(PoisonError::into_inner))
        })
        .await
        .map_err(|error| RegistryError::Task(error.to_string()))?
        .map_err(Into::into)
    }
}

fn create_spec(
    name: &str,
    image: &str,
    settings: &ComputerSettings,
    config: &ComputersConfig,
) -> Result<CreateSpec, RegistryError> {
    let cpus = check_size(&settings.size(), config)?;
    Ok(CreateSpec {
        name: name.to_owned(),
        image: image.to_owned(),
        cpus,
        memory_mib: settings.memory_mib,
        disk_gib: settings.disk_gib,
        firewall: (settings.network == ComputerNetwork::Public).then(Policy::internet),
        ports: Vec::new(),
        env: Vec::new(),
        files: Vec::new(),
    })
}

/// The largest size `[computers]` allows a computer.
pub fn size_limits(config: &ComputersConfig) -> Size {
    Size {
        cpus: config.max_cpus,
        memory_mib: config.max_memory_mib,
        disk_gib: config.max_disk_gib,
    }
}

/// Refuses a size outside the `[computers]` limits, and answers its CPUs.
fn check_size(size: &Size, config: &ComputersConfig) -> Result<u8, RegistryError> {
    let cpus = u8::try_from(size.cpus)
        .ok()
        .filter(|cpus| (1..=config.max_cpus).contains(&u32::from(*cpus)))
        .ok_or_else(|| {
            RegistryError::Invalid(format!(
                "a computer has 1 to {} CPUs (`[computers] {MAX_CPUS_KEY}`), not {}",
                config.max_cpus, size.cpus
            ))
        })?;
    if size.memory_mib == 0 || size.disk_gib == 0 {
        return Err(RegistryError::Invalid(NO_MEMORY_OR_DISK.to_owned()));
    }
    if size.memory_mib > config.max_memory_mib {
        return Err(RegistryError::Invalid(format!(
            "a computer has at most {} MiB of memory (`[computers] {MAX_MEMORY_KEY}`), not {}",
            config.max_memory_mib, size.memory_mib
        )));
    }
    if size.disk_gib > config.max_disk_gib {
        return Err(RegistryError::Invalid(format!(
            "a computer has at most {} GiB of disk (`[computers] {MAX_DISK_KEY}`), not {}",
            config.max_disk_gib, size.disk_gib
        )));
    }
    Ok(cpus)
}

/// The fields of `resize` that change computer `name`'s size `from`, refused when the size
/// it asks for is outside the limits, its disk would shrink, or nothing changes.
fn changes(
    name: &str,
    from: &Size,
    resize: Resize,
    config: &ComputersConfig,
) -> Result<Resize, RegistryError> {
    let wanted = resize.applied_to(from);
    check_size(&wanted, config)?;
    if wanted.disk_gib < from.disk_gib {
        return Err(RegistryError::Invalid(format!(
            "a computer's disk only grows, and `{name}` has {} GiB. To get a smaller one, create a new computer",
            from.disk_gib
        )));
    }
    let changed = Resize {
        cpus: resize.cpus.filter(|cpus| *cpus != from.cpus),
        memory_mib: resize
            .memory_mib
            .filter(|memory| *memory != from.memory_mib),
        disk_gib: resize.disk_gib.filter(|disk| *disk != from.disk_gib),
    };
    match changed.is_empty() {
        true => Err(RegistryError::Invalid(NOTHING_TO_CHANGE.to_owned())),
        false => Ok(changed),
    }
}

/// What `work` answers, `None` once `cancel` gives up first.
async fn until_cancelled<T>(cancel: &Cancel, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        done = work => Some(done),
    }
}

/// Waits for the capacity lock at `path`, off the async executor.
async fn lock_capacity(path: PathBuf) -> Result<File, RegistryError> {
    tokio::task::spawn_blocking(move || {
        let locked = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(CAPACITY_LOCK_MODE)
            .open(&path)
            .and_then(|file| file.lock().map(|()| file));
        locked.map_err(|source| RegistryError::CapacityLock { path, source })
    })
    .await
    .map_err(|error| RegistryError::Task(error.to_string()))?
}

fn free_loopback_port() -> Result<u16, RegistryError> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map_err(RegistryError::DesktopPort)?
        .port())
}

/// Whether another process holds loopback `port`.
fn port_taken(port: u16) -> bool {
    matches!(
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)),
        Err(error) if error.kind() == ErrorKind::AddrInUse
    )
}

/// A new desktop's password file, removed unless the create that wrote it kept it.
#[derive(Default)]
struct NewPassword(Option<PathBuf>);

impl NewPassword {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for NewPassword {
    fn drop(&mut self) {
        if let Some(file) = self.0.take()
            && let Err(error) = remove_file(&file)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(%error, "a failed computer kept its desktop password");
        }
    }
}

/// What a desktop's start command did, told in byte counts so none of the guest's output reaches
/// a log.
#[derive(Debug, Default)]
struct Launch {
    code: Option<i32>,
    stdout_bytes: usize,
    stderr_bytes: usize,
    /// Why the command was killed before it ended.
    cut: Option<&'static str>,
}

/// Starts `boot`'s desktop command, detached, and returns why it failed in fixed words.
async fn launch_desktop(backend: &dyn ComputerBackend, boot: &Boot) -> Result<(), String> {
    let mut argv: Vec<String> = [BOOT_SHELL, SHELL_SCRIPT_FLAG, DETACH_SCRIPT, DETACH_ARGV0]
        .map(str::to_owned)
        .into();
    argv.extend(boot.command.iter().cloned());
    let spec = ExecSpec {
        command: Command::Argv(argv),
        process: ProcessSpec {
            cwd: Some(GUEST_ROOT.to_owned()),
            env: Vec::new(),
            user: Some(ROOT_USER.to_owned()),
        },
        timeout: Some(DESKTOP_BOOT_TIMEOUT),
    };
    let mut run = match timeout(DESKTOP_LAUNCH_WAIT, backend.exec(&boot.name, &spec)).await {
        Ok(Ok(run)) => run,
        Ok(Err(error)) => {
            tracing::warn!(computer = %boot.name, kind = error.kind(), "the computer's desktop did not start");
            return Err(format!(
                "its start command could not run ({})",
                error.kind()
            ));
        }
        Err(_) => {
            tracing::warn!(computer = %boot.name, "the computer's desktop did not start in time");
            return Err(LAUNCH_TIMED_OUT.to_owned());
        }
    };
    let launch = launch(run.as_mut()).await;
    if let Launch {
        code: Some(0),
        cut: None,
        ..
    } = launch
    {
        return Ok(());
    }
    tracing::warn!(
        computer = %boot.name,
        code = ?launch.code,
        stdout_bytes = launch.stdout_bytes,
        stderr_bytes = launch.stderr_bytes,
        cut = ?launch.cut,
        "the computer's desktop did not start"
    );
    Err(match launch.code {
        Some(code) => format!("its start command exited with code {code}"),
        None => KILLED_START.to_owned(),
    })
}

/// Runs a desktop's start command to its end, killing it once it wrote more than
/// [`MAX_BOOT_OUTPUT`], ran past [`DESKTOP_BOOT_TIMEOUT`], or its output stream failed.
async fn launch(run: &mut dyn ExecRun) -> Launch {
    let mut launch = Launch::default();
    let drained = timeout(DESKTOP_BOOT_TIMEOUT, async {
        while let Some(event) = run.next().await? {
            match event {
                ExecEvent::Stdout(chunk) => launch.stdout_bytes += chunk.len(),
                ExecEvent::Stderr(chunk) => launch.stderr_bytes += chunk.len(),
                ExecEvent::Exited(code) => launch.code = Some(code),
            }
            if launch.stdout_bytes + launch.stderr_bytes > MAX_BOOT_OUTPUT {
                return Ok(Some(TOO_MUCH_OUTPUT));
            }
        }
        Ok::<_, BackendError>(None)
    })
    .await;
    launch.cut = match drained {
        Ok(Ok(cut)) => cut,
        Ok(Err(_)) => Some(STREAM_FAILED),
        Err(_) => Some(RAN_TOO_LONG),
    };
    if launch.cut.is_some() {
        launch.code = None;
        match timeout(KILL_WAIT, run.kill()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    kind = error.kind(),
                    "a desktop start command was not killed"
                );
            }
            Err(_) => tracing::warn!("killing a desktop start command timed out"),
        }
    }
    launch
}

/// Waits for the desktop on host `port` to greet, then records it ready, or failed once `wait`
/// passed, unless a later boot of the computer took over.
async fn await_desktop(
    states: Arc<DesktopStates>,
    computer: ComputerId,
    boot: u64,
    port: u16,
    wait: Duration,
) {
    let probe = async {
        loop {
            match rfb::greets(port).await {
                Ok(()) => break DesktopState::Ready,
                Err(error @ DesktopError::Squatted(_)) => {
                    break DesktopState::Failed(error.to_string());
                }
                Err(_) => sleep(READY_POLL).await,
            }
        }
    };
    let state = timeout(wait, probe)
        .await
        .unwrap_or_else(|_| DesktopState::Failed(NO_GREETING.to_owned()));
    states.send_if_modified(|states| match states.get_mut(&computer) {
        Some(readiness) if readiness.0 == boot => {
            readiness.1 = state;
            true
        }
        _ => false,
    });
}

/// Refuses what no registry could pull before the backend sees it.
fn validate_image(reference: &str) -> Result<(), RegistryError> {
    if reference.trim().is_empty() {
        return Err(RegistryError::Invalid(NO_IMAGE.to_owned()));
    }
    if reference.len() > MAX_IMAGE_REF_BYTES {
        return Err(RegistryError::Invalid(format!(
            "an image reference has at most {MAX_IMAGE_REF_BYTES} bytes"
        )));
    }
    reference.parse::<Reference>().map(drop).map_err(|error| {
        RegistryError::Invalid(format!("`{reference}` is not an image reference: {error}"))
    })
}

fn encode(name: &str, settings: &ComputerSettings) -> Result<String, RegistryError> {
    serde_json::to_string(settings).map_err(|source| RegistryError::Settings {
        name: name.to_owned(),
        source,
    })
}

fn decode(record: &ComputerRecord) -> Result<ComputerSettings, RegistryError> {
    serde_json::from_str(&record.settings).map_err(|source| RegistryError::Settings {
        name: record.name.clone(),
        source,
    })
}

/// A backend that lost a recorded computer reports it missing rather than unknown.
fn gone(name: &str) -> impl FnOnce(BackendError) -> RegistryError + '_ {
    move |error| match error {
        BackendError::NotFound(_) => RegistryError::Missing(name.to_owned()),
        other => RegistryError::Backend(other),
    }
}

#[cfg(test)]
mod tests {
    mod firewall;
    mod update;

    use std::collections::BTreeMap;
    use std::fs::{File, read_dir};
    use std::future::{Future, pending};
    use std::io::{self, Read};
    use std::net::{Ipv4Addr, TcpListener as StdListener};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;
    use std::time::UNIX_EPOCH;

    use bytes::Bytes;
    use caudra_config::ComputersConfig;
    use caudra_config::computers::ComputerNetwork;
    use caudra_storage::StateDir;
    use caudra_storage::auth::now_millis;
    use caudra_storage::computers::{
        Claim, ComputerKind, ComputerStore, ComputerStoreError, Intent, SystemId,
    };
    use caudra_storage::id::{ComputerId, NodeId, SpaceId};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{Access, GENERAL, ItemKind};
    use futures_util::{StreamExt, stream};
    use rusqlite::Connection;
    use serde_json::{from_value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use super::transfer::{ENROLLED, ExportClaim, ExportSource, Kind, MISMATCH};
    use super::{
        AdminAccess, BOOT_SHELL, Computer, ComputerSettings, Computers, CreateRequest,
        DEFAULT_LIFETIME_MINUTES, DETACH_ARGV0, DETACH_SCRIPT, DesktopState, DisposableRequest,
        DisposableSource, DraftRequest, KILLED_START, LinkedRequest, MAX_BOOT_OUTPUT, MAX_CPUS_KEY,
        MAX_DISK_KEY, MAX_IMAGE_REF_BYTES, MAX_MEMORY_KEY, MAX_PROJECT_BYTES, NewNode, Opened,
        PORT_MOVES, ROOT_USER, RegistryError, ResizePolicy, SHELL_SCRIPT_FLAG, USER_CREATOR,
        VNC_PASSWORD_FILE_ENV, VNC_PASSWORD_GUEST_PATH, admin, restrict_spec, runtime,
    };
    use crate::archive::write_test_images;
    use crate::backend::{
        BackendError, Cancel, Command, ComputerBackend, ComputerState, CreateSpec, END_SHELL,
        ExecEvent, ExecSpec, FileRead, FreshSource, ImageInfo, ProcessSpec, PtyEvent, PtySize,
        PtySpec, PublishedPort, Resize, ResizeEffect, Size, SizeField, collect,
    };
    use crate::catalog::{
        Availability, Catalog, CatalogImage, MEMORY_LABEL, USER_LABEL, VNC_LABEL,
    };
    use crate::desktop::DesktopError;
    use crate::fake::{
        CannedExec, FAILED_CREATE, FAILED_MOVE, FAKE_MACHINE_CPUS, FAKE_MACHINE_MEMORY_MIB,
        FakeBackend, UNKNOWN_COMMAND_EXIT, UNKNOWN_COMMAND_STDERR,
    };
    use crate::firewall::Policy;
    use crate::name::NameError;
    use crate::progress::{Phase, Progress};

    const NODE_ARCHIVE: [u8; 32] = [7; 32];
    const NAME: &str = "web-test";
    const OTHER: &str = "other";
    const IMAGE: &str = "ubuntu:24.04";
    const ARCHIVE: &str = "other.tar";
    const ARCHIVE_TITLE: &str = "Other";
    /// Of the same repository as [`IMAGE`], under another tag.
    const SAME_REPOSITORY: &str = "ubuntu:local";
    const ANOTHER_REPOSITORY: &str = "me/other:1";
    const CATALOG_IMAGE: &str = "dev-ubuntu";
    const HOME_GIB: u32 = 2;
    const HOME_FILE: &str = "/home/ubuntu/owner";
    const ROOT_FILE: &str = "/etc/version";
    const FIRST: &[u8] = b"first";
    const SECOND: &[u8] = b"second";
    const DIGEST: &str = "sha256:0123";
    const PUBLISHED_DIGEST: &str =
        "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    const IMAGE_USER: &str = "ubuntu";
    const VNC_PORT: &str = "5901";
    const GUEST_VNC_PORT: u16 = 5901;
    const DISPLAY: &str = ":1";
    const IMAGE_HOME: &str = "/home/ubuntu";
    const STDOUT: &[u8] = b"out\n";
    const EXIT_CODE: i32 = 3;
    const REPLAY_BYTES: usize = 4096;
    const FIRST_INPUT: &[u8] = b"first\r";
    const SECOND_INPUT: &[u8] = b"second\r";
    const ROWS: u16 = 24;
    const COLS: u16 = 80;
    const SHELL: &str = "exec bash";
    const EMPTY_IMAGE: &str = " ";
    const MALFORMED_IMAGE: &str = "not an image";
    const LONG_IMAGE: &str = "a";
    const LONG_PROJECT: &str = "p";
    const DESKTOP_COMMAND: &str = "/usr/local/bin/start-desktop";
    const PASSWORDS_DIR: &str = "desktop-passwords";
    const DATABASE: &str = "caudra.db";
    const LONG_AGO_MS: u64 = 1_000;
    const CAPACITY_LOCK: &str = "capacity.lock";
    const CAPACITY_WAIT: Duration = Duration::from_millis(100);
    const REFUSE_SETTINGS: &str = "CREATE TRIGGER refuse_settings BEFORE UPDATE OF settings ON computers BEGIN SELECT RAISE(FAIL, 'refused'); END;";
    const UNREADABLE_SETTINGS: &str = "UPDATE computers SET settings = 'not settings';";
    const REFUSE_RELEASE: &str = "CREATE TRIGGER refuse_release BEFORE UPDATE OF intent ON computer_lifecycles WHEN NEW.intent IS NULL BEGIN SELECT RAISE(FAIL, 'refused'); END;";
    const ALLOW_RELEASE: &str = "DROP TRIGGER refuse_release;";
    const VNC_GREETING: &[u8] = b"RFB 003.008\n";
    const BOOT_CHUNK: usize = 4096;
    const STALL: Duration = Duration::from_secs(1);
    /// Far longer than an abort takes, so a hung abort fails the test instead of stalling it.
    const ABORT_WAIT: Duration = Duration::from_secs(30);
    const DEFAULT_CPUS: u32 = 2;
    const DEFAULT_MEMORY_MIB: u32 = 4096;
    const MAX_MEMORY_MIB: u32 = 256 * 1024;
    const DEFAULT_DISK_GIB: u32 = 16;
    /// Below [`DEFAULT_MEMORY_MIB`], and [`LABEL_MEMORY_MIB`] above it.
    const CATALOG_MEMORY_MIB: u32 = 2048;
    const LABEL_MEMORY_MIB: u32 = 8192;
    const DISK_ONLY_GROWS: &str = "disk only grows";
    const CPU_LIMIT: &str = "a computer has 1 to";
    /// A size limit low enough that `[computers]` sets it below its defaults.
    const LIMIT: u32 = 512;
    const SETTINGS_WITHOUT_REVISION: &str =
        r#"{"cpus":2,"memory_mib":4096,"disk_gib":16,"network":"public"}"#;

    struct Fixture {
        _state: TempDir,
        state: StateDir,
        backend: Arc<FakeBackend>,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let state = StateDir::from_path(temp.path().to_owned());
            Self {
                _state: temp,
                state,
                backend: Arc::new(FakeBackend::new()),
            }
        }

        async fn open_with(&self, config: ComputersConfig) -> Opened {
            let store = ComputerStore::open(&self.state).unwrap();
            let backend: Arc<dyn ComputerBackend> = self.backend.clone();
            let mut opened = Computers::open(store, backend, config).await.unwrap();
            opened.computers.secrets = Some(self.secrets());
            opened
        }

        async fn open(&self) -> Computers {
            self.open_with(ComputersConfig::default()).await.computers
        }

        fn secrets(&self) -> PathBuf {
            self.state.path().join(PASSWORDS_DIR)
        }

        fn passwords(&self) -> usize {
            std::fs::read_dir(self.secrets()).map_or(0, Iterator::count)
        }

        /// Runs `sql` on the database the store keeps its computers in.
        fn database(&self, sql: &str) {
            Connection::open(self.state.path().join(DATABASE))
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        }
    }

    impl Fixture {
        /// An archive in the state directory of images named by `references`.
        fn archive(&self, references: &[&str]) -> PathBuf {
            let path = self.state.path().join(ARCHIVE);
            let images: Vec<(&str, &str)> = references
                .iter()
                .map(|reference| (*reference, ARCHIVE_TITLE))
                .collect();
            write_test_images(&path, &images).unwrap();
            path
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    pub(super) fn space(state: &StateDir, name: &str) -> SpaceId {
        let database = SessionDatabase::open_state(state).unwrap();
        database.spaces().made(name)
    }

    pub(super) fn access(state: &StateDir, space: SpaceId, computer: ComputerId) -> Option<Access> {
        let database = SessionDatabase::open_state(state).unwrap();
        let tree = database.spaces().tree().unwrap();
        tree.access(space, ItemKind::Computer, &computer.to_string())
    }

    fn request(name: &str, image: &str) -> CreateRequest {
        CreateRequest {
            name: name.to_owned(),
            image: image.to_owned(),
            created_by: USER_CREATOR.to_owned(),
            ..CreateRequest::default()
        }
    }

    fn shell(script: &str) -> Command {
        Command::Shell(script.to_owned())
    }

    fn pty_spec() -> PtySpec {
        PtySpec {
            command: shell(SHELL),
            process: ProcessSpec::default(),
            size: PtySize {
                rows: ROWS,
                cols: COLS,
            },
        }
    }

    fn exec_spec(command: Command) -> ExecSpec {
        ExecSpec {
            command,
            process: ProcessSpec::default(),
            timeout: None,
        }
    }

    fn assert_unknown(result: Result<impl std::fmt::Debug, RegistryError>, name: &str) {
        match result {
            Err(RegistryError::Store(ComputerStoreError::Unknown(unknown))) => {
                assert_eq!(unknown, name)
            }
            other => panic!("expected `{name}` to be unknown, got {other:?}"),
        }
    }

    fn replaced(result: Result<(), RegistryError>) -> bool {
        matches!(result, Err(RegistryError::Replaced(name)) if name == NAME)
    }

    #[test]
    fn a_call_on_a_computer_since_replaced_is_refused() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let first = computers.create(request(NAME, IMAGE)).await.unwrap();
            let first = Some(&first.record.id);
            computers.remove(NAME, true, first).await.unwrap();
            let second = computers.create(request(NAME, IMAGE)).await.unwrap();

            assert!(replaced(computers.stop(NAME, first).await));
            assert!(replaced(computers.start(NAME, first).await));
            let ran = computers.exec(NAME, exec_spec(shell(SHELL)), first).await;
            assert!(replaced(ran.map(drop)));
            assert!(replaced(
                computers.remove(NAME, true, first).await.map(drop)
            ));
            computers.stop(NAME, Some(&second.record.id)).await.unwrap();
        });
    }

    #[test_case(true; "stop")]
    #[test_case(false; "remove")]
    fn another_registry_cannot_change_a_leased_computer(stop: bool) {
        let mut fixture = Fixture::new();
        let lock = fixture.state.path().join(CAPACITY_LOCK);
        fixture.backend = Arc::new(FakeBackend::with_capacity_lock(lock));
        block_on(async {
            let owner = fixture.open().await;
            let other = fixture.open().await;
            let id = owner.create(request(NAME, IMAGE)).await.unwrap().record.id;
            let (_, lease) = owner.lease(NAME, Some(&id)).await.unwrap();
            assert!(matches!(
                other.access(NAME, Some(&id)).await,
                Err(RegistryError::Busy(_))
            ));
            let refused = if stop {
                other.stop(NAME, None).await
            } else {
                other.remove(NAME, true, None).await.map(drop)
            };
            assert!(matches!(refused, Err(RegistryError::Busy(name)) if name == NAME));
            assert_eq!(
                other.get(NAME).await.unwrap().state,
                Some(ComputerState::Running)
            );
            other.create(request(OTHER, IMAGE)).await.unwrap();
            drop(lease);
            let (_, reader) = other.access(NAME, Some(&id)).await.unwrap();
            let (_, concurrent) = owner.access(NAME, Some(&id)).await.unwrap();
            drop(reader);
            assert!(matches!(
                other.stop(NAME, None).await,
                Err(RegistryError::Busy(_))
            ));
            drop(concurrent);
            other.stop(NAME, Some(&id)).await.unwrap();
            assert_eq!(owner.remove(NAME, false, Some(&id)).await.unwrap(), id);
        });
    }

    #[test]
    fn a_start_waits_for_another_process_at_max_running_then_counts_its_computer() {
        let mut fixture = Fixture::new();
        let lock = fixture.state.path().join(CAPACITY_LOCK);
        fixture.backend = Arc::new(FakeBackend::with_capacity_lock(lock.clone()));
        let one = ComputersConfig {
            max_running: 1,
            ..ComputersConfig::default()
        };
        block_on(async {
            let setup = fixture.open().await;
            for name in [NAME, OTHER] {
                setup.create(request(name, IMAGE)).await.unwrap();
                setup.stop(name, None).await.unwrap();
            }
            let computers = fixture.open_with(one).await.computers;
            let other_process = File::create(&lock).unwrap();
            other_process.lock().unwrap();

            let start = computers.start(NAME, None);
            tokio::pin!(start);
            let waited = timeout(CAPACITY_WAIT, &mut start).await.is_err();
            fixture.backend.start(OTHER).await.unwrap();
            drop(other_process);
            let started = start.await;

            assert!(waited);
            assert!(matches!(
                started,
                Err(RegistryError::TooManyRunning { max: 1, .. })
            ));
        });
    }

    /// What happened to a running computer since a listing found it unused since [`LONG_AGO_MS`].
    enum SinceListed {
        Nothing,
        ExecUnderWay,
        TerminalOpened,
        BusyElsewhere,
    }

    #[test_case(SinceListed::Nothing, true ; "nothing")]
    #[test_case(SinceListed::ExecUnderWay, false ; "an_exec_under_way")]
    #[test_case(SinceListed::TerminalOpened, false ; "a_terminal_opened")]
    #[test_case(SinceListed::BusyElsewhere, false ; "a_use_the_caller_sees")]
    fn the_idle_stop_reads_again_what_used_the_computer(since: SinceListed, stops: bool) {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let unused_long = format!("UPDATE computers SET used_ms = {LONG_AGO_MS};");
            fixture.database(&unused_long);
            let run = match since {
                SinceListed::ExecUnderWay => {
                    let run = computers.exec(NAME, exec_spec(shell(SHELL)), None).await;
                    fixture.database(&unused_long);
                    Some(run.unwrap())
                }
                SinceListed::TerminalOpened => {
                    computers.start_pty(NAME, pty_spec(), None).await.unwrap();
                    None
                }
                SinceListed::Nothing | SinceListed::BusyElsewhere => None,
            };
            let busy = matches!(since, SinceListed::BusyElsewhere);

            let stopped = computers
                .stop_if_idle(NAME, created.record.id, LONG_AGO_MS, || busy)
                .await
                .unwrap();

            drop(run);
            assert_eq!(stopped, stops);
            assert_eq!(
                computers
                    .get(NAME)
                    .await
                    .unwrap()
                    .state
                    .map(ComputerState::is_up),
                Some(!stops)
            );
        });
    }

    #[test]
    fn a_computer_runs_stops_starts_and_is_removed() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            assert_eq!(created.state, Some(ComputerState::Running));
            assert_eq!(created.record.created_by, USER_CREATOR);
            computers.stop(NAME, None).await.unwrap();
            assert_eq!(
                computers.get(NAME).await.unwrap().state,
                Some(ComputerState::Stopped)
            );
            computers.start(NAME, None).await.unwrap();
            assert_eq!(
                computers.get(NAME).await.unwrap().state,
                Some(ComputerState::Running)
            );
            assert!(matches!(
                computers.remove(NAME, false, None).await,
                Err(RegistryError::Running(name)) if name == NAME
            ));
            computers.remove(NAME, true, None).await.unwrap();
            assert_unknown(computers.get(NAME).await, NAME);
            assert!(fixture.backend.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_bad_name_is_refused_before_anything_is_recorded() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            assert!(matches!(
                computers.create(request("Web", IMAGE)).await,
                Err(RegistryError::Name(NameError::Character('W')))
            ));
            assert!(computers.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_catalog_id_starts_its_image_and_unset_settings_take_the_config_defaults() {
        let fixture = Fixture::new();
        let expected = Catalog::new(&[]).unwrap().resolve(CATALOG_IMAGE).reference;
        fixture.backend.add_image(&expected, ImageInfo::default());
        block_on(async {
            let computers = fixture.open().await;
            let request = CreateRequest {
                cpus: Some(1),
                ..request(NAME, CATALOG_IMAGE)
            };
            let created = computers.create(request).await.unwrap();
            let defaults = ComputersConfig::default();
            assert_eq!(fixture.backend.image_of(NAME), Some(expected.clone()));
            assert_eq!(created.record.image_ref, expected);
            assert_eq!(created.settings.image_id.as_deref(), Some(CATALOG_IMAGE));
            assert_eq!(created.settings.cpus, 1);
            assert_eq!(created.settings.memory_mib, defaults.memory_mib);
            assert_eq!(created.settings.disk_gib, defaults.disk_gib);
            assert_eq!(created.settings.network, defaults.network);
        });
    }

    #[test_case(None, false, false, Some(OTHER) ; "an_unpublished_image_not_on_this_machine")]
    #[test_case(None, true, false, None ; "an_unpublished_image_loaded_from_an_archive")]
    #[test_case(None, false, true, None ; "an_unpublished_image_with_an_archive_to_load")]
    #[test_case(Some(PUBLISHED_DIGEST), false, false, None ; "a_published_image")]
    fn a_catalog_image_starts_a_computer_unless_unavailable(
        digest: Option<&str>,
        loaded: bool,
        archive: bool,
        refused: Option<&str>,
    ) {
        let fixture = Fixture::new();
        let image = CatalogImage {
            id: OTHER.to_owned(),
            reference: IMAGE.to_owned(),
            digest: digest.map(str::to_owned),
            title: None,
            description: None,
            desktop: false,
            arch: Vec::new(),
            size_bytes: None,
            recommended_memory_mib: None,
            preview: false,
            configured: false,
        };
        if loaded {
            fixture
                .backend
                .add_image(&image.pull_reference(), ImageInfo::default());
        }
        if digest.is_some() {
            fixture
                .backend
                .add_remote_image(&image.pull_reference(), ImageInfo::default());
        }
        let archive = archive.then(|| fixture.archive(&[IMAGE]));
        block_on(async {
            let mut computers = fixture.open().await;
            computers.catalog = Catalog::of(vec![image.clone()]);
            let request = CreateRequest {
                archive,
                ..request(NAME, OTHER)
            };

            let created = computers.create(request).await;

            match refused {
                Some(id) => {
                    assert!(
                        matches!(created, Err(RegistryError::Unavailable(ref named)) if named == id)
                    );
                    assert!(fixture.backend.creates().is_empty());
                    assert!(computers.list().await.unwrap().is_empty());
                }
                None => {
                    assert!(created.is_ok(), "{created:?}");
                    assert_eq!(computers.availability(&image).await, Availability::Local);
                }
            }
        });
    }

    #[test_case(None, None, MAX_MEMORY_MIB, CATALOG_MEMORY_MIB, DEFAULT_MEMORY_MIB ; "the_catalogs_while_the_image_has_no_label")]
    #[test_case(Some(LABEL_MEMORY_MIB), None, MAX_MEMORY_MIB, LABEL_MEMORY_MIB, LABEL_MEMORY_MIB ; "the_images_own_label_wins")]
    #[test_case(Some(LABEL_MEMORY_MIB), Some(DEFAULT_MEMORY_MIB), MAX_MEMORY_MIB, LABEL_MEMORY_MIB, DEFAULT_MEMORY_MIB ; "a_chosen_size_wins")]
    #[test_case(Some(LABEL_MEMORY_MIB), None, DEFAULT_MEMORY_MIB + 1, LABEL_MEMORY_MIB, DEFAULT_MEMORY_MIB + 1 ; "no_more_than_the_most_allowed")]
    fn a_new_computer_gets_the_memory_its_image_recommends(
        label: Option<u32>,
        chosen: Option<u32>,
        max_memory_mib: u32,
        expected: u32,
        given: u32,
    ) {
        let fixture = Fixture::new();
        let image = CatalogImage {
            recommended_memory_mib: Some(CATALOG_MEMORY_MIB),
            ..pinned_image()
        };
        let labels = label
            .map(|mib| (MEMORY_LABEL.to_owned(), mib.to_string()))
            .into_iter()
            .collect();
        fixture.backend.add_image(
            &image.pull_reference(),
            ImageInfo {
                labels,
                ..ImageInfo::default()
            },
        );
        block_on(async {
            let config = ComputersConfig {
                max_memory_mib,
                ..ComputersConfig::default()
            };
            let mut computers = fixture.open_with(config).await.computers;
            computers.catalog = Catalog::of(vec![image.clone()]);

            let offered = computers.recommended_memory_mib(&image).await;
            let create = CreateRequest {
                memory_mib: chosen,
                ..request(NAME, OTHER)
            };
            let created = computers.create(create).await.unwrap();
            let resize = Resize {
                cpus: Some(DEFAULT_CPUS + 1),
                ..Resize::default()
            };
            let plan = computers.plan_resize(NAME, None, resize).await.unwrap();

            assert_eq!(offered, Some(expected));
            assert_eq!(created.settings.memory_mib, given);
            assert_eq!(created.recommended_memory_mib, Some(expected));
            assert_eq!(created.memory_warning().is_some(), given < expected);
            assert_eq!(plan.recommended_memory_mib, Some(expected));
        });
    }

    /// A VM of [`NAME`] the backend has without a record, as another program made it.
    fn foreign_vm() -> CreateSpec {
        CreateSpec {
            name: NAME.to_owned(),
            image: IMAGE.to_owned(),
            cpus: 1,
            memory_mib: DEFAULT_MEMORY_MIB,
            disk_gib: DEFAULT_DISK_GIB,
            firewall: Some(Policy::internet()),
            ports: Vec::new(),
            env: Vec::new(),
            files: Vec::new(),
        }
    }

    fn pinned_image() -> CatalogImage {
        CatalogImage {
            id: OTHER.to_owned(),
            reference: IMAGE.to_owned(),
            digest: Some(PUBLISHED_DIGEST.to_owned()),
            title: None,
            description: None,
            desktop: false,
            arch: Vec::new(),
            size_bytes: None,
            recommended_memory_mib: None,
            preview: false,
            configured: false,
        }
    }

    async fn draft(fixture: &Fixture) -> (Computers, ComputerId) {
        let mut computers = fixture.open().await;
        let mut image = pinned_image();
        image.id = CATALOG_IMAGE.to_owned();
        computers.catalog = Catalog::of(vec![image]);
        fixture.backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(PUBLISHED_DIGEST.to_owned()),
                labels: BTreeMap::from([(USER_LABEL.to_owned(), IMAGE_USER.to_owned())]),
                command: Vec::new(),
            },
        );
        let created = computers
            .new_template(DraftRequest {
                name: NAME.to_owned(),
                image: CATALOG_IMAGE.to_owned(),
                digest: PUBLISHED_DIGEST.to_owned(),
                size: size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB),
                home_gib: HOME_GIB,
            })
            .await
            .unwrap();
        (computers, created.record.id)
    }

    async fn preview(computers: &Computers, id: ComputerId, marker: &[u8]) -> (SystemId, Computer) {
        computers
            .write_file(NAME, ROOT_FILE, marker, Some(&id))
            .await
            .unwrap();
        computers.stop(NAME, Some(&id)).await.unwrap();
        let revision = computers.template(id).await.unwrap().revision;
        let system = computers.seal_template(id, revision).await.unwrap();
        let revision = computers.template(id).await.unwrap().revision;
        assert!(
            computers
                .publish_template(id, revision, system, String::new())
                .await
                .is_err()
        );
        let preview = computers
            .preview_template(id, revision, system)
            .await
            .unwrap();
        assert_eq!(preview.lifecycle.kind, ComputerKind::Disposable);
        (system, preview)
    }

    async fn publish(computers: &Computers, id: ComputerId, marker: &[u8]) -> u32 {
        let (system, preview) = preview(computers, id, marker).await;
        computers
            .remove(&preview.record.name, true, Some(&preview.record.id))
            .await
            .unwrap();
        let revision = computers.template(id).await.unwrap().revision;
        computers
            .publish_template(id, revision, system, String::new())
            .await
            .unwrap()
    }

    #[test_case(true; "corrupt_last_part")]
    #[test_case(false; "resume_after_reopen")]
    fn transfer_verifies_both_disks_before_install_and_expires_unclaimed_imports(corrupt: bool) {
        let source = Fixture::new();
        let target = Fixture::new();
        block_on(async {
            let (computers, computer) = draft(&source).await;
            let request = || ExportSource::Computer { computer };
            assert!(matches!(
                computers
                    .prepare_export(request(), Default::default())
                    .await,
                Err(RegistryError::Running(_))
            ));
            computers.stop(NAME, Some(&computer)).await.unwrap();
            let export = computers
                .prepare_export(request(), Default::default())
                .await
                .unwrap();
            assert_eq!(export.manifest.parts.len(), 2);
            let receiver = target.open().await;
            let id = receiver
                .prepare_import(export.manifest.clone(), None, None)
                .await
                .unwrap()
                .import;
            for (index, part) in export.manifest.parts.iter().enumerate() {
                let (mut file, _) = computers.export_part(export.export, &part.name).unwrap();
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                if corrupt && index == 1 {
                    bytes[0] ^= 1;
                }
                let body = stream::iter([Ok::<_, io::Error>(Bytes::from(bytes))]);
                receiver
                    .receive_part(id, &part.name, 0..part.size, part.size, body)
                    .await
                    .unwrap();
            }
            computers.delete_export(export.export).await.unwrap();
            drop(receiver);
            let receiver = target.open().await;
            let status = receiver.import_status(id).unwrap();
            for part in &export.manifest.parts {
                assert_eq!(status.received[&part.name], part.size);
            }
            let result = receiver.finish_import(id).await;
            if corrupt {
                assert_eq!(result.unwrap_err().to_string(), MISMATCH);
                assert!(target.backend.captures().is_empty());
            } else {
                let installed = result.unwrap();
                assert_eq!(installed.home, Some(id));
                target
                    .backend
                    .validate_capture(&installed.capture.unwrap())
                    .await
                    .unwrap();
                assert!(receiver.import_status(id).unwrap().verified);
                assert!(receiver.list().await.unwrap().is_empty());
            }
            drop(receiver);
            let path = target.backend.transfer_root().unwrap().join(id.to_string());
            for file in read_dir(&path).unwrap() {
                File::open(file.unwrap().path())
                    .unwrap()
                    .set_modified(UNIX_EPOCH)
                    .unwrap();
            }
            let reopened = target.open().await;
            assert!(reopened.import_status(id).is_err());
            assert!(!path.exists());
            assert!(target.backend.captures().is_empty());
            target
                .backend
                .create_home(&id.to_string(), HOME_GIB)
                .await
                .unwrap();
        });
    }

    #[test]
    fn transfer_distinguishes_template_versions_and_linked_homes() {
        let source = Fixture::new();
        block_on(async {
            let (computers, template) = draft(&source).await;
            let version = publish(&computers, template, FIRST).await;
            let linked = computers
                .new_linked(linked(template, version))
                .await
                .unwrap();
            let computer = linked.record.id;
            computers.stop(OTHER, Some(&computer)).await.unwrap();
            let home = computers
                .prepare_export(ExportSource::Computer { computer }, Default::default())
                .await
                .unwrap();
            assert!(matches!(home.manifest.kind, Kind::Linked));
            assert!(home.manifest.snapshot.is_none());
            assert_eq!(home.manifest.record["version"], version);
            computers.start(NAME, Some(&template)).await.unwrap();
            let version = publish(&computers, template, SECOND).await;
            let export = computers
                .prepare_export(
                    ExportSource::Template { template, version },
                    Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(export.manifest.parts.len(), 1);
            assert!(matches!(export.manifest.kind, Kind::Template));
            computers.delete_export(export.export).await.unwrap();
            assert_eq!(source.backend.captures().len(), 2);
        });
    }

    async fn running(computers: &Computers) -> bool {
        computers
            .get(NAME)
            .await
            .unwrap()
            .state
            .is_some_and(|state| state.is_up())
    }

    async fn claimed(computers: &Computers) -> ExportClaim {
        let source = computers
            .transfer_review()
            .await
            .unwrap()
            .computers
            .remove(0);
        let claim = ExportClaim {
            job: ComputerId::generate(),
            to: OTHER.to_owned(),
            source,
            moving: false,
        };
        computers.stop_for_export(&claim).await.unwrap();
        claim
    }

    #[test]
    fn a_review_sends_what_the_disks_hold_and_lets_it_grow_before_the_claim() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let source = computers
                .transfer_review()
                .await
                .unwrap()
                .computers
                .remove(0);
            assert!(source.send_bytes < source.size_bytes);
            computers
                .write_file(NAME, ROOT_FILE, SECOND, None)
                .await
                .unwrap();
            let grown = computers
                .transfer_review()
                .await
                .unwrap()
                .computers
                .remove(0);
            assert!(grown.send_bytes > source.send_bytes);
            let claim = ExportClaim {
                job: ComputerId::generate(),
                to: OTHER.to_owned(),
                source,
                moving: false,
            };
            computers.stop_for_export(&claim).await.unwrap();
        });
    }

    #[test_case(false; "copy")]
    #[test_case(true; "move")]
    fn an_enrolled_computer_can_be_copied_without_its_private_disks_but_not_moved(moving: bool) {
        let fixture = Fixture::new();
        fixture.backend.add_image(
            IMAGE,
            ImageInfo {
                labels: BTreeMap::from([(USER_LABEL.to_owned(), IMAGE_USER.to_owned())]),
                ..ImageInfo::default()
            },
        );
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let computer = created.record.id;
            let hub = NodeId::generate();
            ComputerStore::open(&fixture.state)
                .unwrap()
                .enroll_node(&created.lifecycle, hub, hub, NODE_ARCHIVE, now_millis())
                .unwrap();
            computers.stop(NAME, None).await.unwrap();
            computers.start(NAME, None).await.unwrap();
            assert_eq!(fixture.backend.node_disks(NAME), Some(computer));
            let source = computers
                .transfer_review()
                .await
                .unwrap()
                .computers
                .remove(0);
            assert!(source.enrolled);
            let claim = ExportClaim {
                job: ComputerId::generate(),
                to: OTHER.to_owned(),
                source,
                moving,
            };
            let stopped = computers.stop_for_export(&claim).await;
            if moving {
                assert_eq!(stopped.unwrap_err().to_string(), ENROLLED);
                assert!(running(&computers).await);
                return;
            }
            stopped.unwrap();
            let source = ExportSource::Computer { computer };
            computers
                .export_for_job(source, Default::default(), Some(claim.job), None)
                .await
                .unwrap();
            assert_eq!(fixture.backend.node_disks(NAME), None);
            computers.settle_export(&claim, false).await.unwrap();
            assert_eq!(fixture.backend.node_disks(NAME), Some(computer));
        });
    }

    #[test]
    fn a_repeated_settle_never_restarts_a_computer_its_user_stopped() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let claim = claimed(&computers).await;
            assert!(!running(&computers).await);
            computers.settle_export(&claim, false).await.unwrap();
            assert!(running(&computers).await);
            computers.stop(NAME, None).await.unwrap();
            computers.settle_export(&claim, false).await.unwrap();
            assert!(!running(&computers).await);
        });
    }

    /// Sends a copy of computer [`NAME`], which is in `space` on `source`, to `target`: the
    /// target's registry, the copy and the job. See [`sent`] for `told`.
    async fn received(
        source: &Fixture,
        target: &Fixture,
        space: Option<SpaceId>,
        told: bool,
    ) -> (Computers, ComputerId, Option<ComputerId>) {
        let computers = source.open().await;
        let placed = CreateRequest {
            space,
            ..request(NAME, IMAGE)
        };
        computers.create(placed).await.unwrap();
        let receiver = target.open().await;
        let (id, job) = sent(&computers, &receiver, told).await;
        (receiver, id, job)
    }

    /// Sends a copy of the only computer of `computers` to `receiver`, up to its adoption: the
    /// copy and the job. An older Caudra has not `told` it the space.
    async fn sent(
        computers: &Computers,
        receiver: &Computers,
        told: bool,
    ) -> (ComputerId, Option<ComputerId>) {
        let claim = claimed(computers).await;
        let job = Some(claim.job);
        let computer = claim.source.id;
        let mut export = computers
            .export_for_job(
                ExportSource::Computer { computer },
                Default::default(),
                job,
                None,
            )
            .await
            .unwrap();
        if !told {
            let record = export.manifest.record.as_object_mut().unwrap();
            assert!(record.remove("space").is_some());
        }
        let id = receiver
            .prepare_import(export.manifest.clone(), job, None)
            .await
            .unwrap()
            .import;
        for part in &export.manifest.parts {
            let (mut file, _) = computers.export_part(export.export, &part.name).unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            let body = stream::iter([Ok::<_, io::Error>(Bytes::from(bytes))]);
            receiver
                .receive_part(id, &part.name, 0..part.size, part.size, body)
                .await
                .unwrap();
        }
        receiver.finish_import(id).await.unwrap();
        (id, job)
    }

    /// Copies computer [`NAME`] of `source` to `target`, up to the commit: the target's registry,
    /// the copy and the job.
    async fn adopted(
        source: &Fixture,
        target: &Fixture,
    ) -> (Computers, ComputerId, Option<ComputerId>) {
        let (receiver, id, job) = received(source, target, None, true).await;
        receiver.adopt_import(id, NAME, job).await.unwrap();
        receiver.activate_import(id, false, job).await.unwrap();
        (receiver, id, job)
    }

    #[test_case(true, true => matches Ok(Some(Access::Home)) ; "the_space_it_had")]
    #[test_case(true, false => matches Ok(None) ; "general_when_the_export_tells_no_space")]
    #[test_case(false, true => matches Err(_) ; "nothing_when_the_target_has_no_such_space")]
    fn a_copy_belongs_to(known: bool, told: bool) -> Result<Option<Access>, RegistryError> {
        let (source, target) = (Fixture::new(), Fixture::new());
        let release = space(&source.state, "Release");
        if known {
            let hub = SessionDatabase::open_state(&source.state).unwrap();
            let tree = hub.spaces().tree_for(OTHER).unwrap();
            let machine = SessionDatabase::open_state(&target.state).unwrap();
            machine.spaces().install(OTHER, &tree).unwrap();
        }
        block_on(async {
            let (receiver, id, job) = received(&source, &target, Some(release), told).await;
            receiver.adopt_import(id, NAME, job).await?;
            Ok(access(&target.state, release, id))
        })
    }

    #[test]
    fn transfer_rollback_forgets_target() {
        let (source, target) = (Fixture::new(), Fixture::new());
        block_on(async {
            let (receiver, id, _) = adopted(&source, &target).await;
            let release = space(&target.state, "Release");
            SessionDatabase::open_state(&target.state)
                .unwrap()
                .spaces()
                .set_home(ItemKind::Computer, &id.to_string(), release, USER_CREATOR)
                .unwrap();

            receiver.abort_import(id).await.unwrap();

            assert_eq!(access(&target.state, release, id), None);
        });
    }

    #[test]
    fn a_review_tells_a_computer_outside_general() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let before = computers.transfer_review().await.unwrap();
            assert!(before.outside_general.is_empty());
            let id = before.computers[0].id;
            let release = space(&fixture.state, "Release");
            SessionDatabase::open_state(&fixture.state)
                .unwrap()
                .spaces()
                .set_home(ItemKind::Computer, &id.to_string(), release, USER_CREATOR)
                .unwrap();

            let after = computers.transfer_review().await.unwrap();

            assert_eq!(after.outside_general, [id].into());
            assert_eq!(after.computers, before.computers);
        });
    }

    #[test]
    fn a_committed_import_refuses_abort_and_its_commit_repeats() {
        let source = Fixture::new();
        let target = Fixture::new();
        block_on(async {
            let (receiver, id, job) = adopted(&source, &target).await;
            target.database(REFUSE_RELEASE);
            assert!(receiver.commit_import(id, false, job).await.is_err());
            assert!(matches!(
                receiver.abort_import(id).await,
                Err(RegistryError::TransferCommitted)
            ));
            target.database(ALLOW_RELEASE);
            for _ in 0..2 {
                receiver.commit_import(id, false, job).await.unwrap();
            }
            receiver.abort_import(id).await.unwrap();
            assert!(receiver.import_status(id).is_err());
            assert_eq!(receiver.get(NAME).await.unwrap().record.id, id);
        });
    }

    #[test]
    fn an_abort_ends_an_upload_whose_sender_went_quiet() {
        let source = Fixture::new();
        let target = Fixture::new();
        block_on(async {
            let computers = source.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            let computer = computers.get(NAME).await.unwrap().record.id;
            let export = computers
                .prepare_export(ExportSource::Computer { computer }, Default::default())
                .await
                .unwrap();
            let receiver = target.open().await;
            let id = receiver
                .prepare_import(export.manifest.clone(), None, None)
                .await
                .unwrap()
                .import;
            let part = &export.manifest.parts[0];
            let (mut file, _) = computers.export_part(export.export, &part.name).unwrap();
            let mut first = [0; 1];
            file.read_exact(&mut first).unwrap();
            let body = stream::iter([Ok::<_, io::Error>(Bytes::copy_from_slice(&first))])
                .chain(stream::pending());
            let upload = receiver.receive_part(id, &part.name, 0..part.size, part.size, body);
            let both = async { tokio::join!(biased; upload, receiver.abort_import(id)) };
            let (received, aborted) = timeout(ABORT_WAIT, both).await.unwrap();
            assert!(received.is_err());
            aborted.unwrap();
            assert!(receiver.import_status(id).is_err());
        });
    }

    #[test_case(true; "launch_fails")]
    #[test_case(false; "launch_succeeds")]
    fn initial_home_inspector_uses_a_temporary_offline_disk(fail: bool) {
        let mut fixture = Fixture::new();
        fixture.backend = Arc::new(FakeBackend::with_capacity_lock(
            fixture.state.path().join(CAPACITY_LOCK),
        ));
        block_on(async {
            let (computers, id) = draft(&fixture).await;
            computers.stop(NAME, Some(&id)).await.unwrap();
            let revision = computers.template(id).await.unwrap().revision;
            let system = computers.seal_template(id, revision).await.unwrap();
            let revision = computers.template(id).await.unwrap().revision;
            let request = || {
                from_value(json!({"template":id,"revision":revision,"system":system,"action":"list","area":"initial"})).unwrap()
            };
            let (_, lock) = computers.access(NAME, Some(&id)).await.unwrap();
            assert!(matches!(
                computers.initial_home(request()).await,
                Err(RegistryError::Busy(_))
            ));
            drop(lock);
            let backend = &fixture.backend;
            if fail {
                backend.fail_next_create();
            }
            assert_eq!(computers.initial_home(request()).await.is_err(), fail);
            let spec = backend.launches().pop().unwrap();
            assert!(matches!(spec.source, FreshSource::Capture(_)));
            assert_eq!(spec.policy, Policy::offline());
            assert!(spec.desktop.is_none());
            assert!(spec.max_duration.is_some());
            assert_ne!(spec.name, id.to_string());
            assert_eq!(spec.home.as_ref(), Some(&spec.name));
            assert!(matches!(
                backend.info(&spec.name).await,
                Err(BackendError::NotFound(_))
            ));
            backend.create_home(&spec.name, HOME_GIB).await.unwrap();
            backend.launch(&spec).await.unwrap();
            computers.initial_home(request()).await.unwrap();
            assert_eq!(backend.list().await.unwrap().len(), 1);
            backend
                .verify_home(&id.to_string(), &id.to_string())
                .await
                .unwrap();
            assert_eq!(computers.template(id).await.unwrap().revision, revision);
        });
    }

    async fn marker(computers: &Computers, file: &str) -> Vec<u8> {
        let read = FileRead {
            offset: 0,
            length: BOOT_CHUNK,
            max_size: None,
        };
        computers
            .read_file(OTHER, file, read, None)
            .await
            .unwrap()
            .bytes
            .to_vec()
    }

    #[test]
    fn independent_template_copy_keeps_its_system_after_version_deletion() {
        let fixture = Fixture::new();
        block_on(async {
            let (computers, template) = draft(&fixture).await;
            let version = publish(&computers, template, FIRST).await;
            let size = size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB);
            let copy = computers
                .independent_from_template(
                    OTHER.to_owned(),
                    template,
                    version,
                    size,
                    HOME_GIB,
                    Policy::offline(),
                )
                .await
                .unwrap();
            assert_eq!(copy.lifecycle.kind, ComputerKind::Independent);
            assert!(copy.lifecycle.system.is_none());
            let id = Some(&copy.record.id);
            assert_eq!(marker(&computers, ROOT_FILE).await, FIRST);
            computers
                .write_file(OTHER, ROOT_FILE, SECOND, id)
                .await
                .unwrap();
            computers.stop(OTHER, id).await.unwrap();
            let system = computers.systems(template).await.unwrap()[0].id;
            let revision = computers.template(template).await.unwrap().revision;
            computers
                .template_action(super::TemplateAction::Retire {
                    template,
                    revision,
                    system,
                })
                .await
                .unwrap();
            computers.remove(NAME, true, Some(&template)).await.unwrap();
            computers.start(OTHER, id).await.unwrap();
            assert_eq!(marker(&computers, ROOT_FILE).await, SECOND);
        });
    }

    #[test]
    fn a_reviewed_start_refuses_a_changed_policy_or_system_before_launch() {
        let fixture = Fixture::new();
        block_on(async {
            let (computers, template) = draft(&fixture).await;
            let version = publish(&computers, template, FIRST).await;
            let mut request = LinkedRequest {
                name: OTHER.to_owned(),
                template,
                version,
                follow: true,
                firewall: Some(Policy::from_presets("web@1").unwrap()),
                size: size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB),
                home_gib: HOME_GIB,
            };
            assert!(
                computers
                    .new_linked_by(request.clone(), OTHER, GENERAL)
                    .await
                    .is_err()
            );
            request.firewall = None;
            let linked = computers
                .new_linked_by(request, OTHER, GENERAL)
                .await
                .unwrap();
            assert_eq!(linked.record.created_by, OTHER);
            let id = linked.record.id;
            let boot = linked.lifecycle.boot;
            let revision = computers
                .stored_firewall(id)
                .await
                .unwrap()
                .unwrap()
                .revision;
            computers.stop(OTHER, Some(&id)).await.unwrap();
            computers.start(NAME, Some(&template)).await.unwrap();
            let latest = publish(&computers, template, SECOND).await;
            let before = fixture.backend.launches().len();
            assert!(
                computers
                    .start_reviewed(OTHER, &id, boot, Some(latest), revision - 1)
                    .await
                    .is_err()
            );
            assert!(
                computers
                    .start_reviewed(OTHER, &id, boot, Some(version), revision)
                    .await
                    .is_err()
            );
            assert_eq!(fixture.backend.launches().len(), before);
            let current = computers.lifecycle(id).await.unwrap();
            computers
                .start_reviewed(OTHER, &id, current.boot, Some(latest), revision)
                .await
                .unwrap();
            assert_eq!(marker(&computers, ROOT_FILE).await, SECOND);
        });
    }

    #[test_case(true; "following")]
    #[test_case(false; "pinned")]
    fn template_restart_keeps_home_and_resolves_one_system(follow: bool) {
        let fixture = Fixture::new();
        block_on(async {
            let (computers, template) = draft(&fixture).await;
            let version = publish(&computers, template, FIRST).await;
            let linked = computers
                .new_linked(LinkedRequest {
                    name: OTHER.to_owned(),
                    template,
                    version,
                    follow,
                    firewall: None,
                    size: size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB),
                    home_gib: HOME_GIB,
                })
                .await
                .unwrap();
            let id = linked.record.id;
            computers
                .write_file(OTHER, HOME_FILE, FIRST, Some(&id))
                .await
                .unwrap();
            computers.start(NAME, Some(&template)).await.unwrap();
            publish(&computers, template, SECOND).await;
            assert_eq!(marker(&computers, ROOT_FILE).await, FIRST);
            let name = runtime(&linked.record, &linked.lifecycle);
            fixture.backend.stop(&name).await.unwrap();
            let stopped = computers.get(OTHER).await.unwrap();
            let reopened = fixture.open().await;
            assert!(
                reopened
                    .reconcile_private(&stopped, LONG_AGO_MS)
                    .await
                    .unwrap()
            );
            assert!(matches!(
                fixture.backend.info(&name).await,
                Err(BackendError::NotFound(_))
            ));
            let growth = resize(None, None, Some(DEFAULT_DISK_GIB + 1));
            let plan = reopened
                .plan_resize(OTHER, Some(&id), growth.clone())
                .await
                .unwrap();
            assert_eq!(
                plan.effects,
                [(SizeField::DiskGib, ResizeEffect::NextStart)]
            );
            reopened
                .resize(
                    OTHER,
                    Some(&id),
                    Some(plan.revision),
                    growth,
                    ResizePolicy::NextStart,
                )
                .await
                .unwrap();
            fixture.backend.fail_next_create();
            assert!(reopened.start(OTHER, Some(&id)).await.is_err());
            reopened.start(OTHER, Some(&id)).await.unwrap();
            let stale = Some(linked.lifecycle.boot);
            assert!(reopened.stop_at(OTHER, Some(&id), stale).await.is_err());
            assert!(
                reopened
                    .write_file_at(OTHER, HOME_FILE, SECOND, Some(&id), stale)
                    .await
                    .is_err()
            );
            assert_eq!(
                reopened.get(OTHER).await.unwrap().size().disk_gib,
                DEFAULT_DISK_GIB + 1
            );
            assert!(
                !computers
                    .reconcile_private(&stopped, LONG_AGO_MS)
                    .await
                    .unwrap()
            );
            assert_eq!(marker(&reopened, HOME_FILE).await, FIRST);
            assert_eq!(
                marker(&reopened, ROOT_FILE).await,
                if follow { SECOND } else { FIRST }
            );
        });
    }

    fn linked(template: ComputerId, version: u32) -> LinkedRequest {
        LinkedRequest {
            name: OTHER.to_owned(),
            template,
            version,
            follow: true,
            firewall: None,
            size: size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB),
            home_gib: HOME_GIB,
        }
    }

    async fn restricted(fixture: &Fixture, computers: &Computers, name: &str) -> bool {
        let computer = computers.get(name).await.unwrap();
        fixture
            .backend
            .restricted(&runtime(&computer.record, &computer.lifecycle))
    }

    #[test]
    fn a_draft_passes_its_administrator_access_to_the_versions_sealed_next() {
        let fixture = Fixture::new();
        block_on(async {
            let (computers, template) = draft(&fixture).await;
            let restricted_draft = computers
                .set_admin(NAME, &template, AdminAccess::Restricted)
                .await
                .unwrap();
            assert_eq!(restricted_draft.settings.admin, AdminAccess::Restricted);
            computers.start(NAME, Some(&template)).await.unwrap();
            assert!(!restricted(&fixture, &computers, NAME).await);
            let version = publish(&computers, template, FIRST).await;

            let child = computers
                .new_linked(linked(template, version))
                .await
                .unwrap();
            assert_eq!(child.settings.admin, AdminAccess::Restricted);
            assert!(restricted(&fixture, &computers, OTHER).await);
            let throwaway = computers
                .new_disposable(
                    disposable(DisposableSource::Template { template, version }),
                    USER_CREATOR,
                    GENERAL,
                )
                .await
                .unwrap();
            assert_eq!(throwaway.settings.admin, AdminAccess::Restricted);
            assert!(restricted(&fixture, &computers, &throwaway.record.name).await);
            let refused = computers
                .set_admin(OTHER, &child.record.id, AdminAccess::Allowed)
                .await;
            assert!(
                matches!(refused, Err(RegistryError::Invalid(message)) if message == admin::FROM_VERSION)
            );

            computers.start(NAME, Some(&template)).await.unwrap();
            computers
                .set_admin(NAME, &template, AdminAccess::Allowed)
                .await
                .unwrap();
            publish(&computers, template, SECOND).await;
            computers.stop(OTHER, Some(&child.record.id)).await.unwrap();
            computers
                .start(OTHER, Some(&child.record.id))
                .await
                .unwrap();

            assert_eq!(
                computers.get(OTHER).await.unwrap().settings.admin,
                AdminAccess::Allowed
            );
            assert!(!restricted(&fixture, &computers, OTHER).await);
        });
    }

    fn user_image(fixture: &Fixture, user: Option<&str>) {
        fixture.backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.to_owned()),
                labels: user
                    .map(|user| (USER_LABEL.to_owned(), user.to_owned()))
                    .into_iter()
                    .collect(),
                command: Vec::new(),
            },
        );
    }

    fn restricted_request() -> CreateRequest {
        CreateRequest {
            admin: AdminAccess::Restricted,
            ..request(NAME, IMAGE)
        }
    }

    #[test]
    fn a_restricted_computer_is_restricted_at_every_boot_and_changes_only_while_stopped() {
        let fixture = Fixture::new();
        user_image(&fixture, Some(IMAGE_USER));
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(restricted_request()).await.unwrap();
            assert!(fixture.backend.restricted(NAME));
            let id = created.record.id;
            let running = computers.set_admin(NAME, &id, AdminAccess::Allowed).await;
            assert!(
                matches!(running, Err(RegistryError::Invalid(message)) if message == admin::STOP_FIRST)
            );
            computers.stop(NAME, None).await.unwrap();
            computers.start(NAME, None).await.unwrap();
            assert!(fixture.backend.restricted(NAME));

            computers.stop(NAME, None).await.unwrap();
            computers
                .set_admin(NAME, &id, AdminAccess::Allowed)
                .await
                .unwrap();
            computers.start(NAME, None).await.unwrap();

            assert!(!fixture.backend.restricted(NAME));
        });
    }

    #[test]
    fn a_restricted_computer_runs_every_command_as_its_image_user() {
        let fixture = Fixture::new();
        user_image(&fixture, Some(IMAGE_USER));
        block_on(async {
            let computers = fixture.open().await;
            computers.create(restricted_request()).await.unwrap();
            let mut process = ProcessSpec {
                user: Some(ROOT_USER.to_owned()),
                ..ProcessSpec::default()
            };

            computers
                .prepare(NAME, &mut process, None, None, false)
                .await
                .unwrap();

            assert_eq!(process.user.as_deref(), Some(IMAGE_USER));
            assert_eq!(process.cwd.as_deref(), Some(IMAGE_HOME));
        });
    }

    #[test_case(None; "no_user")]
    #[test_case(Some(ROOT_USER); "root")]
    fn restricting_an_image_without_a_regular_user_is_refused(user: Option<&str>) {
        let fixture = Fixture::new();
        user_image(&fixture, user);
        block_on(async {
            let computers = fixture.open().await;

            let refused = computers.create(restricted_request()).await;

            assert!(
                matches!(refused, Err(RegistryError::Invalid(message)) if message == admin::NEEDS_USER)
            );
            assert!(computers.get(NAME).await.is_err());
        });
    }

    #[test]
    fn a_restriction_that_fails_stops_the_computer() {
        let fixture = Fixture::new();
        user_image(&fixture, Some(IMAGE_USER));
        block_on(async {
            let computers = fixture.open().await;
            computers.create(restricted_request()).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            fixture.backend.on_exec(
                restrict_spec(IMAGE_USER).command,
                CannedExec {
                    code: EXIT_CODE,
                    ..CannedExec::default()
                },
            );

            let refused = computers.start(NAME, None).await;

            assert!(
                matches!(refused, Err(RegistryError::Invalid(message)) if message == admin::RESTRICT_FAILED)
            );
            assert_eq!(
                fixture.backend.info(NAME).await.unwrap().state,
                ComputerState::Stopped
            );
        });
    }

    #[test_case(true; "a_command")]
    #[test_case(false; "a_start")]
    fn a_restricted_boot_another_process_left_unfinished_is_restricted_before_use(command: bool) {
        let fixture = Fixture::new();
        user_image(&fixture, Some(IMAGE_USER));
        block_on(async {
            fixture
                .open()
                .await
                .create(restricted_request())
                .await
                .unwrap();
            fixture.backend.stop(NAME).await.unwrap();
            fixture.backend.start(NAME).await.unwrap();
            assert!(!fixture.backend.restricted(NAME));
            let computers = fixture.open().await;

            if command {
                computers
                    .prepare(NAME, &mut ProcessSpec::default(), None, None, false)
                    .await
                    .unwrap();
            } else {
                computers.start(NAME, None).await.unwrap();
            }

            assert!(fixture.backend.restricted(NAME));
        });
    }

    #[test]
    fn files_are_read_and_written_as_the_image_user() {
        let fixture = Fixture::new();
        user_image(&fixture, Some(IMAGE_USER));
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers
                .write_file(NAME, HOME_FILE, FIRST, None)
                .await
                .unwrap();
            let read = FileRead {
                offset: 0,
                length: BOOT_CHUNK,
                max_size: None,
            };
            computers
                .read_file(NAME, HOME_FILE, read, None)
                .await
                .unwrap();

            let user = Some(IMAGE_USER.to_owned());
            assert_eq!(
                fixture.backend.file_users(NAME),
                [
                    (HOME_FILE.to_owned(), user.clone()),
                    (HOME_FILE.to_owned(), user)
                ]
            );
        });
    }

    fn disposable(source: DisposableSource) -> DisposableRequest {
        DisposableRequest {
            source,
            size: size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB),
            home_gib: HOME_GIB,
            minutes: DEFAULT_LIFETIME_MINUTES,
            firewall: Policy::offline(),
        }
    }

    #[test_case(Policy::internet(); "internet")]
    #[test_case(Policy::restricted(Vec::new()); "restricted")]
    fn only_a_user_can_choose_a_non_default_launch_policy(policy: Policy) {
        let fixture = Fixture::new();
        block_on(async {
            let (owner, _) = draft(&fixture).await;
            let mut request = disposable(DisposableSource::Image {
                image: CATALOG_IMAGE.to_owned(),
                digest: PUBLISHED_DIGEST.to_owned(),
                admin: AdminAccess::Allowed,
            });
            request.firewall = policy.clone();
            let before = fixture.backend.launches().len();
            assert!(
                owner
                    .new_disposable(request.clone(), OTHER, GENERAL)
                    .await
                    .is_err()
            );
            assert_eq!(fixture.backend.launches().len(), before);
            let guest = owner
                .new_disposable(request, USER_CREATOR, GENERAL)
                .await
                .unwrap();
            let launches = fixture.backend.launches();
            assert_eq!(launches[before].policy, policy);
            let name = runtime(&guest.record, &guest.lifecycle);
            assert_eq!(fixture.backend.enforced_policy(&name), Some(policy));
        });
    }

    #[test_case(true; "image")]
    #[test_case(false; "published_template")]
    fn an_enrolled_disposable_installs_caudra_as_it_first_boots(image: bool) {
        let fixture = Fixture::new();
        block_on(async {
            let (owner, template) = draft(&fixture).await;
            let source = if image {
                DisposableSource::Image {
                    image: CATALOG_IMAGE.to_owned(),
                    digest: PUBLISHED_DIGEST.to_owned(),
                    admin: AdminAccess::Allowed,
                }
            } else {
                let version = publish(&owner, template, FIRST).await;
                DisposableSource::Template { template, version }
            };
            let hub = NodeId::generate();
            let node = NewNode {
                hub,
                host: hub,
                archive_sha256: NODE_ARCHIVE,
            };
            let vm = owner
                .new_enrolled_disposable(disposable(source), node)
                .await
                .unwrap();
            let id = vm.record.id;
            let boot = vm.lifecycle.boot;
            let enrolled = owner
                .with_store(move |store| store.node_for_boot(id, boot, now_millis()))
                .await
                .unwrap()
                .unwrap();
            assert_eq!((enrolled.hub, enrolled.host), (hub, hub));
            assert_eq!(enrolled.expires_at, vm.lifecycle.launch.deadline_ms);
            assert_eq!(
                fixture.backend.node_installs(),
                [(id, IMAGE_USER.to_owned(), NODE_ARCHIVE)]
            );
        });
    }

    #[test_case(true; "image")]
    #[test_case(false; "published_template")]
    fn a_manual_disposable_survives_reopen_but_not_its_deadline(image: bool) {
        let fixture = Fixture::new();
        block_on(async {
            let (owner, template) = draft(&fixture).await;
            let source = if image {
                DisposableSource::Image {
                    image: CATALOG_IMAGE.to_owned(),
                    digest: PUBLISHED_DIGEST.to_owned(),
                    admin: AdminAccess::Allowed,
                }
            } else {
                let version = publish(&owner, template, FIRST).await;
                DisposableSource::Template { template, version }
            };
            let request = disposable(source);
            let mut invalid = request.clone();
            invalid.minutes = 0;
            assert!(
                owner
                    .new_disposable(invalid, USER_CREATOR, GENERAL)
                    .await
                    .is_err()
            );
            let first = owner
                .new_disposable(request.clone(), USER_CREATOR, GENERAL)
                .await
                .unwrap();
            assert_eq!(first.settings.network, ComputerNetwork::None);
            assert_eq!(first.lifecycle.system.is_none(), image);
            let end = first.lifecycle.launch.deadline_ms.unwrap();
            let reopened = fixture.open().await;
            let name = &first.record.name;
            let id = first.record.id;
            assert!(
                !reopened
                    .stop_if_idle(name, id, end, || false)
                    .await
                    .unwrap()
            );
            assert!(!reopened.reconcile_private(&first, end - 1).await.unwrap());
            assert_eq!(reopened.get(name).await.unwrap().record.id, id);
            assert!(reopened.reconcile_private(&first, end).await.unwrap());
            assert!(owner.get(name).await.is_err());
            let next = owner
                .new_disposable(request, USER_CREATOR, GENERAL)
                .await
                .unwrap();
            assert_ne!(next.record.id, id);
            assert_ne!(next.record.name, *name);
        });
    }

    #[test_case(false, false; "exit")]
    #[test_case(true, false; "cancel")]
    #[test_case(true, true; "supervisor_died")]
    fn foreground_jobs_end_with_the_command_or_the_supervisor(hangs: bool, abandoned: bool) {
        let mut fixture = Fixture::new();
        fixture.backend = Arc::new(FakeBackend::with_capacity_lock(
            fixture.state.path().join(CAPACITY_LOCK),
        ));
        block_on(async {
            let (owner, template) = draft(&fixture).await;
            let version = publish(&owner, template, FIRST).await;
            let request = disposable(DisposableSource::Template { template, version });
            fixture.backend.on_exec(
                shell(SHELL),
                CannedExec {
                    stdout: FIRST.to_vec(),
                    hangs,
                    ..CannedExec::default()
                },
            );
            let job = owner
                .run_once(request, USER_CREATOR, shell(SHELL))
                .await
                .unwrap();
            let other = fixture.open().await;
            let name = &job.computer().record.name;
            let listed = other.get(name).await.unwrap();
            assert!(listed.lifecycle.launch.job.is_some());
            assert!(!other.reconcile_private(&listed, LONG_AGO_MS).await.unwrap());
            if abandoned {
                drop(job);
                assert!(other.reconcile_private(&listed, LONG_AGO_MS).await.unwrap());
            } else {
                let mut output = Vec::new();
                let ended = job
                    .wait(
                        &owner,
                        |event| {
                            if let ExecEvent::Stdout(chunk) = event {
                                output.extend_from_slice(&chunk);
                            }
                            Ok(())
                        },
                        async {
                            if !hangs {
                                pending::<()>().await;
                            }
                        },
                    )
                    .await;
                if hangs {
                    assert!(matches!(ended, Err(RegistryError::Cancelled(_))));
                    assert_eq!(fixture.backend.kills(), 1);
                } else {
                    assert_eq!(ended.unwrap(), 0);
                    assert_eq!(output, FIRST);
                }
            }
            assert!(other.get(&listed.record.name).await.is_err());
            assert!(!other.reconcile_private(&listed, LONG_AGO_MS).await.unwrap());
        });
    }

    #[test_case(true; "discard_interrupted")]
    #[test_case(false; "expired")]
    fn template_preview_cleanup_is_fenced_and_repeatable(interrupted: bool) {
        let mut fixture = Fixture::new();
        fixture.backend = Arc::new(FakeBackend::with_capacity_lock(
            fixture.state.path().join(CAPACITY_LOCK),
        ));
        block_on(async {
            let (owner, template) = draft(&fixture).await;
            let (system, preview) = preview(&owner, template, FIRST).await;
            let name = &preview.record.name;
            let id = preview.record.id;
            let end = preview.lifecycle.launch.deadline_ms.unwrap();
            assert!(!owner.stop_if_idle(name, id, end, || false).await.unwrap());
            assert!(!owner.reconcile_private(&preview, end - 1).await.unwrap());
            let (_, lock) = owner.lease(name, Some(&id)).await.unwrap();
            let other = fixture.open().await;
            let now = if interrupted {
                let claim = Claim {
                    owner: USER_CREATOR.to_owned(),
                    plan: None,
                    now_ms: LONG_AGO_MS,
                };
                ComputerStore::open(&fixture.state)
                    .unwrap()
                    .begin(id, preview.lifecycle.revision, Intent::Discard, &claim)
                    .unwrap();
                let target = runtime(&preview.record, &preview.lifecycle);
                fixture.backend.stop(&target).await.unwrap();
                fixture.backend.remove(&target).await.unwrap();
                fixture.backend.remove_home(&id.to_string()).await.unwrap();
                LONG_AGO_MS
            } else {
                end
            };
            let listed = other.get(name).await.unwrap();
            assert!(!other.reconcile_private(&listed, now).await.unwrap());
            drop(lock);
            assert!(other.reconcile_private(&listed, now).await.unwrap());
            assert!(!other.reconcile_private(&listed, now).await.unwrap());
            assert_unknown(owner.get(name).await, name);
            owner.start(NAME, Some(&template)).await.unwrap();
            let revision = owner.template(template).await.unwrap().revision;
            assert!(
                owner
                    .publish_template(template, revision, system, String::new())
                    .await
                    .is_err()
            );
        });
    }

    /// A digest-pinned catalog image that this machine has under its reference, as loading an
    /// archive leaves it, or that a create loads from an archive, starts a computer from that
    /// copy.
    #[test_case(false ; "loaded_before")]
    #[test_case(true ; "loaded_by_the_create")]
    fn a_digest_pinned_image_starts_from_the_copy_under_its_reference(from_archive: bool) {
        let fixture = Fixture::new();
        let image = pinned_image();
        let archive = match from_archive {
            true => Some(fixture.archive(&[SAME_REPOSITORY])),
            false => {
                fixture.backend.add_image(IMAGE, ImageInfo::default());
                None
            }
        };
        block_on(async {
            let mut computers = fixture.open().await;
            computers.catalog = Catalog::of(vec![image.clone()]);

            let created = computers
                .create(CreateRequest {
                    archive,
                    ..request(NAME, OTHER)
                })
                .await;

            assert!(created.is_ok(), "{created:?}");
            assert_eq!(fixture.backend.image_of(NAME).as_deref(), Some(IMAGE));
            assert_eq!(computers.availability(&image).await, Availability::Local);
        });
    }

    #[test_case(&[ANOTHER_REPOSITORY], "no image"; "of_another_image")]
    #[test_case(&[SAME_REPOSITORY, "ubuntu:other"], "more than one"; "of_two_images_it_could_be")]
    fn an_archive_is_refused_before_the_computer_is_recorded(references: &[&str], said: &str) {
        let fixture = Fixture::new();
        let archive = fixture.archive(references);
        block_on(async {
            let mut computers = fixture.open().await;
            computers.catalog = Catalog::of(vec![pinned_image()]);

            let created = computers
                .create(CreateRequest {
                    archive: Some(archive),
                    ..request(NAME, OTHER)
                })
                .await;

            assert!(
                matches!(&created, Err(RegistryError::Archive(error)) if error.to_string().contains(said)),
                "{created:?}"
            );
            assert!(computers.list().await.unwrap().is_empty());
            assert!(fixture.backend.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn an_archive_with_its_image_after_another_starts_from_that_image_untagged() {
        let fixture = Fixture::new();
        let archive = fixture.archive(&[ANOTHER_REPOSITORY, SAME_REPOSITORY]);
        block_on(async {
            let mut computers = fixture.open().await;
            computers.catalog = Catalog::of(vec![pinned_image()]);

            computers
                .create(CreateRequest {
                    archive: Some(archive),
                    ..request(NAME, OTHER)
                })
                .await
                .unwrap();

            assert_eq!(
                fixture.backend.image_of(NAME).as_deref(),
                Some(SAME_REPOSITORY)
            );
            assert!(fixture.backend.inspect_image(IMAGE).await.is_err());
        });
    }

    #[test]
    fn cancelling_an_accepted_archive_create_skips_the_load() {
        let fixture = Fixture::new();
        let archive = fixture.archive(&[IMAGE]);
        block_on(async {
            let computers = fixture.open().await;
            let created = computers
                .create_then(
                    CreateRequest {
                        archive: Some(archive),
                        ..request(NAME, IMAGE)
                    },
                    |_| assert!(computers.cancel_create(NAME)),
                    |_, _| {},
                )
                .await;

            assert!(matches!(created, Err(RegistryError::Cancelled(name)) if name == NAME));
            assert!(fixture.backend.inspect_image(IMAGE).await.is_err());
            assert!(computers.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn an_archive_create_provisions_from_the_loaded_image_not_an_older_copy() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        let archive = fixture.archive(&[IMAGE]);
        block_on(async {
            let computers = fixture.open().await;

            let created = computers
                .create(CreateRequest {
                    archive: Some(archive),
                    ..request(NAME, IMAGE)
                })
                .await
                .unwrap();

            assert_eq!(created.record.desktop_port, None);
            assert_eq!(fixture.passwords(), 0);
            assert!(fixture.backend.ports_of(NAME).is_empty());
        });
    }

    #[test]
    fn a_create_cancelled_before_its_vm_leaves_a_vm_of_its_name_it_never_made() {
        let mut fixture = Fixture::new();
        let lock = fixture.state.path().join(CAPACITY_LOCK);
        fixture.backend = Arc::new(FakeBackend::with_capacity_lock(lock.clone()));
        block_on(async {
            fixture
                .backend
                .create(&foreign_vm(), &|_| {}, &Cancel::never())
                .await
                .unwrap();
            fixture.backend.stop(NAME).await.unwrap();
            let computers = fixture.open().await;
            let other_process = File::create(&lock).unwrap();
            other_process.lock().unwrap();

            let mut creates = computers.creates();
            let cancelling = async {
                creates
                    .wait_for(|creating| !creating.is_empty())
                    .await
                    .unwrap();
                computers.cancel_create(NAME)
            };

            let (created, cancelled) =
                tokio::join!(computers.create(request(NAME, IMAGE)), cancelling);

            assert!(cancelled);
            assert!(
                matches!(created, Err(RegistryError::Cancelled(_))),
                "{created:?}"
            );
            assert!(fixture.backend.info(NAME).await.is_ok());
            assert!(computers.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_vm_of_the_same_name_refuses_the_create_and_is_kept() {
        let fixture = Fixture::new();
        block_on(async {
            fixture
                .backend
                .create(&foreign_vm(), &|_| {}, &Cancel::never())
                .await
                .unwrap();
            fixture.backend.stop(NAME).await.unwrap();
            let computers = fixture.open().await;

            let created = computers.create(request(NAME, IMAGE)).await;

            assert!(
                matches!(
                    created,
                    Err(RegistryError::Backend(BackendError::AlreadyExists(_)))
                ),
                "{created:?}"
            );
            assert_eq!(fixture.backend.creates().len(), 1);
            assert!(fixture.backend.info(NAME).await.is_ok());
        });
    }

    #[test]
    fn a_computer_being_created_reads_its_progress_until_the_create_ends() {
        let fixture = Fixture::new();
        let downloading = Progress {
            done_bytes: 1,
            total_bytes: Some(2),
            ..Progress::of(Phase::Downloading)
        };
        let release = fixture.backend.hold_next_create(downloading.clone());
        block_on(async {
            let computers = fixture.open().await;
            let mut creates = computers.creates();
            let watching = async {
                creates
                    .wait_for(|creating| creating.values().any(|seen| *seen == downloading))
                    .await
                    .unwrap();
                let during = computers.get(NAME).await.unwrap();
                release.notify_one();
                during
            };

            let (created, during) = tokio::join!(computers.create(request(NAME, IMAGE)), watching);

            assert_eq!(during.progress, Some(downloading.clone()));
            assert_eq!(created.unwrap().progress, None);
            assert!(computers.creates().borrow().is_empty());
        });
    }

    #[test]
    fn a_cancelled_create_forgets_the_computer() {
        let fixture = Fixture::new();
        let _held = fixture
            .backend
            .hold_next_create(Progress::of(Phase::Downloading));
        block_on(async {
            let computers = fixture.open().await;
            let mut creates = computers.creates();
            let cancelling = async {
                creates
                    .wait_for(|creating| {
                        creating
                            .values()
                            .any(|seen| seen.phase == Phase::Downloading)
                    })
                    .await
                    .unwrap();
                let read = FileRead {
                    offset: 0,
                    length: 1,
                    max_size: None,
                };
                let during = computers.read_file(NAME, IMAGE_HOME, read, None).await;
                (during, computers.cancel_create(NAME))
            };

            let (created, (during, cancelled)) =
                tokio::join!(computers.create(request(NAME, IMAGE)), cancelling);

            assert!(matches!(during, Err(RegistryError::Creating(name)) if name == NAME));
            assert!(cancelled);
            assert!(matches!(created, Err(RegistryError::Cancelled(name)) if name == NAME));
            assert!(computers.list().await.unwrap().is_empty());
            assert!(computers.creates().borrow().is_empty());
            assert!(!computers.cancel_create(NAME));
        });
    }

    #[test]
    fn a_create_refused_before_it_is_recorded_is_never_accepted() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let (mut accepted, mut failed) = (false, false);

            let refused = computers
                .create_then(
                    request(NAME, IMAGE),
                    |_| accepted = true,
                    |_, _| failed = true,
                )
                .await;

            assert!(matches!(
                refused,
                Err(RegistryError::Store(ComputerStoreError::NameTaken(_)))
            ));
            assert!(!accepted);
            assert!(!failed);
        });
    }

    #[test]
    fn failed_creation_forgets_home() {
        let fixture = Fixture::new();
        let release = space(&fixture.state, "Release");
        let held = |computer| access(&fixture.state, release, computer);
        fixture.backend.fail_next_create();
        block_on(async {
            let computers = fixture.open().await;
            let request = CreateRequest {
                space: Some(release),
                ..request(NAME, IMAGE)
            };
            let mut listed = None;

            let created = computers
                .create_then(
                    request,
                    |computer| listed = Some((computer.record.id, held(computer.record.id))),
                    |_, _| {},
                )
                .await;

            assert!(created.is_err());
            let (id, while_created) = listed.unwrap();
            assert_eq!(while_created, Some(Access::Home));
            assert_eq!(held(id), None);
        });
    }

    #[test_case(false ; "an_image_it_did_not_download")]
    #[test_case(true ; "an_image_it_downloaded")]
    fn a_create_that_fails_once_accepted_tells_why_before_it_forgets_the_computer(downloads: bool) {
        let fixture = Fixture::new();
        if downloads {
            fixture.backend.pace_downloads(Duration::ZERO);
        }
        fixture.backend.fail_next_create();
        block_on(async {
            let computers = fixture.open().await;
            let (mut accepted, mut failed) = (None, None);

            let created = computers
                .create_then(
                    request(NAME, IMAGE),
                    |computer| accepted = Some(computer.progress.is_some()),
                    |error, downloaded| failed = Some((error.to_string(), downloaded)),
                )
                .await;

            let (error, downloaded) = failed.unwrap();
            assert!(created.is_err());
            assert_eq!(accepted, Some(true));
            assert!(error.contains(FAILED_CREATE));
            assert_eq!(downloaded, downloads);
            assert!(computers.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn the_image_labels_and_digest_are_recorded() {
        let fixture = Fixture::new();
        fixture.backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.to_owned()),
                labels: BTreeMap::from([
                    (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
                    (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
                ]),
                command: Vec::new(),
            },
        );
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            assert_eq!(created.record.image_digest.as_deref(), Some(DIGEST));
            assert_eq!(
                created.settings.capabilities.user.as_deref(),
                Some(IMAGE_USER)
            );
            assert!(created.settings.capabilities.has_desktop());
        });
    }

    fn desktop_image() -> ImageInfo {
        ImageInfo {
            digest: None,
            labels: BTreeMap::from([
                (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
                (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
            ]),
            command: vec![DESKTOP_COMMAND.to_owned()],
        }
    }

    fn desktop_boot() -> Command {
        Command::Argv(
            [
                BOOT_SHELL,
                SHELL_SCRIPT_FLAG,
                DETACH_SCRIPT,
                DETACH_ARGV0,
                DESKTOP_COMMAND,
            ]
            .map(str::to_owned)
            .into(),
        )
    }

    #[test_case(desktop_image(), &[DESKTOP_COMMAND] ; "a_desktop_image")]
    #[test_case(ImageInfo { command: vec![DESKTOP_COMMAND.to_owned()], ..ImageInfo::default() }, &[] ; "an_image_without_a_desktop")]
    fn a_desktop_starts_with_its_image_command_at_each_boot(image: ImageInfo, command: &[&str]) {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, image);
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let booted_once = fixture.backend.execs();
            computers.stop(NAME, None).await.unwrap();
            computers.start(NAME, None).await.unwrap();

            assert_eq!(created.settings.desktop_command, command);
            assert_eq!(booted_once, command.len());
            assert_eq!(fixture.backend.execs(), 2 * command.len());
        });
    }

    #[test_case(false, 1 ; "an_image_already_pulled_is_created_once")]
    #[test_case(true, 2 ; "an_image_the_create_pulls_is_created_again_with_its_desktop")]
    fn a_desktop_computer_gets_a_loopback_port_and_a_password_file(remote: bool, creates: usize) {
        let fixture = Fixture::new();
        match remote {
            true => fixture.backend.add_remote_image(IMAGE, desktop_image()),
            false => fixture.backend.add_image(IMAGE, desktop_image()),
        }
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let target = computers.desktop(NAME, None).await.unwrap();
            let password = std::fs::read(&target.password_file).unwrap();
            let whole = FileRead {
                offset: 0,
                length: usize::MAX,
                max_size: None,
            };
            let in_guest = fixture
                .backend
                .read_file(NAME, VNC_PASSWORD_GUEST_PATH, whole, None)
                .await
                .unwrap();
            let specs = fixture.backend.creates();
            let spec = specs.last().unwrap();

            assert_eq!(specs.len(), creates);
            assert_eq!(created.record.desktop_port, Some(target.port));
            assert_eq!(
                spec.ports,
                [PublishedPort {
                    host: target.port,
                    guest: GUEST_VNC_PORT
                }]
            );
            assert_eq!(
                spec.env,
                [(
                    VNC_PASSWORD_FILE_ENV.to_owned(),
                    VNC_PASSWORD_GUEST_PATH.to_owned()
                )]
            );
            assert_eq!(in_guest.bytes, password);
            assert!(!format!("{spec:?}").contains(&String::from_utf8(password).unwrap()));
            assert_eq!(target.display(), DISPLAY);
            assert_eq!(target.home.as_deref(), Some(IMAGE_HOME));
        });
    }

    #[test]
    fn removing_a_desktop_computer_deletes_its_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let target = computers.desktop(NAME, None).await.unwrap();

            computers.remove(NAME, true, None).await.unwrap();

            assert!(!target.password_file.exists());
        });
    }

    #[test]
    fn a_failed_create_deletes_the_desktop_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture.backend.fail_next_create();
        block_on(async {
            let computers = fixture.open().await;

            assert!(computers.create(request(NAME, IMAGE)).await.is_err());

            let specs = fixture.backend.creates();
            assert!(!specs[0].files[0].host.exists());
        });
    }

    #[test]
    fn a_create_refused_for_a_taken_name_leaves_no_desktop_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            let refused = computers.create(request(NAME, IMAGE)).await;

            assert!(matches!(refused, Err(RegistryError::Store(_))));
            assert_eq!(fixture.passwords(), 1);
        });
    }

    #[test]
    fn a_create_the_store_fails_leaves_no_vm_record_or_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            fixture.database(REFUSE_SETTINGS);

            let refused = computers.create(request(NAME, IMAGE)).await;

            assert!(matches!(refused, Err(RegistryError::Store(_))));
            assert!(fixture.backend.list().await.unwrap().is_empty());
            assert_unknown(computers.get(NAME).await, NAME);
            assert_eq!(fixture.passwords(), 0);
        });
    }

    #[test]
    fn a_desktop_start_command_writing_too_much_is_killed() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        let flood = CannedExec {
            stdout: vec![b'x'; MAX_BOOT_OUTPUT + 1],
            chunk: Some(BOOT_CHUNK),
            hangs: true,
            ..CannedExec::default()
        };
        fixture.backend.on_exec(desktop_boot(), flood);
        block_on(async {
            let computers = fixture.open().await;

            let created = computers.create(request(NAME, IMAGE)).await.unwrap();

            assert_eq!(fixture.backend.kills(), 1);
            assert_eq!(
                created.desktop,
                Some(DesktopState::Failed(KILLED_START.to_owned()))
            );
        });
    }

    /// Plays a VNC server's greeting on host `port`, as a desktop that came up does, until the
    /// handle returned is aborted.
    async fn greet_on(port: u16) -> JoinHandle<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = stream.write_all(VNC_GREETING).await;
                    let _ = stream.read_to_end(&mut Vec::new()).await;
                });
            }
        })
    }

    #[test]
    fn a_desktop_is_ready_once_its_vnc_server_greets_and_forgotten_once_stopped() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let _greeter = greet_on(created.record.desktop_port.unwrap()).await;

            let settled = computers.settled_desktop(created.record.id).await;
            computers.start(NAME, None).await.unwrap();
            let booted = fixture.backend.execs();
            computers.stop(NAME, None).await.unwrap();

            assert_eq!(created.desktop, Some(DesktopState::Starting));
            assert_eq!(settled, Some(DesktopState::Ready));
            assert_eq!(booted, 1, "a ready desktop is not booted again");
            assert_eq!(computers.get(NAME).await.unwrap().desktop, None);
        });
    }

    #[test]
    fn starting_a_running_computer_whose_desktop_failed_boots_it_again() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let mut computers = fixture.open().await;
            computers.ready_wait = Duration::ZERO;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let failed = computers.settled_desktop(created.record.id).await;

            computers.start(NAME, None).await.unwrap();

            assert!(matches!(failed, Some(DesktopState::Failed(_))));
            assert_eq!(fixture.backend.execs(), 2);
        });
    }

    #[test]
    fn a_desktop_port_taken_while_stopped_moves_before_the_boot() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            let taken = created.record.desktop_port.unwrap();
            let _squatter = StdListener::bind((Ipv4Addr::LOCALHOST, taken)).unwrap();

            computers.start(NAME, None).await.unwrap();
            let moved = computers
                .get(NAME)
                .await
                .unwrap()
                .record
                .desktop_port
                .unwrap();

            assert_ne!(moved, taken);
            assert_eq!(
                fixture.backend.ports_of(NAME),
                [PublishedPort {
                    host: moved,
                    guest: GUEST_VNC_PORT
                }]
            );
            assert_eq!(computers.desktop(NAME, None).await.unwrap().port, moved);
        });
    }

    #[test]
    fn a_port_move_the_runtime_refuses_keeps_the_old_port() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            let taken = created.record.desktop_port.unwrap();
            let _squatter = StdListener::bind((Ipv4Addr::LOCALHOST, taken)).unwrap();
            fixture.backend.fail_next_move();

            let refused = computers.start(NAME, None).await;

            assert!(matches!(
                refused,
                Err(RegistryError::Backend(BackendError::Runtime(reason))) if reason == FAILED_MOVE
            ));
            assert_eq!(
                computers.get(NAME).await.unwrap().record.desktop_port,
                Some(taken)
            );
            assert_eq!(
                fixture.backend.ports_of(NAME),
                [PublishedPort {
                    host: taken,
                    guest: GUEST_VNC_PORT
                }]
            );
        });
    }

    #[test_case(1, true ; "once_moves_and_boots")]
    #[test_case(PORT_MOVES + 1, false ; "more_often_than_it_moves_fails")]
    fn a_desktop_port_taken_at_boot(taken_starts: usize, starts: bool) {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            fixture.backend.take_ports_at_start(taken_starts);

            let started = computers.start(NAME, None).await;
            let port = computers.get(NAME).await.unwrap().record.desktop_port;

            assert_eq!(started.is_ok(), starts);
            if !starts {
                assert!(matches!(
                    started,
                    Err(RegistryError::Backend(BackendError::AddressInUse))
                ));
            }
            assert_ne!(port, created.record.desktop_port);
            assert_eq!(
                fixture.backend.ports_of(NAME),
                [PublishedPort {
                    host: port.unwrap(),
                    guest: GUEST_VNC_PORT
                }]
            );
        });
    }

    #[test]
    fn starting_a_ready_desktop_that_no_longer_greets_boots_it_again() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let greeter = greet_on(created.record.desktop_port.unwrap()).await;
            let settled = computers.settled_desktop(created.record.id).await;
            greeter.abort();
            let _ = greeter.await;

            computers.start(NAME, None).await.unwrap();

            assert_eq!(settled, Some(DesktopState::Ready));
            assert_eq!(fixture.backend.execs(), 2);
            assert_eq!(
                computers.get(NAME).await.unwrap().desktop,
                Some(DesktopState::Starting)
            );
        });
    }

    #[test]
    fn desktop_reconnect_refuses_a_boot_started_by_another_registry() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let owner = fixture.open().await;
            let created = owner.create(request(NAME, IMAGE)).await.unwrap();
            let viewer = fixture.open().await;
            let first = viewer.desktop(NAME, None).await.unwrap();
            let ready = first.readiness.as_ref().unwrap();
            assert!(ready.current(created.record.id).await);
            owner.stop(NAME, None).await.unwrap();
            owner.start(NAME, None).await.unwrap();
            assert!(!ready.current(created.record.id).await);
            assert!(
                viewer
                    .desktop_at(NAME, Some(&first.computer), first.boot())
                    .await
                    .is_err()
            );
            let current = viewer.desktop(NAME, None).await.unwrap();
            assert_ne!(first.boot(), current.boot());
            assert!(current.readiness.unwrap().current(created.record.id).await);
        });
    }

    #[test]
    fn a_failed_session_marks_only_its_own_boot_not_ready() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let _greeter = greet_on(created.record.desktop_port.unwrap()).await;
            computers.settled_desktop(created.record.id).await;
            let first = computers.desktop(NAME, None).await.unwrap();
            let lost = DesktopError::Stalled(STALL);

            first
                .readiness
                .as_ref()
                .unwrap()
                .lost(created.record.id, &lost);
            let failed = computers.get(NAME).await.unwrap().desktop;
            computers.start(NAME, None).await.unwrap();
            let rebooted = computers.settled_desktop(created.record.id).await;
            first
                .readiness
                .as_ref()
                .unwrap()
                .lost(created.record.id, &lost);

            assert_eq!(failed, Some(DesktopState::Failed(lost.to_string())));
            assert_eq!(rebooted, Some(DesktopState::Ready));
            assert_eq!(
                computers.get(NAME).await.unwrap().desktop,
                Some(DesktopState::Ready)
            );
            assert_ne!(computers.desktop(NAME, None).await.unwrap(), first);
        });
    }

    #[test]
    fn unreadable_settings_refuse_a_start() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            fixture.database(UNREADABLE_SETTINGS);

            let refused = computers.start(NAME, None).await;

            assert!(matches!(refused, Err(RegistryError::Settings { .. })));
            assert_eq!(
                fixture.backend.info(NAME).await.unwrap().state,
                ComputerState::Stopped
            );
        });
    }

    #[test]
    fn an_image_without_a_desktop_refuses_desktop_calls() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            assert!(matches!(
                computers.desktop(NAME, None).await,
                Err(RegistryError::NoDesktop(name)) if name == NAME
            ));
            assert!(fixture.backend.creates()[0].files.is_empty());
        });
    }

    #[test]
    fn a_stopped_desktop_computer_refuses_desktop_calls() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();

            assert!(matches!(
                computers.desktop(NAME, None).await,
                Err(RegistryError::Backend(BackendError::NotRunning(name))) if name == NAME
            ));
        });
    }

    #[test]
    fn max_running_refuses_one_more_on_create_and_start() {
        let fixture = Fixture::new();
        block_on(async {
            let config = ComputersConfig {
                max_running: 1,
                ..ComputersConfig::default()
            };
            let computers = fixture.open_with(config).await.computers;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let refused = computers.create(request(OTHER, IMAGE)).await.unwrap_err();
            assert!(
                matches!(&refused, RegistryError::TooManyRunning { max: 1, running } if running == &[NAME]),
                "{refused:?}"
            );
            assert!(refused.to_string().contains(NAME), "{refused}");
            assert_unknown(computers.get(OTHER).await, OTHER);
            computers.stop(NAME, None).await.unwrap();
            computers.create(request(OTHER, IMAGE)).await.unwrap();
            assert!(matches!(
                computers.start(NAME, None).await,
                Err(RegistryError::TooManyRunning { max: 1, running }) if running == [OTHER]
            ));
            computers.start(OTHER, None).await.unwrap();
        });
    }

    #[test]
    fn concurrent_creates_never_run_past_max_running() {
        let fixture = Fixture::new();
        block_on(async {
            let config = ComputersConfig {
                max_running: 1,
                ..ComputersConfig::default()
            };
            let computers = fixture.open_with(config).await.computers;

            let (first, second) = tokio::join!(
                computers.create(request(NAME, IMAGE)),
                computers.create(request(OTHER, IMAGE))
            );

            let refused = [&first, &second]
                .into_iter()
                .filter(|created| {
                    matches!(created, Err(RegistryError::TooManyRunning { max: 1, .. }))
                })
                .count();
            assert_eq!(refused, 1, "{first:?} {second:?}");
            assert_eq!(computers.list().await.unwrap().len(), 1);
        });
    }

    #[test_case(CreateRequest { cpus: Some(ComputersConfig::default().max_cpus + 1), ..request(NAME, IMAGE) }; "too_many_cpus")]
    #[test_case(CreateRequest { memory_mib: Some(ComputersConfig::default().max_memory_mib + 1), ..request(NAME, IMAGE) }; "too_much_memory")]
    #[test_case(CreateRequest { disk_gib: Some(ComputersConfig::default().max_disk_gib + 1), ..request(NAME, IMAGE) }; "too_much_disk")]
    #[test_case(CreateRequest { project: Some(LONG_PROJECT.repeat(MAX_PROJECT_BYTES + 1)), ..request(NAME, IMAGE) }; "too_long_a_project")]
    #[test_case(request(NAME, EMPTY_IMAGE); "no_image")]
    #[test_case(request(NAME, MALFORMED_IMAGE); "a_malformed_image")]
    #[test_case(request(NAME, &LONG_IMAGE.repeat(MAX_IMAGE_REF_BYTES + 1)); "too_long_an_image")]
    fn a_create_out_of_bounds_is_refused_before_the_backend(request: CreateRequest) {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;

            let refused = computers.create(request).await;

            assert!(
                matches!(refused, Err(RegistryError::Invalid(_))),
                "{refused:?}"
            );
            assert!(fixture.backend.list().await.unwrap().is_empty());
        });
    }

    #[test_case(CreateRequest { cpus: Some(LIMIT + 1), ..request(NAME, IMAGE) }, MAX_CPUS_KEY; "cpus")]
    #[test_case(CreateRequest { memory_mib: Some(LIMIT + 1), ..request(NAME, IMAGE) }, MAX_MEMORY_KEY; "memory")]
    #[test_case(CreateRequest { disk_gib: Some(LIMIT + 1), ..request(NAME, IMAGE) }, MAX_DISK_KEY; "disk")]
    fn a_size_past_a_configured_limit_is_refused_naming_its_key(request: CreateRequest, key: &str) {
        let fixture = Fixture::new();
        block_on(async {
            let config = ComputersConfig {
                cpus: 1,
                memory_mib: LIMIT,
                disk_gib: 1,
                max_cpus: LIMIT,
                max_memory_mib: LIMIT,
                max_disk_gib: LIMIT,
                ..ComputersConfig::default()
            };
            let computers = fixture.open_with(config).await.computers;

            let refused = computers.create(request).await;

            assert!(
                matches!(&refused, Err(RegistryError::Invalid(message)) if message.contains(key)),
                "{refused:?}"
            );
        });
    }

    #[test]
    fn a_configured_limit_allows_a_larger_disk_than_the_default() {
        let fixture = Fixture::new();
        block_on(async {
            let config = ComputersConfig {
                max_disk_gib: ComputersConfig::default().max_disk_gib * 2,
                ..ComputersConfig::default()
            };
            let computers = fixture.open_with(config).await.computers;
            let disk_gib = ComputersConfig::default().max_disk_gib + 1;

            let created = computers
                .create(CreateRequest {
                    disk_gib: Some(disk_gib),
                    ..request(NAME, IMAGE)
                })
                .await
                .unwrap();

            assert_eq!(created.settings.disk_gib, disk_gib);
        });
    }

    #[test]
    fn the_logs_of_a_computer_whose_vm_is_gone_say_it_is_missing() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            fixture.backend.forget(NAME);

            let logs = computers.logs(NAME, REPLAY_BYTES).await;

            assert!(matches!(logs, Err(RegistryError::Missing(name)) if name == NAME));
        });
    }

    #[test]
    fn a_stop_ends_the_terminal_jobs_its_viewers_watch() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let job = computers.start_pty(NAME, pty_spec(), None).await.unwrap();

            computers.stop(NAME, None).await.unwrap();

            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Exited(None))
            );
            assert_eq!(job.attachment.recv().await.unwrap(), None);
        });
    }

    #[test]
    fn an_exit_line_ends_a_terminal_job() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let job = computers.start_pty(NAME, pty_spec(), None).await.unwrap();

            job.attachment.write(END_SHELL).await.unwrap();

            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Output(END_SHELL.into()))
            );
            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Exited(Some(0)))
            );
            assert!(computers.backend().jobs(NAME).await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_failed_backend_create_leaves_no_record() {
        let fixture = Fixture::new();
        fixture.backend.fail_next_create();
        block_on(async {
            let computers = fixture.open().await;
            match computers.create(request(NAME, IMAGE)).await {
                Err(RegistryError::Backend(BackendError::Runtime(message))) => {
                    assert_eq!(message, FAILED_CREATE)
                }
                other => panic!("expected the create to fail, got {other:?}"),
            }
            assert!(computers.list().await.unwrap().is_empty());
            computers.create(request(NAME, IMAGE)).await.unwrap();
        });
    }

    #[test]
    fn opening_reports_computers_whose_vm_is_gone_and_keeps_their_records() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.create(request(OTHER, IMAGE)).await.unwrap();
            drop(computers);
            fixture.backend.forget(NAME);
            let Opened { computers, missing } = fixture.open_with(ComputersConfig::default()).await;
            assert_eq!(missing, [NAME]);
            let states: Vec<_> = computers
                .list()
                .await
                .unwrap()
                .into_iter()
                .map(|computer| (computer.record.name, computer.state))
                .collect();
            assert_eq!(
                states,
                [
                    (NAME.to_owned(), None),
                    (OTHER.to_owned(), Some(ComputerState::Running))
                ]
            );
            assert!(matches!(
                computers.start(NAME, None).await,
                Err(RegistryError::Missing(name)) if name == NAME
            ));
            computers.remove(NAME, false, None).await.unwrap();
            assert_unknown(computers.get(NAME).await, NAME);
        });
    }

    #[test_case(EXIT_CODE; "failure")]
    #[test_case(0; "success")]
    fn exec_streams_the_output_and_the_exit_code(code: i32) {
        let fixture = Fixture::new();
        let command = shell("make test");
        fixture.backend.on_exec(
            command.clone(),
            CannedExec {
                stdout: STDOUT.to_vec(),
                code,
                ..CannedExec::default()
            },
        );
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let mut run = computers
                .exec(NAME, exec_spec(command), None)
                .await
                .unwrap();
            let output = collect(run.as_mut()).await.unwrap();
            assert_eq!(output.stdout, STDOUT);
            assert_eq!(output.code, code);
        });
    }

    #[test]
    fn an_unknown_command_fails_like_a_missing_program() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let mut run = computers
                .exec(NAME, exec_spec(shell("nope")), None)
                .await
                .unwrap();
            let output = collect(run.as_mut()).await.unwrap();
            assert_eq!(output.code, UNKNOWN_COMMAND_EXIT);
            assert_eq!(output.stderr, UNKNOWN_COMMAND_STDERR.as_bytes());
        });
    }

    #[test]
    fn a_stopped_computer_takes_no_commands() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            assert!(matches!(
                computers.exec(NAME, exec_spec(shell("true")), None).await,
                Err(RegistryError::Backend(BackendError::NotRunning(name))) if name == NAME
            ));
        });
    }

    #[test]
    fn a_terminal_replays_its_output_to_the_next_viewer() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let job = computers.start_pty(NAME, pty_spec(), None).await.unwrap();
            job.attachment.write(FIRST_INPUT).await.unwrap();
            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Output(FIRST_INPUT.into()))
            );
            job.attachment.detach().await.unwrap();
            let again = computers
                .backend()
                .attach_pty(NAME, &job.id, REPLAY_BYTES)
                .await
                .unwrap();
            assert_eq!(
                again.recv().await.unwrap(),
                Some(PtyEvent::Output(FIRST_INPUT.into()))
            );
            again.write(SECOND_INPUT).await.unwrap();
            assert_eq!(
                again.recv().await.unwrap(),
                Some(PtyEvent::Output(SECOND_INPUT.into()))
            );
            let jobs = computers.backend().jobs(NAME).await.unwrap();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].id, job.id);
        });
    }

    fn size(cpus: u32, memory_mib: u32, disk_gib: u32) -> Size {
        Size {
            cpus,
            memory_mib,
            disk_gib,
        }
    }

    fn resize(cpus: Option<u32>, memory_mib: Option<u32>, disk_gib: Option<u32>) -> Resize {
        Resize {
            cpus,
            memory_mib,
            disk_gib,
        }
    }

    #[test_case(true, resize(Some(4), None, Some(32)), &[(SizeField::Cpus, ResizeEffect::Now), (SizeField::DiskGib, ResizeEffect::Now)]; "running_within_the_machine")]
    #[test_case(true, resize(Some(FAKE_MACHINE_CPUS + 1), None, None), &[(SizeField::Cpus, ResizeEffect::AfterRestart)]; "running_past_the_machine")]
    #[test_case(false, resize(Some(4), Some(8192), None), &[(SizeField::Cpus, ResizeEffect::NextStart), (SizeField::MemoryMib, ResizeEffect::NextStart)]; "stopped")]
    #[test_case(true, resize(Some(DEFAULT_CPUS), None, None), &[]; "unchanged_fields_are_left_out")]
    fn a_plan_says_when_each_change_takes_effect(
        running: bool,
        change: Resize,
        expected: &[(SizeField, ResizeEffect)],
    ) {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            if !running {
                computers.stop(NAME, None).await.unwrap();
            }

            let plan = computers.plan_resize(NAME, None, change).await.unwrap();

            assert_eq!(plan.effects, expected);
            assert!(plan.conflicts.is_empty(), "{:?}", plan.conflicts);
            assert_eq!(plan.running, running);
        });
    }

    #[test_case(resize(None, None, Some(DEFAULT_DISK_GIB - 1)), DISK_ONLY_GROWS; "a_smaller_disk")]
    #[test_case(resize(Some(ComputersConfig::default().max_cpus + 1), None, None), CPU_LIMIT; "too_many_cpus")]
    fn a_plan_names_a_change_that_cannot_be_made(change: Resize, conflict: &str) {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            let plan = computers.plan_resize(NAME, None, change).await.unwrap();

            assert!(plan.effects.is_empty());
            assert!(
                plan.conflicts.iter().any(|said| said.contains(conflict)),
                "{:?}",
                plan.conflicts
            );
        });
    }

    #[test]
    fn a_stopped_computer_takes_its_new_size_at_its_next_start() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();

            let resized = computers
                .resize(
                    NAME,
                    None,
                    Some(0),
                    resize(Some(4), None, Some(32)),
                    ResizePolicy::Now,
                )
                .await
                .unwrap();
            computers.start(NAME, None).await.unwrap();
            let started = computers.get(NAME).await.unwrap();

            assert_eq!(resized.settings.size(), size(4, DEFAULT_MEMORY_MIB, 32));
            assert_eq!(resized.settings.revision, 1);
            assert_eq!(started.size(), size(4, DEFAULT_MEMORY_MIB, 32));
            assert_eq!(started.next_start(), None);
        });
    }

    #[test]
    fn a_running_computer_takes_a_size_within_the_machine_now() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            let resized = computers
                .resize(
                    NAME,
                    None,
                    None,
                    resize(Some(4), None, None),
                    ResizePolicy::Now,
                )
                .await
                .unwrap();

            assert_eq!(resized.state, Some(ComputerState::Running));
            assert_eq!(resized.size().cpus, 4);
            assert_eq!(resized.next_start(), None);
        });
    }

    #[test]
    fn a_change_that_needs_a_restart_is_refused_now() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            let refused = computers
                .resize(
                    NAME,
                    None,
                    None,
                    resize(Some(FAKE_MACHINE_CPUS + 1), None, None),
                    ResizePolicy::Now,
                )
                .await;

            assert!(matches!(refused, Err(RegistryError::NeedsRestart(name)) if name == NAME));
            assert_eq!(computers.get(NAME).await.unwrap().settings.revision, 0);
        });
    }

    #[test]
    fn a_size_saved_for_the_next_start_waits_for_it() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let wanted = size(FAKE_MACHINE_CPUS + 1, DEFAULT_MEMORY_MIB, DEFAULT_DISK_GIB);

            let saved = computers
                .resize(
                    NAME,
                    None,
                    None,
                    resize(Some(wanted.cpus), None, None),
                    ResizePolicy::NextStart,
                )
                .await
                .unwrap();
            computers.stop(NAME, None).await.unwrap();
            computers.start(NAME, None).await.unwrap();

            assert_eq!(saved.size().cpus, DEFAULT_CPUS);
            assert_eq!(saved.next_start(), Some(wanted.clone()));
            assert_eq!(computers.get(NAME).await.unwrap().size(), wanted);
        });
    }

    #[test]
    fn a_restart_boots_the_new_size_and_its_desktop() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            let restarted = computers
                .resize(
                    NAME,
                    None,
                    None,
                    resize(Some(FAKE_MACHINE_CPUS + 1), None, None),
                    ResizePolicy::Restart,
                )
                .await
                .unwrap();

            assert_eq!(restarted.state, Some(ComputerState::Running));
            assert_eq!(restarted.size().cpus, FAKE_MACHINE_CPUS + 1);
            assert_eq!(restarted.next_start(), None);
            assert!(restarted.desktop.is_some());
        });
    }

    #[test]
    fn a_restart_that_fails_rolls_back_but_keeps_the_grown_disk() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let change = resize(None, Some(FAKE_MACHINE_MEMORY_MIB + 1), Some(32));

            let failed = computers
                .resize(NAME, None, None, change, ResizePolicy::Restart)
                .await;
            let now = computers.get(NAME).await.unwrap();

            let kept = size(DEFAULT_CPUS, DEFAULT_MEMORY_MIB, 32);
            assert!(
                matches!(&failed, Err(RegistryError::RolledBack { size, .. }) if *size == kept),
                "{failed:?}"
            );
            assert_eq!(now.state, Some(ComputerState::Running));
            assert_eq!(now.size(), kept);
            assert_eq!(now.settings.size(), kept);
            assert_eq!(now.settings.revision, 1);
        });
    }

    #[test]
    fn a_restart_that_fails_twice_leaves_the_computer_stopped() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            fixture.backend.fail_starts(2);

            let failed = computers
                .resize(
                    NAME,
                    None,
                    None,
                    resize(Some(4), None, None),
                    ResizePolicy::Restart,
                )
                .await;

            assert!(
                matches!(failed, Err(RegistryError::RestartFailed { .. })),
                "{failed:?}"
            );
            let now = computers.get(NAME).await.unwrap();
            assert_eq!(now.state, Some(ComputerState::Stopped));
            assert_eq!(now.settings.cpus, DEFAULT_CPUS);
        });
    }

    #[test]
    fn a_restart_leaves_a_size_another_process_saved_meanwhile() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            fixture.backend.fail_starts(1);
            fixture
                .backend
                .resize_on_failed_start(resize(Some(6), None, None));

            let failed = computers
                .resize(
                    NAME,
                    None,
                    None,
                    resize(Some(4), None, None),
                    ResizePolicy::Restart,
                )
                .await;

            assert!(
                matches!(&failed, Err(RegistryError::ChangedWhileRestarting { size, .. }) if size.cpus == 6),
                "{failed:?}"
            );
            let now = computers.get(NAME).await.unwrap();
            assert_eq!(now.state, Some(ComputerState::Stopped));
            assert_eq!(now.settings.cpus, 6);
        });
    }

    #[test]
    fn an_edit_made_from_an_older_size_is_refused() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers
                .resize(
                    NAME,
                    None,
                    Some(0),
                    resize(Some(4), None, None),
                    ResizePolicy::Now,
                )
                .await
                .unwrap();

            let stale = computers
                .resize(
                    NAME,
                    None,
                    Some(0),
                    resize(Some(6), None, None),
                    ResizePolicy::Now,
                )
                .await;

            assert!(
                matches!(&stale, Err(RegistryError::SizeChanged { size, .. }) if size.cpus == 4),
                "{stale:?}"
            );
        });
    }

    #[test]
    fn a_size_another_process_saves_meanwhile_is_never_overwritten() {
        let fixture = Fixture::new();
        block_on(async {
            let here = fixture.open().await;
            here.create(request(NAME, IMAGE)).await.unwrap();
            here.stop(NAME, None).await.unwrap();
            let elsewhere = fixture.open().await;
            let (saving, release) = fixture.backend.hold_next_save();
            let other_process = async {
                saving.notified().await;
                let saved = elsewhere
                    .resize(
                        NAME,
                        None,
                        Some(0),
                        resize(None, Some(8192), None),
                        ResizePolicy::Now,
                    )
                    .await;
                release.notify_one();
                saved
            };

            let (resized, saved) = tokio::join!(
                here.resize(
                    NAME,
                    None,
                    Some(0),
                    resize(Some(4), None, None),
                    ResizePolicy::Now
                ),
                other_process
            );

            let saved = saved.unwrap();
            assert_eq!(saved.settings.revision, 1);
            assert!(
                matches!(resized, Err(RegistryError::SizeChanged { .. })),
                "{resized:?}"
            );
            let now = here.get(NAME).await.unwrap();
            assert_eq!(now.settings.revision, 1);
            assert_eq!(now.settings.memory_mib, 8192);
        });
    }

    #[test]
    fn a_plan_names_the_computer_it_plans_for() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();

            let plan = computers
                .plan_resize(NAME, None, resize(Some(4), None, None))
                .await
                .unwrap();

            assert_eq!(plan.id, created.record.id);
        });
    }

    #[test]
    fn a_settings_record_without_a_revision_reads_as_the_first() {
        let settings: ComputerSettings = serde_json::from_str(SETTINGS_WITHOUT_REVISION).unwrap();

        assert_eq!(settings.revision, 0);
    }
}
