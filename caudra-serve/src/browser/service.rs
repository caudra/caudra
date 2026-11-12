//! One browser per project, started on first use and stopped once idle, and the Chrome for
//! Testing download the user consented to.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_browser::agent::{self, AgentRequest};
use caudra_browser::devtools::Assets;
use caudra_browser::discover::{self, Places};
use caudra_browser::download::{self, CFT_INDEX};
use caudra_browser::tabs::Files;
use caudra_browser::wire::{BrowserStatus, InstallProgress, ServerMessage, TabSummary};
use caudra_browser::{BrowserError, Flavor, Found, Launch, Sandbox, Supervisor};
use caudra_storage::StateDir;
use serde::Serialize;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio::{task, time};
use tokio_util::sync::CancellationToken;

use crate::node::NodeChanges;

/// How long a browser nobody watches and the agent does not call keeps running.
pub(crate) const IDLE_STOP: Duration = Duration::from_secs(5 * 60);
const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// How often a download's progress reaches the event stream, however often it moves.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
const BROWSER_DIRECTORY: &str = "browser";
const CACHE_DIRECTORY: &str = "cache";
const PROFILES_DIRECTORY: &str = "profiles";
const FILES_DIRECTORY: &str = "files";
const DOWNLOADS_DIRECTORY: &str = "downloads";
const UPLOADS_DIRECTORY: &str = "uploads";
const LOG_FILE: &str = "caudra-browser.log";

pub(crate) struct Browsers {
    /// `<state>/browser`: one profile and one files directory per project.
    root: PathBuf,
    /// Where consented downloads go and discovery looks for them.
    cache: PathBuf,
    configured: Option<PathBuf>,
    sandbox: Sandbox,
    index: String,
    supervisors: Mutex<HashMap<String, Arc<Supervisor>>>,
    /// The projects whose browser a page asked about or one started for, which the event
    /// stream tells of.
    known: Mutex<BTreeSet<String>>,
    install: watch::Sender<InstallProgress>,
    assets: Assets,
    /// Told as a project becomes known, its tabs change, its browser starts or stops, or the
    /// download moves on.
    changes: NodeChanges,
}

/// One known project's browser, as the event stream tells it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct BrowserState {
    pub project: String,
    pub running: bool,
    pub tabs: Vec<TabSummary>,
    pub install: InstallProgress,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Browsers {
    /// Browsers under `storage`, downloads in its own cache until [`Self::configured`] names
    /// Caudra's.
    pub(crate) fn new(storage: &StateDir) -> Self {
        let root = storage.persistent_path().join(BROWSER_DIRECTORY);
        Self {
            cache: root.join(CACHE_DIRECTORY),
            root,
            configured: None,
            sandbox: Sandbox::of_this_machine(false),
            index: CFT_INDEX.to_owned(),
            supervisors: Mutex::default(),
            known: Mutex::default(),
            install: watch::Sender::default(),
            assets: Assets::default(),
            changes: NodeChanges::default(),
        }
    }

    /// Tells `changes` what changed from now on.
    pub(crate) fn telling(mut self, changes: NodeChanges) -> Self {
        self.changes = changes;
        self
    }

    pub(crate) fn configured(
        mut self,
        executable: Option<PathBuf>,
        cache: PathBuf,
        allow_unsandboxed: bool,
    ) -> Self {
        self.configured = executable;
        self.cache = cache.join(BROWSER_DIRECTORY);
        self.sandbox = Sandbox::of_this_machine(allow_unsandboxed);
        self
    }

    #[cfg(test)]
    pub(crate) fn sandboxed(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = sandbox;
        self
    }

    #[cfg(test)]
    pub(crate) fn indexed_at(mut self, index: String) -> Self {
        self.index = index;
        self
    }

    pub(crate) fn assets(&self) -> &Assets {
        &self.assets
    }

    /// Where discovery looks: `executable` when set, then this machine's browsers, then the
    /// downloads under `cache`, Caudra's cache directory.
    pub(crate) fn places(executable: Option<PathBuf>, cache: &Path) -> Places {
        Places::of_this_machine(executable, cache.join(BROWSER_DIRECTORY))
    }

    fn find(&self) -> Result<Found, BrowserError> {
        Ok(discover::discover(&Places::of_this_machine(
            self.configured.clone(),
            self.cache.clone(),
        ))?)
    }

    /// Why no browser can start, with what fixes it.
    pub(crate) fn unavailable(&self) -> Option<String> {
        match self.sandbox.unsandboxed() {
            Err(refused) => Some(refused.to_string()),
            Ok(_) => self.find().err().map(|error| error.to_string()),
        }
    }

    /// Project `id`'s browser, not started yet when nothing used it. A browser found since the
    /// last one stopped replaces it.
    pub(crate) fn supervisor(&self, id: &str) -> Result<Arc<Supervisor>, BrowserError> {
        let found = self.find()?;
        let mut supervisors = locked(&self.supervisors);
        if let Some(existing) = supervisors.get(id)
            && (existing.executable() == &found || existing.current().is_some())
        {
            return Ok(Arc::clone(existing));
        }
        let supervisor = Supervisor::new(self.launch(id, found));
        supervisors.insert(id.to_owned(), Arc::clone(&supervisor));
        drop(supervisors);
        locked(&self.known).insert(id.to_owned());
        self.tell_tabs(&supervisor);
        self.changes.browsers();
        Ok(supervisor)
    }

    /// Tells of project `id`'s browser from now on.
    fn know(&self, id: &str) {
        if locked(&self.known).insert(id.to_owned()) {
            self.changes.browsers();
        }
    }

    /// Tells the changes each time `supervisor` publishes its tabs, restarts or gives up, until
    /// it goes. Tells nothing off a runtime, as in a test that never starts a browser.
    fn tell_tabs(&self, supervisor: &Supervisor) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let mut events = supervisor.subscribe();
        let changes = self.changes.clone();
        runtime.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(message) => {
                        if matches!(
                            *message,
                            ServerMessage::Tabs { .. }
                                | ServerMessage::Restarted { .. }
                                | ServerMessage::Error { .. }
                        ) {
                            changes.browsers();
                        }
                    }
                    Err(RecvError::Lagged(_)) => changes.browsers(),
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    /// The projects whose browser the event stream tells of.
    pub(crate) fn known(&self) -> BTreeSet<String> {
        locked(&self.known).clone()
    }

    /// Every known project's browser, ordered by project.
    pub(crate) fn states(&self) -> Vec<BrowserState> {
        let known: Vec<String> = locked(&self.known).iter().cloned().collect();
        let install = self.install.borrow().clone();
        known
            .into_iter()
            .map(|project| {
                let browser = self
                    .running(&project)
                    .and_then(|supervisor| supervisor.current());
                BrowserState {
                    running: browser.is_some(),
                    tabs: browser
                        .map(|browser| browser.summaries())
                        .unwrap_or_default(),
                    install: install.clone(),
                    project,
                }
            })
            .collect()
    }

    /// Project `id`'s browser while it runs.
    pub(crate) fn running(&self, id: &str) -> Option<Arc<Supervisor>> {
        locked(&self.supervisors)
            .get(id)
            .filter(|supervisor| supervisor.current().is_some())
            .cloned()
    }

    fn launch(&self, id: &str, executable: Found) -> Launch {
        let profile = self.root.join(PROFILES_DIRECTORY).join(id);
        let files = self.root.join(FILES_DIRECTORY).join(id);
        Launch {
            executable,
            log: profile.join(LOG_FILE),
            profile,
            files: Files {
                downloads: files.join(DOWNLOADS_DIRECTORY),
                uploads: files.join(UPLOADS_DIRECTORY),
            },
            sandbox: self.sandbox.clone(),
        }
    }

    /// Project `id`'s browser, which the event stream tells of from now on.
    pub(crate) fn status(&self, id: &str) -> BrowserStatus {
        self.know(id);
        let found = self.find();
        let browser = self.running(id).and_then(|supervisor| supervisor.current());
        let sandbox = self.sandbox.unsandboxed();
        BrowserStatus {
            devtools: found
                .as_ref()
                .is_ok_and(|found| found.flavor == Flavor::Full),
            missing: found.as_ref().err().map(ToString::to_string),
            refused: sandbox.err().map(|refused| refused.to_string()),
            unsandboxed: sandbox
                .ok()
                .flatten()
                .map(|blocker| blocker.cause().to_owned()),
            executable: found.ok(),
            running: browser.is_some(),
            tabs: browser
                .map(|browser| browser.summaries())
                .unwrap_or_default(),
            install: self.install.borrow().clone(),
        }
    }

    /// Downloads `flavor` in the background, unless a download is under way.
    pub(crate) fn install(self: &Arc<Self>, flavor: Flavor) -> bool {
        let started = self.install.send_if_modified(|progress| {
            let idle = !progress.is_busy();
            if idle {
                *progress = InstallProgress::Resolving;
            }
            idle
        });
        if started {
            self.changes.browsers();
            task::spawn(tell_progress(
                self.install.subscribe(),
                self.changes.clone(),
            ));
            let browsers = Arc::clone(self);
            task::spawn_blocking(move || {
                if let Err(error) =
                    download::install(&browsers.index, &browsers.cache, flavor, &browsers.install)
                {
                    tracing::warn!(%error, ?flavor, "browser download failed");
                    browsers.install.send_replace(InstallProgress::Failed {
                        error: error.to_string(),
                    });
                }
            });
        }
        started
    }

    /// Runs one agent call on project `id`'s browser.
    pub(crate) async fn agent(&self, id: &str, request: AgentRequest) -> Result<Value, String> {
        let supervisor = self.supervisor(id).map_err(|error| error.to_string())?;
        agent::run(&supervisor, request)
            .await
            .map_err(|error| error.to_string())
    }

    /// Stops each browser nothing used for [`IDLE_STOP`], until `stop`.
    pub(crate) async fn stop_when_idle(self: Arc<Self>, stop: CancellationToken) {
        let mut sweeps = time::interval(SWEEP_EVERY);
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = sweeps.tick() => {
                    let supervisors: Vec<_> = locked(&self.supervisors).values().cloned().collect();
                    for supervisor in supervisors {
                        if supervisor.stop_if_idle(IDLE_STOP).await {
                            tracing::info!(executable = %supervisor.executable().path.display(), "stopped an idle browser");
                            self.changes.browsers();
                        }
                    }
                }
            }
        }
    }

    /// Stops project `id`'s browser and tells of it no more, as once its
    /// project is removed.
    pub(crate) async fn stop(&self, id: &str) {
        let supervisor = locked(&self.supervisors).remove(id);
        let known = locked(&self.known).remove(id);
        if let Some(supervisor) = &supervisor {
            supervisor.stop().await;
        }
        if known || supervisor.is_some() {
            self.changes.browsers();
        }
    }

    pub(crate) async fn stop_all(&self) {
        let supervisors: Vec<_> = locked(&self.supervisors).drain().map(|(_, s)| s).collect();
        for supervisor in supervisors {
            supervisor.stop().await;
        }
        self.changes.browsers();
    }
}

/// Tells `changes` as the download moves on, at most every [`PROGRESS_EVERY`], until it ends.
async fn tell_progress(mut progress: watch::Receiver<InstallProgress>, changes: NodeChanges) {
    while progress.changed().await.is_ok() {
        changes.browsers();
        if !progress.borrow_and_update().is_busy() {
            break;
        }
        time::sleep(PROGRESS_EVERY).await;
    }
}
