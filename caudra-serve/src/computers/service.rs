//! A node's computers: the registry over `caudra.db` and the backend, opened on first use, the
//! guest kernel's consent download, and the clock the event stream tells as computers change.

use std::collections::BTreeMap;
#[cfg(debug_assertions)]
use std::env;
use std::future::Future;
use std::path::PathBuf;
#[cfg(debug_assertions)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use caudra_agent::projects::sync::tell_changed;
use caudra_browser::codrive::Waiting;
use caudra_computer::archive::{self, file_name};
#[cfg(debug_assertions)]
use caudra_computer::backend::ImageInfo;
use caudra_computer::backend::{ComputerBackend, ComputerState};
use caudra_computer::catalog::{Availability, Catalog, CatalogImage};
#[cfg(debug_assertions)]
use caudra_computer::catalog::{USER_LABEL, VNC_LABEL};
use caudra_computer::desktop::Desktops;
#[cfg(debug_assertions)]
use caudra_computer::desktop::fake::FakeDesktops;
#[cfg(debug_assertions)]
use caudra_computer::fake::FakeBackend;
use caudra_computer::microsandbox::node::{ArtifactError, RequiredBuild, release};
use caudra_computer::microsandbox::{MicrosandboxBackend, OpenError};
use caudra_computer::progress::{Phase, Progress, Report};
use caudra_computer::registry::{
    Computer, Computers, CreateRequest, HubProfile, MirrorReport, Opened, RegistryError,
    UnreadHubProfile, sync_stored_hub_profiles,
};
use caudra_computer::runtime::home;
use caudra_computer::runtime::kernel::{self, KernelError, KernelOffer, KernelStatus};
use caudra_config::ComputersConfig;
use caudra_config::computers::ComputerNetwork;
#[cfg(debug_assertions)]
use caudra_link::COMPUTER_PROTOCOL_VERSION;
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    ComputerKind, ComputerStore, ComputerStoreError, FirewallRevision, ProfileSource, Template,
};
use caudra_storage::id::{ComputerId, SessionId, SpaceId};
use caudra_storage::sessions::SessionName;
#[cfg(debug_assertions)]
use caudra_storage::version::CURRENT;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinError;
use tokio::time::{self, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::ComputerRefusal;
use super::codrive::CoDrives;
use super::launches::Jobs;
use super::streams::Streams;
use super::update_log::UpdateLogs;
use super::updates::Updates;
use super::windows::WindowReads;
use crate::link::spawn_blocking;
use crate::node::{NodeChanges, SessionNames};
use crate::routes::AppState;
use crate::terminal::Terminals;

/// Set to `1` in a debug build, computers run on the in-memory backend, with an in-memory
/// kernel that starts missing, for the web e2e tests.
#[cfg(debug_assertions)]
const FAKE_VAR: &str = "CAUDRA_COMPUTERS_FAKE";
#[cfg(debug_assertions)]
const FAKE_ON: &str = "1";
/// How long the in-memory kernel takes to download, and how large it is.
#[cfg(debug_assertions)]
const FAKE_DOWNLOAD: Duration = Duration::from_secs(1);
#[cfg(debug_assertions)]
const FAKE_KERNEL_BYTES: u64 = 22 * 1024 * 1024;
/// How long each step of an in-memory image download takes in the web e2e tests.
#[cfg(debug_assertions)]
const FAKE_PULL_STEP: Duration = Duration::from_millis(250);
/// The VNC port and user the in-memory catalog's desktop images declare, as `desktop-ubuntu` does.
#[cfg(debug_assertions)]
const FAKE_VNC_PORT: &str = "5901";
#[cfg(debug_assertions)]
const FAKE_USER: &str = "ubuntu";
#[cfg(debug_assertions)]
const FAKE_DESKTOP_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// How often the computers are listed again while an event stream is open, to tell what
/// changed elsewhere: a computer that crashed, or one `caudra computer` started or removed.
const RECONCILE_EVERY: Duration = Duration::from_secs(15);
const KERNEL_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often the running computers are checked for one idle past `[computers] idle_stop_minutes`.
const IDLE_CHECK_EVERY: Duration = Duration::from_secs(60);
const MILLIS_PER_MINUTE: u64 = 60 * 1000;
const NODE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const NODE_DOWNLOAD_TIMED_OUT: &str = "The download of Caudra for Linux took longer than an hour.";
#[cfg(debug_assertions)]
#[cfg(debug_assertions)]
const FAKE_NODE_ASSET: &str = "caudra-fake-linux.tar.gz";
#[cfg(debug_assertions)]
pub(crate) const FAKE_NODE_DIGEST: [u8; 32] = [5; 32];
/// The most often a create or a kernel download under way moves the computers clock.
const PROGRESS_EVERY: Duration = Duration::from_secs(1);

/// Where the guest kernel stands, its download, and the creates that failed after they were
/// listed.
#[derive(Debug, Serialize)]
pub(crate) struct RuntimeStatus {
    pub installed: bool,
    pub default_network: ComputerNetwork,
    /// What a consent downloads, while the kernel is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<String>,
    pub install: Install,
    pub failed: Vec<FailedCreate>,
}

/// A create that failed after its computer was listed, kept until it is tried again or dismissed.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct FailedCreate {
    /// Names this failure alone, which dismissing it names, never a computer.
    id: ComputerId,
    name: String,
    /// The catalog id or the image reference asked for.
    image: String,
    /// The file name of the archive the image was to load from.
    #[serde(skip_serializing_if = "Option::is_none")]
    archive: Option<String>,
    /// The space asked for, `None` for General.
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<SpaceId>,
    error: String,
    /// Whether it downloaded any of the image, which trying again keeps.
    downloaded: bool,
    #[serde(skip)]
    request: CreateRequest,
}

/// An image archive on this machine, and the catalog image it holds.
#[derive(Debug, Serialize)]
pub(crate) struct ArchiveView {
    size_bytes: u64,
    references: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// Its memory label, else the catalog image's recommendation.
    #[serde(skip_serializing_if = "Option::is_none")]
    recommended_memory_mib: Option<u32>,
    /// The catalog image of the same repository, which a create from it names.
    #[serde(skip_serializing_if = "Option::is_none")]
    image_id: Option<String>,
}

/// A catalog image, and whether a new computer can start from it.
#[derive(Debug, Serialize)]
pub(crate) struct ImageView {
    #[serde(flatten)]
    image: CatalogImage,
    availability: Availability,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_digest: Option<String>,
}

/// The Linux build this machine's computers need for their Caudra nodes, and whether it is here.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct NodeBuilds {
    #[serde(flatten)]
    pub required: RequiredBuild,
    /// The digests of the verified archives on this machine that hold it, newest first.
    pub archives: Vec<[u8; 32]>,
    /// What a consent downloads.
    pub url: String,
    pub download: Install,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Install {
    #[default]
    Idle,
    Downloading {
        progress: Progress,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Error)]
enum DownloadError {
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error("the kernel download took longer than {} minutes", KERNEL_DOWNLOAD_TIMEOUT.as_secs() / 60)]
    TimedOut,
    #[error("the server stopped before the kernel downloaded")]
    Stopped,
    #[error("the kernel download stopped: {0}")]
    Task(#[from] JoinError),
    #[cfg(test)]
    #[error("the in-memory kernel failed to download, as the test asked")]
    Fake,
}

/// The kernel as it stands now.
enum Kernel {
    Installed,
    Missing { url: String, download: Download },
}

/// What a consent downloads.
enum Download {
    Offer(KernelOffer),
    #[cfg(debug_assertions)]
    Fake(Arc<FakeKernel>),
}

impl Download {
    async fn accept(self, report: Report<'_>) -> Result<(), DownloadError> {
        match self {
            Self::Offer(offer) => {
                let path = offer.accept(report).await?;
                tracing::info!(path = %path.display(), "installed the computers' kernel");
                Ok(())
            }
            #[cfg(debug_assertions)]
            Self::Fake(fake) => {
                report(Progress {
                    done_bytes: FAKE_KERNEL_BYTES / 2,
                    total_bytes: Some(FAKE_KERNEL_BYTES),
                    ..Progress::of(Phase::Downloading)
                });
                time::sleep(FAKE_DOWNLOAD).await;
                #[cfg(test)]
                if fake.fails {
                    return Err(DownloadError::Fake);
                }
                fake.installed.store(true, Ordering::Relaxed);
                Ok(())
            }
        }
    }
}

/// A kernel that only says whether it is installed, which its download sets after
/// [`FAKE_DOWNLOAD`] without touching the network, and the one in-memory backend the
/// computers run on once it is.
#[cfg(debug_assertions)]
struct FakeKernel {
    backend: Arc<FakeBackend>,
    desktops: Arc<FakeDesktops>,
    installed: AtomicBool,
    #[cfg(test)]
    fails: bool,
}

/// The in-memory backend, on which the catalog's desktop images declare their desktop as their
/// labels would. A desktop not published for this machine stands in for a loaded archive.
#[cfg(debug_assertions)]
fn fake_backend(config: &ComputersConfig) -> FakeBackend {
    let backend = FakeBackend::default();
    let labels = BTreeMap::from([
        (VNC_LABEL.to_owned(), FAKE_VNC_PORT.to_owned()),
        (USER_LABEL.to_owned(), FAKE_USER.to_owned()),
    ]);
    match Catalog::new(&config.images) {
        Ok(catalog) => {
            for image in catalog
                .images()
                .iter()
                .filter(|image| image.desktop && !image.preview)
            {
                let digest = image.digest.as_deref().unwrap_or(FAKE_DESKTOP_DIGEST);
                let info = ImageInfo {
                    labels: labels.clone(),
                    digest: Some(digest.to_owned()),
                    ..ImageInfo::default()
                };
                backend.add_image(&image.pull_reference(), info);
            }
        }
        Err(error) => tracing::warn!(%error, "the in-memory computers offer no desktop image"),
    }
    backend
}

/// The computers as last listed, and the number of the listing that found them.
#[derive(Default)]
struct Seen {
    generation: u64,
    computers: Vec<Computer>,
    templates: Vec<Template>,
    firewalls: Vec<FirewallRevision>,
}

pub(crate) struct ComputerService {
    state_dir: StateDir,
    config: ComputersConfig,
    changes: NodeChanges,
    stop: CancellationToken,
    /// Set when computers run on the in-memory backend.
    #[cfg(debug_assertions)]
    fake: Option<Arc<FakeKernel>>,
    opened: AsyncMutex<Option<Arc<Computers>>>,
    listings: AtomicU64,
    seen: Mutex<Seen>,
    install: watch::Sender<Install>,
    node_download: watch::Sender<Install>,
    failures: Mutex<BTreeMap<ComputerId, FailedCreate>>,
    desktops: Desktops,
    windows: Arc<WindowReads>,
    streams: Streams,
    codrives: CoDrives,
    pub(super) jobs: Jobs,
    pub(super) updates: Updates,
    pub(super) update_logs: UpdateLogs,
    pub(crate) hub: OnceLock<Weak<AppState>>,
    names: Mutex<SessionNames>,
}

impl ComputerService {
    /// Computers recorded in `state_dir`'s `caudra.db`, which tell `changes` as they change,
    /// and whose kernel download ends at `stop`. Tests run them on the in-memory backend with
    /// the kernel installed.
    pub(crate) fn new(
        state_dir: StateDir,
        config: ComputersConfig,
        changes: NodeChanges,
        stop: CancellationToken,
    ) -> Self {
        #[cfg(debug_assertions)]
        let fake =
            (cfg!(test) || env::var(FAKE_VAR).is_ok_and(|value| value == FAKE_ON)).then(|| {
                let backend = fake_backend(&config);
                if !cfg!(test) {
                    backend.pace_downloads(FAKE_PULL_STEP);
                }
                Arc::new(FakeKernel {
                    backend: Arc::new(backend),
                    desktops: Arc::default(),
                    installed: AtomicBool::new(cfg!(test)),
                    #[cfg(test)]
                    fails: false,
                })
            });
        #[cfg(debug_assertions)]
        let desktops = fake.as_ref().map_or_else(Desktops::rfb, |fake| {
            Desktops::new(fake.desktops.connector())
        });
        #[cfg(not(debug_assertions))]
        let desktops = Desktops::rfb();
        Self {
            update_logs: UpdateLogs::new(state_dir.clone()),
            state_dir,
            config,
            changes,
            stop,
            desktops,
            #[cfg(debug_assertions)]
            fake,
            opened: AsyncMutex::default(),
            listings: AtomicU64::default(),
            seen: Mutex::default(),
            install: watch::Sender::default(),
            node_download: watch::Sender::default(),
            failures: Mutex::default(),
            windows: Arc::default(),
            streams: Streams::default(),
            codrives: CoDrives::default(),
            jobs: Jobs::default(),
            updates: Updates::default(),
            hub: OnceLock::new(),
            names: Mutex::default(),
        }
    }

    /// The in-memory backend the computers run on, for a test to set what commands print.
    #[cfg(test)]
    pub(crate) fn fake_backend(&self) -> Option<&Arc<FakeBackend>> {
        self.fake.as_ref().map(|fake| &fake.backend)
    }

    /// The in-memory desktops, for a test to read the input sent to them.
    #[cfg(test)]
    pub(crate) fn fake_desktops(&self) -> Option<&Arc<FakeDesktops>> {
        self.fake.as_ref().map(|fake| &fake.desktops)
    }

    /// The VNC sessions with the running computers' desktops.
    pub(crate) fn desktops(&self) -> &Desktops {
        &self.desktops
    }

    /// The window listings that run on the desktops.
    pub(super) fn windows(&self) -> &Arc<WindowReads> {
        &self.windows
    }

    pub(super) fn streams(&self) -> &Streams {
        &self.streams
    }

    /// The runs that drive the desktops, which their viewers watch and steer.
    pub(super) fn codrives(&self) -> &CoDrives {
        &self.codrives
    }

    /// The desktops that wait for the user, as they change: those whose runs stopped for them,
    /// and those a session handed to them. Spawns the task that follows them.
    pub(crate) fn desktop_waits(&self) -> watch::Receiver<Vec<Waiting>> {
        self.codrives
            .desktop_waits(self.desktops.controls().holds(), self.stop.clone())
    }

    /// The title of `session` from the session store, None for one untitled or not held here,
    /// such as a linked node's. Blocks.
    pub(super) fn session_title(&self, session: &str) -> Option<String> {
        let session = session.parse::<SessionId>().ok()?;
        match lock(&self.names)
            .of(&self.state_dir, &[session])
            .remove(&session)
        {
            Some(SessionName::Title(title)) => Some(title),
            _ => None,
        }
    }

    /// The registry, opened on first use. A kernel that is missing is refused each time until
    /// it is installed, as microsandbox opens only with one.
    pub(crate) async fn computers(&self) -> Result<Arc<Computers>, ComputerRefusal> {
        let mut opened = self.opened.lock().await;
        if let Some(computers) = &*opened {
            return Ok(Arc::clone(computers));
        }
        let backend = self.backend().await?;
        let state_dir = self.state_dir.clone();
        let store = spawn_blocking(move || ComputerStore::open(&state_dir)).await??;
        let Opened { computers, missing } =
            Computers::open(store, backend, self.config.clone()).await?;
        tracing::info!(missing = missing.len(), "opened the computers");
        tokio::spawn(tell(
            computers.creates(),
            self.changes.clone(),
            self.stop.clone(),
        ));
        let computers = Arc::new(computers);
        *opened = Some(Arc::clone(&computers));
        Ok(computers)
    }

    /// The registry, if this machine runs computers and keeps their templates. `None` also while
    /// the kernel is missing.
    pub(crate) async fn with_templates(&self) -> Result<Option<Arc<Computers>>, ComputerRefusal> {
        match self.computers().await {
            Ok(computers) => Ok(computers.supports_templates().then_some(computers)),
            Err(ComputerRefusal::RuntimeMissing) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn backend(&self) -> Result<Arc<dyn ComputerBackend>, ComputerRefusal> {
        #[cfg(debug_assertions)]
        if let Some(fake) = &self.fake {
            return match fake.installed.load(Ordering::Relaxed) {
                true => Ok(Arc::clone(&fake.backend) as Arc<dyn ComputerBackend>),
                false => Err(ComputerRefusal::RuntimeMissing),
            };
        }
        let home = spawn_blocking(home::resolve).await??;
        match spawn_blocking(move || MicrosandboxBackend::open_in(home)).await? {
            Ok(backend) => Ok(Arc::new(backend)),
            Err(OpenError::KernelMissing(_)) => Err(ComputerRefusal::RuntimeMissing),
            Err(error) => Err(ComputerRefusal::Open(error)),
        }
    }

    /// Every computer, none while the kernel is missing, telling a change in which there are
    /// or how they stand.
    pub(crate) async fn list(&self) -> Result<Vec<Computer>, ComputerRefusal> {
        let computers = match self.computers().await {
            Err(ComputerRefusal::RuntimeMissing) => return Ok(Vec::new()),
            opened => opened?,
        };
        let listing = self.next_listing();
        let listed = computers.list().await?;
        let templates = if listed
            .iter()
            .any(|computer| computer.lifecycle.kind == ComputerKind::Draft)
        {
            computers.templates().await?
        } else {
            Vec::new()
        };
        let firewalls = computers.firewall_revisions().await?;
        self.observe(listing, &listed, templates, firewalls);
        Ok(listed)
    }

    /// Runs `work` on the registry in a task of its own, which a dropped request does not
    /// cancel, and answers without waiting for the listing that then tells the change it made,
    /// which work that failed may have made too.
    pub(crate) async fn mutate<T, Work, Done>(
        self: &Arc<Self>,
        work: Work,
    ) -> Result<T, ComputerRefusal>
    where
        T: Send + 'static,
        Work: FnOnce(Arc<Computers>) -> Done + Send + 'static,
        Done: Future<Output = Result<T, ComputerRefusal>> + Send,
    {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let done = work(service.computers().await?).await;
            tokio::spawn(async move {
                if let Err(error) = service.list().await {
                    tracing::debug!(%error, "could not list the computers after a change");
                    service.changes.computers();
                }
            });
            done
        })
        .await?
    }

    fn next_listing(&self) -> u64 {
        self.listings.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Keeps what `listing` found unless a later listing was kept already, and tells a change.
    fn observe(
        &self,
        listing: u64,
        listed: &[Computer],
        templates: Vec<Template>,
        firewalls: Vec<FirewallRevision>,
    ) {
        let mut seen = lock(&self.seen);
        if listing < seen.generation {
            return;
        }
        seen.generation = listing;
        self.desktops.retain(|target| {
            listed.iter().any(|listed| {
                listed.record.id == target.computer
                    && target
                        .boot()
                        .is_none_or(|boot| listed.lifecycle.boot == boot)
                    && listed.state.is_some_and(ComputerState::is_up)
            })
        });
        let settled = settled(listed);
        if seen.computers != settled || seen.templates != templates || seen.firewalls != firewalls {
            seen.computers = settled;
            seen.templates = templates;
            seen.firewalls = firewalls;
            self.changes.computers();
            tell_changed();
        }
    }

    /// Lists the computers each [`RECONCILE_EVERY`] while an event stream or a hub link is
    /// open and something opened them, until the server stops.
    pub(crate) async fn reconcile(self: Arc<Self>) {
        let mut watched = self.changes.watched();
        let mut every = time::interval(RECONCILE_EVERY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = every.tick() => {}
                () = self.stop.cancelled() => return,
            }
            tokio::select! {
                open = opened(&mut watched) => if !open { return },
                () = self.stop.cancelled() => return,
            }
            if self.opened.lock().await.is_none() {
                continue;
            }
            tokio::select! {
                listed = self.list() => if let Err(error) = listed {
                    tracing::debug!(%error, "could not list the computers");
                },
                () = self.stop.cancelled() => return,
            }
        }
    }

    /// Stops each computer idle past `[computers] idle_stop_minutes`, checked each
    /// [`IDLE_CHECK_EVERY`] until the server stops. A terminal in `terminals` running inside a
    /// computer keeps it busy.
    pub(crate) async fn stop_idle(self: Arc<Self>, terminals: Arc<Terminals>) {
        let mut every = time::interval(IDLE_CHECK_EVERY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = every.tick() => {}
                () = self.stop.cancelled() => return,
            }
            self.stop_idle_at(now_millis(), |computer| terminals.runs_inside(computer))
                .await;
        }
    }

    /// Stops the running computers that no viewer watches, that no run drives, that `busy`
    /// does not hold, and that nothing used for `[computers] idle_stop_minutes` before `now_ms`,
    /// and names them. Stops none with 0 minutes. Opens the computers when some are recorded,
    /// so those left running when the server last stopped stop too, but never installs the
    /// kernel.
    async fn stop_idle_at(
        self: &Arc<Self>,
        now_ms: u64,
        busy: impl Fn(ComputerId) -> bool,
    ) -> Vec<String> {
        let minutes = self.config.idle_stop_minutes;
        self.jobs.prune();
        let Some(computers) = self.recorded().await else {
            return Vec::new();
        };
        if let Err(error) = computers.expire_transfers().await {
            tracing::warn!(%error, "could not delete expired transfer files");
        }
        let listed = match computers.list().await {
            Ok(listed) => listed,
            Err(error) => {
                tracing::debug!(%error, "could not list the computers to stop idle ones");
                return Vec::new();
            }
        };
        let unused_since_ms = now_ms.saturating_sub(u64::from(minutes) * MILLIS_PER_MINUTE);
        let mut idle_stopped = Vec::new();
        let mut recovered = false;
        for computer in listed {
            let id = computer.record.id;
            match computers.reconcile_private(&computer, now_ms).await {
                Ok(true) => {
                    self.desktops.close(id);
                    self.codrives.forget(id);
                    recovered = true;
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(computer = %id, %error, "computer cleanup will retry");
                    continue;
                }
            }
            match computers.reconcile_firewall(&computer).await {
                Ok(true) => recovered = true,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(computer = %id, %error, "could not confirm the computer's firewall")
                }
            }
            if minutes == 0
                || !computer.state.is_some_and(ComputerState::is_up)
                || computer.record.used_ms > unused_since_ms
            {
                continue;
            }
            let name = computer.record.name;
            let in_use = || busy(id) || self.streams.viewed(id) || self.codrives.driven(id);
            match computers
                .stop_if_idle(&name, id, unused_since_ms, in_use)
                .await
            {
                Ok(true) => {
                    tracing::info!(computer = %name, idle_minutes = minutes, "stopped an idle computer");
                    self.desktops.close(id);
                    self.codrives.forget(id);
                    idle_stopped.push(name);
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(computer = %name, %error, "an idle computer did not stop");
                }
            }
        }
        if recovered || !idle_stopped.is_empty() {
            Arc::clone(self).relist();
        }
        idle_stopped
    }

    /// The registry, opened when it is not yet and some computer is recorded. `None` while the
    /// kernel is missing, which only an explicit install changes.
    async fn recorded(&self) -> Option<Arc<Computers>> {
        if let Some(computers) = self.opened.lock().await.clone() {
            return Some(computers);
        }
        let state_dir = self.state_dir.clone();
        let recorded = async {
            let records = spawn_blocking(move || ComputerStore::open(&state_dir)?.list()).await??;
            Ok::<_, ComputerRefusal>(!records.is_empty())
        };
        match recorded.await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                tracing::debug!(%error, "could not read the recorded computers");
                return None;
            }
        }
        match self.computers().await {
            Ok(computers) => Some(computers),
            Err(ComputerRefusal::RuntimeMissing) => None,
            Err(error) => {
                tracing::debug!(%error, "could not open the computers to stop idle ones");
                None
            }
        }
    }

    /// Brings this machine's copies of hub `hub`'s firewall profiles, while it manages the
    /// machine in `tenure`, to `profiles`, as [`Computers::sync_hub_profiles`] does, and tells
    /// the change. On a machine whose runtime is not installed the store alone takes them. A
    /// machine that holds no copy of the hub and is sent none opens nothing.
    pub(crate) async fn sync_hub_profiles(
        self: &Arc<Self>,
        hub: &str,
        tenure: &str,
        profiles: Vec<HubProfile>,
        unread: Vec<UnreadHubProfile>,
    ) -> Result<Vec<MirrorReport>, ComputerRefusal> {
        let (state_dir, from) = (self.state_dir.clone(), hub.to_owned());
        let holds_any = spawn_blocking(move || {
            let profiles = ComputerStore::open(&state_dir)?
                .profiles()
                .map_err(RegistryError::from)?;
            Ok::<_, ComputerRefusal>(profiles.iter().any(
                |profile| matches!(&profile.source, ProfileSource::Hub { hub, .. } if *hub == from),
            ))
        });
        if profiles.is_empty() && unread.is_empty() && !holds_any.await?? {
            return Ok(Vec::new());
        }
        let reports = match self.computers().await {
            Ok(computers) => {
                computers
                    .sync_hub_profiles(hub, tenure, &profiles, &unread)
                    .await?
            }
            Err(ComputerRefusal::RuntimeMissing) => {
                let (state_dir, hub, tenure) =
                    (self.state_dir.clone(), hub.to_owned(), tenure.to_owned());
                spawn_blocking(move || {
                    let mut store = ComputerStore::open(&state_dir)?;
                    Ok::<_, ComputerRefusal>(sync_stored_hub_profiles(
                        &mut store, &hub, &tenure, &profiles, &unread,
                    )?)
                })
                .await??
            }
            Err(error) => return Err(error),
        };
        Arc::clone(self).relist();
        Ok(reports)
    }

    /// Detaches every copy of a hub's firewall profile but those of a hub and tenure `kept`
    /// names, keeping their rules, and tells the change. Blocks.
    pub(crate) fn detach_hub_profiles(
        self: &Arc<Self>,
        kept: &[(&str, &str)],
    ) -> Result<usize, ComputerRefusal> {
        let detached = ComputerStore::open(&self.state_dir)?
            .detach_mirrors(kept)
            .map_err(RegistryError::from)?;
        for profile in &detached {
            tracing::info!(profile = %profile.id, name = %profile.name, "detached a hub firewall profile as its hub stopped managing this machine, keeping its rules");
        }
        if !detached.is_empty() {
            self.changes.computers();
        }
        Ok(detached.len())
    }

    /// Lists the computers in a task of its own, which tells the change a stop made.
    pub(super) fn relist(self: Arc<Self>) {
        tokio::spawn(async move {
            if let Err(error) = self.list().await {
                tracing::debug!(%error, "could not list the computers after a change");
                self.changes.computers();
            }
        });
    }

    pub(crate) async fn runtime(&self) -> Result<RuntimeStatus, ComputerRefusal> {
        Ok(self.status_of(&self.kernel().await?))
    }

    /// Starts the kernel download the user agreed to, unless it is installed or downloading,
    /// in a task a dropped request does not cancel. The download runs on until it ends, times
    /// out or the server stops, and each step of it moves the computers clock.
    pub(crate) async fn install(self: &Arc<Self>) -> Result<RuntimeStatus, ComputerRefusal> {
        let service = Arc::clone(self);
        tokio::spawn(async move { service.start_install().await }).await?
    }

    async fn start_install(self: Arc<Self>) -> Result<RuntimeStatus, ComputerRefusal> {
        let started = Install::Downloading {
            progress: Progress::of(Phase::Downloading),
        };
        let started_here = self.install.send_if_modified(|install| {
            let idle = !matches!(install, Install::Downloading { .. });
            if idle {
                *install = started.clone();
            }
            idle
        });
        if !started_here {
            return Err(ComputerRefusal::Installing);
        }
        let (url, download) = match self.kernel().await {
            Ok(Kernel::Missing { url, download }) => (url, download),
            Ok(Kernel::Installed) => {
                self.install.send_replace(Install::Idle);
                return Ok(self.status_of(&Kernel::Installed));
            }
            Err(error) => {
                self.install.send_replace(Install::Idle);
                return Err(error);
            }
        };
        self.changes.computers();
        let (stop, reporter) = (self.stop.clone(), Arc::clone(&self));
        let downloading = tokio::spawn(async move {
            let report = |moved: Progress| {
                reporter.install.send_modify(|install| {
                    if let Install::Downloading { progress } = install {
                        *progress = moved;
                    }
                });
            };
            tokio::select! {
                done = time::timeout(KERNEL_DOWNLOAD_TIMEOUT, download.accept(&report)) => {
                    done.map_err(|_| DownloadError::TimedOut)?
                }
                () = stop.cancelled() => Err(DownloadError::Stopped),
            }
        });
        let service = Arc::clone(&self);
        tokio::spawn(async move {
            let telling = tell(
                service.install.subscribe(),
                service.changes.clone(),
                service.stop.clone(),
            );
            let done = tokio::select! {
                biased;
                done = downloading => done,
                () = telling => return,
            };
            let done = match done {
                Ok(Ok(())) => Install::Idle,
                Ok(Err(error)) => Install::Failed {
                    error: error.to_string(),
                },
                Err(error) => Install::Failed {
                    error: DownloadError::Task(error).to_string(),
                },
            };
            if let Install::Failed { error } = &done {
                tracing::warn!(%error, "the computers' kernel did not install");
            }
            service.install.send_replace(done);
            service.changes.computers();
        });
        Ok(RuntimeStatus {
            installed: false,
            default_network: self.config.network,
            download: Some(url),
            install: started,
            failed: self.failed(),
        })
    }

    pub(crate) async fn node_builds(&self) -> Result<NodeBuilds, ComputerRefusal> {
        let (required, url) = self.required_node()?;
        Ok(NodeBuilds {
            required,
            archives: self.computers().await?.node_builds().await?,
            url,
            download: self.node_download.borrow().clone(),
        })
    }

    fn required_node(&self) -> Result<(RequiredBuild, String), ComputerRefusal> {
        #[cfg(debug_assertions)]
        if self.fake.is_some() {
            let required = RequiredBuild {
                version: CURRENT.to_owned(),
                protocol: COMPUTER_PROTOCOL_VERSION,
                asset: FAKE_NODE_ASSET.to_owned(),
            };
            return Ok((required, FAKE_NODE_ASSET.to_owned()));
        }
        let refused = |error: ArtifactError| ComputerRefusal::Request {
            status: StatusCode::CONFLICT,
            message: error.to_string(),
        };
        Ok((
            RequiredBuild::for_local_hub().map_err(refused)?,
            release::download_url().map_err(refused)?,
        ))
    }

    /// Starts downloading the build the user agreed to, unless it is here or downloading, in a
    /// task a dropped request does not cancel. Each step moves the computers clock.
    pub(crate) async fn download_node(self: &Arc<Self>) -> Result<NodeBuilds, ComputerRefusal> {
        let builds = self.node_builds().await?;
        let started = builds.archives.is_empty()
            && self.node_download.send_if_modified(|download| {
                let idle = !matches!(download, Install::Downloading { .. });
                if idle {
                    *download = Install::Downloading {
                        progress: Progress::of(Phase::Downloading),
                    };
                }
                idle
            });
        if started {
            self.changes.computers();
            let service = Arc::clone(self);
            tokio::spawn(async move {
                let telling = tell(
                    service.node_download.subscribe(),
                    service.changes.clone(),
                    service.stop.clone(),
                );
                let done = tokio::select! {
                    biased;
                    done = time::timeout(NODE_DOWNLOAD_TIMEOUT, service.fetch_node()) => done,
                    () = telling => return,
                };
                let error = match done {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error),
                    Err(_) => Some(NODE_DOWNLOAD_TIMED_OUT.to_owned()),
                };
                if let Some(error) = &error {
                    tracing::warn!(%error, "the computers' Caudra build did not download");
                }
                service.node_download.send_replace(match error {
                    Some(error) => Install::Failed { error },
                    None => Install::Idle,
                });
                service.changes.computers();
            });
        }
        Ok(NodeBuilds {
            download: self.node_download.borrow().clone(),
            ..builds
        })
    }

    async fn fetch_node(&self) -> Result<(), String> {
        #[cfg(debug_assertions)]
        if let Some(fake) = &self.fake {
            time::sleep(FAKE_DOWNLOAD).await;
            fake.backend.set_node_builds(vec![FAKE_NODE_DIGEST]);
            return Ok(());
        }
        let report = |moved: Progress| {
            self.node_download.send_modify(|download| {
                if let Install::Downloading { progress } = download {
                    *progress = moved;
                }
            });
        };
        let home = spawn_blocking(home::resolve)
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        release::download(home, &report)
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// The catalog's listed images, each with whether a new computer can start from it. While
    /// the kernel is missing, no image counts as on this machine.
    pub(crate) async fn images(&self) -> Result<Vec<ImageView>, ComputerRefusal> {
        let catalog = Catalog::new(&self.config.images)?;
        let computers = self.computers().await.ok();
        let mut views = Vec::with_capacity(catalog.images().len());
        for image in catalog.images() {
            let view = match &computers {
                Some(computers) => ImageView {
                    image: CatalogImage {
                        recommended_memory_mib: computers.recommended_memory_mib(image).await,
                        ..image.clone()
                    },
                    availability: computers.availability(image).await,
                    local_digest: computers.template_digest(image).await,
                },
                None => ImageView {
                    image: image.clone(),
                    availability: image.availability(false),
                    local_digest: None,
                },
            };
            if image.listed(view.availability) {
                views.push(view);
            }
        }
        Ok(views)
    }

    /// What the image archive at `archive` on this machine holds, and the catalog image it is.
    pub(crate) async fn inspect_archive(
        &self,
        archive: PathBuf,
    ) -> Result<ArchiveView, ComputerRefusal> {
        let catalog = Catalog::new(&self.config.images)?;
        let path = archive.clone();
        let summary = spawn_blocking(move || archive::inspect(&path)).await??;
        let matched = catalog.images().iter().find_map(|image| {
            let chosen = summary.choose(&archive, &image.reference).ok()?;
            Some((image, chosen.index))
        });
        let shown = summary.images.get(matched.map_or(0, |(_, index)| index));
        Ok(ArchiveView {
            size_bytes: summary.size_bytes,
            references: summary.references(),
            title: shown.and_then(|image| image.title.clone()),
            recommended_memory_mib: shown
                .and_then(|image| image.recommended_memory_mib)
                .or_else(|| matched?.0.recommended_memory_mib),
            image_id: matched.map(|(image, _)| image.id.clone()),
        })
    }

    /// Starts creating a computer in a task a dropped request does not cancel, and answers once
    /// it lists as being created, or with the refusal that came first. A create that fails
    /// after that stays in [`RuntimeStatus::failed`].
    pub(crate) async fn begin_create(
        self: &Arc<Self>,
        request: CreateRequest,
    ) -> Result<Computer, ComputerRefusal> {
        let computers = self.computers().await?;
        let (accept, accepted) = oneshot::channel();
        let service = Arc::clone(self);
        let creating = tokio::spawn(async move {
            let mut listed = false;
            let created = computers
                .create_then(
                    request.clone(),
                    |computer| {
                        listed = true;
                        lock(&service.failures).retain(|_, failed| failed.name != request.name);
                        let _ = accept.send(computer);
                    },
                    |error, downloaded| {
                        tracing::warn!(computer = %request.name, image = %request.image, downloaded, %error, "a computer was not created");
                        let failed = FailedCreate {
                            id: ComputerId::generate(),
                            name: request.name.clone(),
                            image: request.image.clone(),
                            archive: request.archive.as_deref().map(file_name),
                            space: request.space,
                            error: error.to_string(),
                            downloaded,
                            request: request.clone(),
                        };
                        lock(&service.failures).insert(failed.id, failed);
                    },
                )
                .await;
            if listed {
                service.relist();
            }
            created
        });
        match accepted.await {
            Ok(computer) => {
                self.changes.computers();
                Ok(computer)
            }
            Err(_) => Ok(creating.await??),
        }
    }

    /// Creates again the computer whose create failed, with the same settings.
    pub(crate) async fn retry_create(
        self: &Arc<Self>,
        name: String,
    ) -> Result<Computer, ComputerRefusal> {
        let failed = lock(&self.failures)
            .values()
            .find(|failed| failed.name == name)
            .map(|failed| failed.request.clone());
        match failed {
            Some(request) => self.begin_create(request).await,
            None => Err(ComputerStoreError::Unknown(name).into()),
        }
    }

    /// Cancels the create of computer `name` under way here.
    pub(crate) async fn cancel_create(&self, name: String) -> Result<(), ComputerRefusal> {
        match self.computers().await?.cancel_create(&name) {
            true => Ok(()),
            false => Err(ComputerStoreError::Unknown(name).into()),
        }
    }

    /// Forgets failed create `id`, and says whether there was one.
    pub(crate) fn dismiss_failed(&self, id: ComputerId) -> bool {
        let dismissed = lock(&self.failures).remove(&id).is_some();
        if dismissed {
            self.changes.computers();
        }
        dismissed
    }

    fn failed(&self) -> Vec<FailedCreate> {
        lock(&self.failures).values().cloned().collect()
    }

    async fn kernel(&self) -> Result<Kernel, ComputerRefusal> {
        #[cfg(debug_assertions)]
        if let Some(fake) = &self.fake {
            return Ok(match fake.installed.load(Ordering::Relaxed) {
                true => Kernel::Installed,
                false => Kernel::Missing {
                    url: kernel::download_url()?,
                    download: Download::Fake(Arc::clone(fake)),
                },
            });
        }
        let home = spawn_blocking(home::resolve).await??;
        Ok(
            match spawn_blocking(move || kernel::status(&home)).await?? {
                KernelStatus::Installed(_) => Kernel::Installed,
                KernelStatus::Missing(offer) => Kernel::Missing {
                    url: offer.url().to_owned(),
                    download: Download::Offer(offer),
                },
            },
        )
    }

    /// Where `kernel` and its download stand, forgetting a failed download once a kernel is
    /// installed after all.
    fn status_of(&self, kernel: &Kernel) -> RuntimeStatus {
        let download = match kernel {
            Kernel::Installed => {
                self.install.send_if_modified(|install| {
                    let failed = matches!(install, Install::Failed { .. });
                    if failed {
                        *install = Install::Idle;
                    }
                    failed
                });
                None
            }
            Kernel::Missing { url, .. } => Some(url.clone()),
        };
        RuntimeStatus {
            installed: download.is_none(),
            default_network: self.config.network,
            download,
            install: self.install.borrow().clone(),
            failed: self.failed(),
        }
    }
}

/// Moves the computers clock on each change `watched` sees, at most once each
/// [`PROGRESS_EVERY`], until the server stops.
async fn tell<T>(mut watched: watch::Receiver<T>, changes: NodeChanges, stop: CancellationToken) {
    loop {
        tokio::select! {
            changed = watched.changed() => if changed.is_err() { return },
            () = stop.cancelled() => return,
        }
        changes.computers();
        tokio::select! {
            () = time::sleep(PROGRESS_EVERY) => {}
            () = stop.cancelled() => return,
        }
    }
}

/// `listed` as it tells a change: a create's phase does, how far it moved does not, which
/// [`tell`] tells instead.
fn settled(listed: &[Computer]) -> Vec<Computer> {
    listed
        .iter()
        .cloned()
        .map(|mut computer| {
            computer.progress = computer
                .progress
                .map(|progress| Progress::of(progress.phase));
            computer
        })
        .collect()
}

/// Waits until an event stream is open, and says whether one may still open.
async fn opened(watched: &mut watch::Receiver<(bool, usize)>) -> bool {
    watched
        .wait_for(|(streams, links)| *streams || *links > 0)
        .await
        .is_ok()
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use caudra_computer::archive::write_labeled_archive;
    use caudra_computer::catalog::MEMORY_LABEL;
    use caudra_computer::firewall::Policy;
    use caudra_computer::registry::{CreateRequest, FirewallAction, USER_CREATOR};
    use caudra_config::computers::ComputerImageEntry;
    use caudra_storage::computers::FirewallSource;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::*;

    const IDLE_MINUTES: u32 = 30;
    const NAME: &str = "dev";
    const IMAGE: &str = "ubuntu:24.04";
    const DESKTOP_ID: &str = "desktop-ubuntu";
    const ARCHIVED_DESKTOP: &str = "caudra/computer-desktop-ubuntu:local";
    const PREVIEW_ID: &str = "dev-kali";
    const CONFIGURED_ID: &str = "mine";
    const CONFIGURED_REF: &str = "registry.example/mine:1";
    const ARCHIVE: &str = "image.tar";
    /// More than the catalog's desktop recommends.
    const LABELED_MEMORY_MIB: u32 = 4096;

    struct Rig {
        _state: TempDir,
        service: Arc<ComputerService>,
        changes: NodeChanges,
        stop: CancellationToken,
    }

    impl Rig {
        /// A service whose in-memory kernel is missing, and whose download fails when `fails`.
        fn missing(fails: bool) -> Self {
            let state = TempDir::new().unwrap();
            let (changes, stop) = (NodeChanges::default(), CancellationToken::new());
            let mut service = ComputerService::new(
                StateDir::from_path(state.path().to_owned()),
                ComputersConfig::default(),
                changes.clone(),
                stop.clone(),
            );
            let fake = Arc::get_mut(service.fake.as_mut().unwrap()).unwrap();
            fake.installed.store(false, Ordering::Relaxed);
            fake.fails = fails;
            Self {
                _state: state,
                service: Arc::new(service),
                changes,
                stop,
            }
        }

        fn fake(&self) -> &FakeKernel {
            self.service.fake.as_deref().unwrap()
        }

        /// Where the kernel stands once its download ended.
        async fn settled(&self) -> RuntimeStatus {
            let mut counts = self.changes.subscribe();
            loop {
                let status = self.service.runtime().await.unwrap();
                if !matches!(status.install, Install::Downloading { .. }) {
                    return status;
                }
                counts.changed().await.unwrap();
            }
        }
    }

    fn request() -> CreateRequest {
        CreateRequest {
            name: NAME.to_owned(),
            image: IMAGE.to_owned(),
            created_by: USER_CREATOR.to_owned(),
            ..CreateRequest::default()
        }
    }

    fn run<F: Future>(future: F) -> F::Output {
        Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn external_firewall_edits_and_confirmations_notify_watchers_once() {
        let rig = Rig::missing(false);
        run(async {
            rig.fake().installed.store(true, Ordering::Relaxed);
            let computers = rig.service.computers().await.unwrap();
            let computer = computers.create(request()).await.unwrap();
            rig.service.list().await.unwrap();
            let mut changes = rig.changes.subscribe();
            let mut store = ComputerStore::open(&rig.service.state_dir).unwrap();
            let id = computer.record.id;
            let policy = FirewallSource::Own(Policy::offline().to_json().unwrap());
            let initial = store.firewall(id).unwrap().unwrap().revision;
            let revision = store.set_firewall(id, initial, &policy).unwrap();
            rig.service.list().await.unwrap();
            assert!(changes.has_changed().unwrap());
            changes.borrow_and_update();
            store
                .confirm_firewall(id, computer.lifecycle.boot, revision)
                .unwrap();
            rig.service.list().await.unwrap();
            assert!(changes.has_changed().unwrap());
            changes.borrow_and_update();
            computers
                .firewall_action(FirewallAction::CreateProfile {
                    name: NAME.to_owned(),
                    policy: Policy::offline(),
                })
                .await
                .unwrap();
            rig.service.list().await.unwrap();
            assert!(changes.has_changed().unwrap());
            changes.borrow_and_update();
            rig.service.list().await.unwrap();
            assert!(!changes.has_changed().unwrap());
        });
    }

    #[test]
    fn a_missing_kernel_lists_no_computers_and_offers_its_download() {
        let rig = Rig::missing(false);

        let (listed, runtime) = run(async {
            (
                rig.service.list().await.unwrap(),
                rig.service.runtime().await.unwrap(),
            )
        });

        assert!(listed.is_empty());
        assert!(!runtime.installed);
        assert_eq!(runtime.download, Some(kernel::download_url().unwrap()));
        assert_eq!(runtime.install, Install::Idle);
    }

    #[test]
    fn a_second_install_while_downloading_is_refused() {
        let rig = Rig::missing(false);

        let (first, second) = run(async {
            let first = rig.service.install().await.unwrap();
            (first, rig.service.install().await)
        });

        assert!(matches!(first.install, Install::Downloading { .. }));
        assert!(matches!(second, Err(ComputerRefusal::Installing)));
    }

    #[test]
    fn an_install_downloads_the_kernel_and_opens_the_computers() {
        let rig = Rig::missing(false);

        let (settled, listed) = run(async {
            rig.service.install().await.unwrap();
            let settled = rig.settled().await;
            (settled, rig.service.computers().await.map(drop))
        });

        assert!(settled.installed);
        assert_eq!(settled.download, None);
        assert_eq!(settled.install, Install::Idle);
        assert!(listed.is_ok());
    }

    #[test_case(true, false, DownloadError::Fake; "a_failed_download")]
    #[test_case(false, true, DownloadError::Stopped; "a_server_that_stops")]
    fn an_install_fails_on(fails: bool, stops: bool, error: DownloadError) {
        let rig = Rig::missing(fails);

        let settled = run(async {
            rig.service.install().await.unwrap();
            if stops {
                rig.stop.cancel();
            }
            rig.settled().await
        });

        assert!(!settled.installed);
        assert_eq!(
            settled.install,
            Install::Failed {
                error: error.to_string()
            }
        );
    }

    #[test]
    fn a_failed_install_is_forgotten_once_the_kernel_is_installed() {
        let rig = Rig::missing(true);

        let status = run(async {
            rig.service.install().await.unwrap();
            rig.settled().await;
            rig.fake().installed.store(true, Ordering::Relaxed);
            rig.service.runtime().await.unwrap()
        });

        assert!(status.installed);
        assert_eq!(status.install, Install::Idle);
    }

    /// A running computer last used `minutes_unused` ago, where it idles after
    /// [`IDLE_MINUTES`] or never with `idle_stop_minutes`, stops unless a terminal runs inside.
    #[test_case(IDLE_MINUTES, IDLE_MINUTES, false, true ; "an_idle_computer")]
    #[test_case(IDLE_MINUTES, IDLE_MINUTES - 1, false, false ; "one_used_lately")]
    #[test_case(IDLE_MINUTES, IDLE_MINUTES, true, false ; "one_a_terminal_runs_inside")]
    #[test_case(0, IDLE_MINUTES, false, false ; "with_idle_stop_off")]
    fn idle_stop_stops_a_running_computer(
        idle_stop_minutes: u32,
        minutes_unused: u32,
        terminal: bool,
        stops: bool,
    ) {
        let state = TempDir::new().unwrap();
        let service = Arc::new(ComputerService::new(
            StateDir::from_path(state.path().to_owned()),
            ComputersConfig {
                idle_stop_minutes,
                ..ComputersConfig::default()
            },
            NodeChanges::default(),
            CancellationToken::new(),
        ));

        let (idle_stopped, after) = run(async {
            let created = service
                .mutate(|computers| async move { Ok(computers.create(request()).await?) })
                .await
                .unwrap();
            let now = created.record.used_ms + u64::from(minutes_unused) * MILLIS_PER_MINUTE;
            let idle_stopped = service.stop_idle_at(now, |_| terminal).await;
            let after = service.computers().await.unwrap().get(NAME).await.unwrap();
            (idle_stopped, after.state)
        });

        assert_eq!(
            idle_stopped,
            stops
                .then(|| NAME.to_owned())
                .into_iter()
                .collect::<Vec<_>>()
        );
        assert_eq!(after.is_some_and(ComputerState::is_up), !stops);
    }

    #[test]
    fn a_computer_left_running_stops_once_idle_after_a_restart() {
        let state = TempDir::new().unwrap();
        let config = ComputersConfig {
            idle_stop_minutes: IDLE_MINUTES,
            ..ComputersConfig::default()
        };
        let service = |backend: Option<Arc<FakeBackend>>| {
            let mut service = ComputerService::new(
                StateDir::from_path(state.path().to_owned()),
                config.clone(),
                NodeChanges::default(),
                CancellationToken::new(),
            );
            if let Some(backend) = backend {
                service.fake = Some(Arc::new(FakeKernel {
                    backend,
                    desktops: Arc::default(),
                    installed: AtomicBool::new(true),
                    fails: false,
                }));
            }
            Arc::new(service)
        };
        let before = service(None);

        let (idle_stopped, after) = run(async {
            let created = before
                .mutate(|computers| async move { Ok(computers.create(request()).await?) })
                .await
                .unwrap();
            let restarted = service(before.fake_backend().cloned());
            let now = created.record.used_ms + u64::from(IDLE_MINUTES) * MILLIS_PER_MINUTE;
            let idle_stopped = restarted.stop_idle_at(now, |_| false).await;
            let after = restarted.computers().await.unwrap().get(NAME).await;
            (idle_stopped, after.unwrap().state)
        });

        assert_eq!(idle_stopped, [NAME]);
        assert_eq!(after.map(ComputerState::is_up), Some(false));
    }

    /// The built-in catalog's desktop image, which recommends less than [`LABELED_MEMORY_MIB`].
    fn catalog_desktop() -> CatalogImage {
        let catalog = Catalog::new(&[]).unwrap();
        let desktop = catalog.images().iter().find(|image| image.id == DESKTOP_ID);
        let desktop = desktop.unwrap().clone();
        assert!(
            desktop
                .recommended_memory_mib
                .is_some_and(|mib| mib < LABELED_MEMORY_MIB)
        );
        desktop
    }

    fn memory_labeled(mib: u32) -> ImageInfo {
        ImageInfo {
            labels: BTreeMap::from([(MEMORY_LABEL.to_owned(), mib.to_string())]),
            ..ImageInfo::default()
        }
    }

    #[test]
    fn an_image_on_this_machine_recommends_the_memory_its_label_says() {
        let state = TempDir::new().unwrap();
        let configured = ComputerImageEntry {
            id: CONFIGURED_ID.to_owned(),
            reference: CONFIGURED_REF.to_owned(),
            title: None,
            description: None,
        };
        let service = ComputerService::new(
            StateDir::from_path(state.path().to_owned()),
            ComputersConfig {
                images: vec![configured],
                ..ComputersConfig::default()
            },
            NodeChanges::default(),
            CancellationToken::new(),
        );
        let backend = service.fake_backend().unwrap();
        backend.add_image(
            &catalog_desktop().pull_reference(),
            memory_labeled(LABELED_MEMORY_MIB),
        );
        backend.add_image(CONFIGURED_REF, memory_labeled(LABELED_MEMORY_MIB));

        let images = run(service.images()).unwrap();

        let recommended = |id: &str| {
            let view = images.iter().find(|view| view.image.id == id).unwrap();
            view.image.recommended_memory_mib
        };
        assert_eq!(recommended(DESKTOP_ID), Some(LABELED_MEMORY_MIB));
        assert_eq!(recommended(CONFIGURED_ID), Some(LABELED_MEMORY_MIB));
    }

    #[test]
    fn the_fake_desktop_is_local_after_setup_even_without_a_native_download() {
        let rig = Rig::missing(false);
        let desktop = || {
            run(rig.service.images())
                .unwrap()
                .into_iter()
                .find(|view| view.image.id == DESKTOP_ID)
                .unwrap()
        };
        let before = desktop();
        assert_eq!(before.availability, before.image.availability(false));
        assert_eq!(before.local_digest, None);

        rig.fake().installed.store(true, Ordering::Relaxed);
        let local = desktop();
        let digest = before
            .image
            .digest
            .as_deref()
            .unwrap_or(FAKE_DESKTOP_DIGEST);
        assert_eq!(local.availability, Availability::Local);
        assert_eq!(local.local_digest.as_deref(), Some(digest));
    }

    #[test]
    fn a_preview_image_is_listed_once_loaded() {
        let state = TempDir::new().unwrap();
        let service = ComputerService::new(
            StateDir::from_path(state.path().to_owned()),
            ComputersConfig::default(),
            NodeChanges::default(),
            CancellationToken::new(),
        );
        let listed = || {
            run(service.images())
                .unwrap()
                .iter()
                .any(|view| view.image.id == PREVIEW_ID)
        };
        assert!(!listed());

        let preview = Catalog::new(&[]).unwrap().resolve(PREVIEW_ID);
        let backend = service.fake_backend().unwrap();
        backend.add_image(&preview.reference, ImageInfo::default());

        assert!(listed());
    }

    #[test_case(None ; "the_catalogs_without_a_label")]
    #[test_case(Some(LABELED_MEMORY_MIB) ; "its_own_label")]
    fn an_archive_recommends_memory(label: Option<u32>) {
        let rig = Rig::missing(false);
        let directory = TempDir::new().unwrap();
        let archive = directory.path().join(ARCHIVE);
        let memory = label.map(|mib| mib.to_string());
        let labels: Vec<(&str, &str)> = memory
            .iter()
            .map(|mib| (MEMORY_LABEL, mib.as_str()))
            .collect();
        write_labeled_archive(&archive, ARCHIVED_DESKTOP, &labels).unwrap();

        let inspected = run(rig.service.inspect_archive(archive)).unwrap();

        assert_eq!(inspected.image_id.as_deref(), Some(DESKTOP_ID));
        assert_eq!(
            inspected.recommended_memory_mib,
            label.or(catalog_desktop().recommended_memory_mib)
        );
    }
}
