//! A node's computers: the registry over `caudra.db` and the backend, opened on first use, the
//! guest kernel's consent download, and the clock the event stream tells as computers change.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_computer::backend::{ComputerBackend, ComputerState};
#[cfg(debug_assertions)]
use caudra_computer::fake::FakeBackend;
use caudra_computer::microsandbox::{MicrosandboxBackend, OpenError};
use caudra_computer::registry::{Computer, Computers, Opened};
#[cfg(not(test))]
use caudra_computer::runtime::home;
use caudra_computer::runtime::kernel::{self, KernelStatus};
use caudra_config::ComputersConfig;
use caudra_storage::StateDir;
use caudra_storage::computers::ComputerStore;
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{self, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::ComputerRefusal;
use crate::link::spawn_blocking;
use crate::node::NodeChanges;

/// Set to `1` in a debug build, computers run on the in-memory backend, for the web e2e tests.
#[cfg(debug_assertions)]
const FAKE_VAR: &str = "CAUDRA_COMPUTERS_FAKE";
#[cfg(debug_assertions)]
const FAKE_ON: &str = "1";
/// How often the computers are listed again once opened, to tell what changed elsewhere: a
/// computer that crashed, or one `caudra computer` started or removed.
const RECONCILE_EVERY: Duration = Duration::from_secs(15);
#[cfg(test)]
const TEST_HOME: &str = "msb";

/// Where the guest kernel stands, and its download.
#[derive(Debug, Serialize)]
pub(crate) struct RuntimeStatus {
    pub installed: bool,
    /// What a consent downloads, while the kernel is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<String>,
    pub install: Install,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Install {
    #[default]
    Idle,
    Downloading,
    Failed {
        error: String,
    },
}

pub(crate) struct ComputerService {
    state_dir: StateDir,
    config: ComputersConfig,
    changes: NodeChanges,
    #[cfg(debug_assertions)]
    fake: bool,
    #[cfg(test)]
    home: PathBuf,
    opened: AsyncMutex<Option<Arc<Computers>>>,
    /// Each computer's state as last listed, oldest first.
    seen: Mutex<Vec<(String, Option<ComputerState>)>>,
    install: Mutex<Install>,
}

impl ComputerService {
    /// Computers recorded in `state_dir`'s `caudra.db`, which tell `changes` as they change.
    /// Tests run them on the in-memory backend, with the kernel looked for in `state_dir`.
    pub(crate) fn new(state_dir: StateDir, config: ComputersConfig, changes: NodeChanges) -> Self {
        Self {
            #[cfg(debug_assertions)]
            fake: cfg!(test) || std::env::var(FAKE_VAR).is_ok_and(|value| value == FAKE_ON),
            #[cfg(test)]
            home: state_dir.persistent_path().join(TEST_HOME),
            state_dir,
            config,
            changes,
            opened: AsyncMutex::default(),
            seen: Mutex::default(),
            install: Mutex::default(),
        }
    }

    pub(crate) fn config(&self) -> &ComputersConfig {
        &self.config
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
        let computers = Arc::new(computers);
        *opened = Some(Arc::clone(&computers));
        Ok(computers)
    }

    async fn backend(&self) -> Result<Arc<dyn ComputerBackend>, ComputerRefusal> {
        #[cfg(debug_assertions)]
        if self.fake {
            return Ok(Arc::new(FakeBackend::new()));
        }
        let home = self.home().await?;
        match spawn_blocking(move || MicrosandboxBackend::open_in(home)).await? {
            Ok(backend) => Ok(Arc::new(backend)),
            Err(OpenError::KernelMissing(_)) => Err(ComputerRefusal::RuntimeMissing),
            Err(error) => Err(ComputerRefusal::Open(error)),
        }
    }

    #[cfg(test)]
    async fn home(&self) -> Result<PathBuf, ComputerRefusal> {
        Ok(self.home.clone())
    }

    #[cfg(not(test))]
    async fn home(&self) -> Result<PathBuf, ComputerRefusal> {
        Ok(spawn_blocking(home::resolve).await??)
    }

    /// Every computer, telling a change in which there are or how they stand.
    pub(crate) async fn list(&self) -> Result<Vec<Computer>, ComputerRefusal> {
        let listed = self.computers().await?.list().await?;
        self.observe(&listed);
        Ok(listed)
    }

    /// Tells the change just made, which listing again finds, or tells it anyway when the
    /// list fails.
    pub(crate) async fn changed(&self) {
        if let Err(error) = self.list().await {
            tracing::debug!(%error, "could not list the computers after a change");
            self.changes.computers();
        }
    }

    fn observe(&self, listed: &[Computer]) {
        let states: Vec<(String, Option<ComputerState>)> = listed
            .iter()
            .map(|computer| (computer.record.name.clone(), computer.state))
            .collect();
        let mut seen = lock(&self.seen);
        if *seen != states {
            *seen = states;
            self.changes.computers();
        }
    }

    /// Lists the computers each [`RECONCILE_EVERY`] once something opened them, until `stop`.
    pub(crate) async fn reconcile(self: Arc<Self>, stop: CancellationToken) {
        let mut every = time::interval(RECONCILE_EVERY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = every.tick() => {}
                () = stop.cancelled() => return,
            }
            let Some(computers) = self.opened.lock().await.clone() else {
                continue;
            };
            match computers.list().await {
                Ok(listed) => self.observe(&listed),
                Err(error) => tracing::debug!(%error, "could not list the computers"),
            }
        }
    }

    pub(crate) async fn runtime(&self) -> Result<RuntimeStatus, ComputerRefusal> {
        Ok(self.status_of(&self.kernel().await?))
    }

    /// Starts the kernel download the user agreed to, unless it is installed or downloading.
    /// The download runs on, and each step of it moves the computers clock.
    pub(crate) async fn install(self: &Arc<Self>) -> Result<RuntimeStatus, ComputerRefusal> {
        let kernel = self.kernel().await?;
        let KernelStatus::Missing(offer) = kernel else {
            return Ok(self.status_of(&kernel));
        };
        {
            let mut install = lock(&self.install);
            if *install == Install::Downloading {
                return Err(ComputerRefusal::Installing);
            }
            *install = Install::Downloading;
        }
        let status = RuntimeStatus {
            installed: false,
            download: Some(offer.url().to_owned()),
            install: Install::Downloading,
        };
        self.changes.computers();
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let done = match offer.accept().await {
                Ok(path) => {
                    tracing::info!(path = %path.display(), "installed the computers' kernel");
                    Install::Idle
                }
                Err(error) => {
                    tracing::warn!(%error, "the computers' kernel did not install");
                    Install::Failed {
                        error: error.to_string(),
                    }
                }
            };
            *lock(&service.install) = done;
            service.changes.computers();
        });
        Ok(status)
    }

    async fn kernel(&self) -> Result<KernelStatus, ComputerRefusal> {
        let home = self.home().await?;
        Ok(spawn_blocking(move || kernel::status(&home)).await??)
    }

    fn status_of(&self, kernel: &KernelStatus) -> RuntimeStatus {
        RuntimeStatus {
            installed: matches!(kernel, KernelStatus::Installed(_)),
            download: match kernel {
                KernelStatus::Installed(_) => None,
                KernelStatus::Missing(offer) => Some(offer.url().to_owned()),
            },
            install: lock(&self.install).clone(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
