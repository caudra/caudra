//! One browser per profile, started on first use and stopped once idle, which profile each
//! project uses, and the Chrome for Testing download the user consented to.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_browser::agent::{self, AgentRequest};
use caudra_browser::devtools::Assets;
use caudra_browser::discover::{self, Places};
use caudra_browser::download::{self, CFT_INDEX};
use caudra_browser::profile;
use caudra_browser::tabs::Files;
use caudra_browser::wire::{BrowserStatus, InstallProgress, ProfileView, ServerMessage, TabSummary};
use caudra_browser::{BrowserError, Flavor, Found, Launch, Profile, Sandbox, Supervisor};
use caudra_storage::StateDir;
use caudra_storage::browser_profiles::BrowserProfile;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio::{task, time};
use tokio_util::sync::CancellationToken;

use crate::link::now_ms;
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
const PROFILES_FIELD: &str = "profiles";
pub(crate) const PROFILE_EXISTS: &str = "A browser profile by that name exists";
pub(crate) const NO_SUCH_PROFILE: &str = "No browser profile by that name";
pub(crate) const PROFILE_RUNNING: &str =
    "The profile's browser is running. Try again once it stops";
pub(crate) const PROFILE_ASSIGNED: &str =
    "A project uses this profile. Switch the project to another profile first";

/// Why a named profile was not listed, made, removed or given to a project.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProfileError {
    #[error(transparent)]
    Name(#[from] BrowserError),
    #[error("{PROFILE_EXISTS}")]
    Exists,
    #[error("{NO_SUCH_PROFILE}")]
    Missing,
    #[error("{PROFILE_RUNNING}")]
    Running,
    #[error("{PROFILE_ASSIGNED}")]
    Assigned,
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error("could not remove the profile's files: {0}")]
    Files(#[from] io::Error),
}

pub(crate) struct Browsers {
    /// `<state>/browser`: one profile directory and one files directory per profile.
    root: PathBuf,
    /// Keeps the named profiles and which project uses which.
    storage: StateDir,
    /// Where consented downloads go and discovery looks for them.
    cache: PathBuf,
    configured: Option<PathBuf>,
    sandbox: Sandbox,
    index: String,
    /// One browser per profile, by profile name.
    supervisors: Mutex<HashMap<String, Arc<Supervisor>>>,
    /// Each project's named profile, read from the database once.
    assigned: Mutex<Option<HashMap<String, String>>>,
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
    /// The named profile the project uses, `None` while it uses its own.
    pub profile: Option<String>,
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
            storage: storage.clone(),
            configured: None,
            sandbox: Sandbox::of_this_machine(false),
            index: CFT_INDEX.to_owned(),
            supervisors: Mutex::default(),
            assigned: Mutex::default(),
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

    /// The profile project `project` uses: its named one, else its own.
    pub(crate) fn profile_for(&self, project: &str) -> Profile {
        self.profile(
            self.named(project)
                .unwrap_or_else(|| profile::auto_name(project)),
        )
    }

    fn profile(&self, name: String) -> Profile {
        Profile {
            dir: self.root.join(PROFILES_DIRECTORY).join(&name),
            name,
        }
    }

    /// Project `project`'s named profile, `None` while it uses its own.
    fn named(&self, project: &str) -> Option<String> {
        self.assignments().as_ref()?.get(project).cloned()
    }

    /// Each project's named profile, read from the database the first time.
    fn assignments(&self) -> MutexGuard<'_, Option<HashMap<String, String>>> {
        let mut assigned = locked(&self.assigned);
        if assigned.is_none() {
            match self
                .database()
                .and_then(|database| database.browser_project_profiles())
            {
                Ok(read) => *assigned = Some(read),
                Err(error) => {
                    tracing::warn!(%error, "could not read which browser profile each project uses");
                }
            }
        }
        assigned
    }

    fn database(&self) -> Result<SessionDatabase, SessionError> {
        SessionDatabase::open_state(&self.storage)
    }

    /// Project `project`'s browser, not started yet when nothing used it.
    pub(crate) fn supervisor(&self, project: &str) -> Result<Arc<Supervisor>, BrowserError> {
        self.serving(self.profile_for(project), project)
    }

    /// The browser of `profile`, which project `project` uses and the event stream tells of
    /// from now on. A browser found since the last one stopped replaces it.
    fn serving(&self, profile: Profile, project: &str) -> Result<Arc<Supervisor>, BrowserError> {
        let found = self.find()?;
        let mut supervisors = locked(&self.supervisors);
        if let Some(existing) = supervisors.get(&profile.name)
            && (existing.executable() == &found || existing.current().is_some())
        {
            let existing = Arc::clone(existing);
            drop(supervisors);
            self.know(project);
            return Ok(existing);
        }
        let name = profile.name.clone();
        let supervisor = Supervisor::new(self.launch(profile, found));
        supervisors.insert(name, Arc::clone(&supervisor));
        drop(supervisors);
        locked(&self.known).insert(project.to_owned());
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
                    profile: self.named(&project),
                    tabs: browser
                        .map(|browser| browser.summaries(&project))
                        .unwrap_or_default(),
                    install: install.clone(),
                    project,
                }
            })
            .collect()
    }

    /// Project `project`'s browser while it runs.
    pub(crate) fn running(&self, project: &str) -> Option<Arc<Supervisor>> {
        self.running_profile(&self.profile_for(project).name)
    }

    fn running_profile(&self, name: &str) -> Option<Arc<Supervisor>> {
        locked(&self.supervisors)
            .get(name)
            .filter(|supervisor| supervisor.current().is_some())
            .cloned()
    }

    fn files(&self, profile: &str) -> PathBuf {
        self.root.join(FILES_DIRECTORY).join(profile)
    }

    fn launch(&self, profile: Profile, executable: Found) -> Launch {
        let files = self.files(&profile.name);
        Launch {
            executable,
            log: profile.dir.join(LOG_FILE),
            profile,
            files: Files {
                downloads: files.join(DOWNLOADS_DIRECTORY),
                uploads: files.join(UPLOADS_DIRECTORY),
            },
            sandbox: self.sandbox.clone(),
        }
    }

    /// Project `project`'s browser, which the event stream tells of from now on.
    pub(crate) fn status(&self, project: &str) -> BrowserStatus {
        self.know(project);
        let found = self.find();
        let browser = self
            .running(project)
            .and_then(|supervisor| supervisor.current());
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
            profile: self.named(project),
            tabs: browser
                .map(|browser| browser.summaries(project))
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

    /// Runs one agent call for project `project`: in the profile an `open` names, on the browser
    /// that holds the tab the call names, else on the project's own. A `status` also lists the
    /// named profiles.
    pub(crate) async fn agent(&self, project: &str, request: AgentRequest) -> Result<Value, String> {
        let supervisor = match &request {
            AgentRequest::Open {
                profile: Some(name),
                ..
            } => self.chosen(project, name).await?,
            request => match request.tab().and_then(|tab| self.holding(project, tab)) {
                Some(holding) => holding,
                None => self
                    .supervisor(project)
                    .map_err(|error| error.to_string())?,
            },
        };
        let listing = matches!(request, AgentRequest::Status);
        let mut answer = agent::run(&supervisor, project, request)
            .await
            .map_err(|error| error.to_string())?;
        if listing {
            answer[PROFILES_FIELD] = json!(self.names().await?);
        }
        Ok(answer)
    }

    /// The browser of profile `name` for project `project`'s `open`: the project's own profile,
    /// or a named one.
    async fn chosen(&self, project: &str, name: &str) -> Result<Arc<Supervisor>, String> {
        if name != profile::auto_name(project) && !self.names().await?.iter().any(|named| named == name) {
            return Err(NO_SUCH_PROFILE.to_owned());
        }
        self.serving(self.profile(name.to_owned()), project)
            .map_err(|error| error.to_string())
    }

    /// The named profiles' names.
    async fn names(&self) -> Result<Vec<String>, String> {
        let storage = self.storage.clone();
        let profiles =
            task::spawn_blocking(move || SessionDatabase::open_state(&storage)?.browser_profiles())
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
        Ok(profiles.into_iter().map(|profile| profile.name).collect())
    }

    /// The running browser that holds project `project`'s tab `tab`.
    fn holding(&self, project: &str, tab: &str) -> Option<Arc<Supervisor>> {
        locked(&self.supervisors)
            .values()
            .find(|supervisor| {
                supervisor
                    .current()
                    .is_some_and(|browser| browser.belongs(tab, project))
            })
            .cloned()
    }

    /// The named profiles, each with the projects that use it.
    pub(crate) fn profiles(&self) -> Result<Vec<ProfileView>, ProfileError> {
        let database = self.database()?;
        let assigned = database.browser_project_profiles()?;
        Ok(database
            .browser_profiles()?
            .into_iter()
            .map(|profile| self.view(profile, &assigned))
            .collect())
    }

    fn view(&self, profile: BrowserProfile, assigned: &HashMap<String, String>) -> ProfileView {
        let mut projects: Vec<String> = assigned
            .iter()
            .filter(|(_, named)| **named == profile.name)
            .map(|(project, _)| project.clone())
            .collect();
        projects.sort();
        ProfileView {
            running: self.running_profile(&profile.name).is_some(),
            name: profile.name,
            created_ms: profile.created_ms,
            projects,
        }
    }

    pub(crate) fn create_profile(&self, name: &str) -> Result<ProfileView, ProfileError> {
        profile::check_name(name)?;
        let created = BrowserProfile {
            name: name.to_owned(),
            created_ms: now_ms(),
        };
        if !self
            .database()?
            .create_browser_profile(&created.name, created.created_ms)?
        {
            return Err(ProfileError::Exists);
        }
        Ok(self.view(created, &HashMap::new()))
    }

    /// Removes profile `name` and its files, unless its browser runs or a project uses it.
    pub(crate) fn delete_profile(&self, name: &str) -> Result<(), ProfileError> {
        profile::check_name(name)?;
        let database = self.database()?;
        if database
            .browser_project_profiles()?
            .values()
            .any(|named| named == name)
        {
            return Err(ProfileError::Assigned);
        }
        let mut supervisors = locked(&self.supervisors);
        if supervisors
            .get(name)
            .is_some_and(|supervisor| supervisor.current().is_some())
        {
            return Err(ProfileError::Running);
        }
        if !database.delete_browser_profile(name)? {
            return Err(ProfileError::Missing);
        }
        supervisors.remove(name);
        drop(supervisors);
        for directory in [self.profile(name.to_owned()).dir, self.files(name)] {
            match std::fs::remove_dir_all(&directory) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Makes project `project` use named profile `profile`, or its own with `None`. Answers the
    /// browser the project used before when that is another one and runs, whose tabs of the
    /// project the caller closes.
    pub(crate) fn assign(
        &self,
        project: &str,
        profile: Option<&str>,
    ) -> Result<Option<Arc<Supervisor>>, ProfileError> {
        let before = self.running(project);
        let database = self.database()?;
        if let Some(name) = profile
            && !database
                .browser_profiles()?
                .iter()
                .any(|named| named.name == name)
        {
            return Err(ProfileError::Missing);
        }
        let mut assigned = self.assignments();
        database.assign_browser_profile(project, profile)?;
        if let Some(assigned) = assigned.as_mut() {
            match profile {
                Some(name) => assigned.insert(project.to_owned(), name.to_owned()),
                None => assigned.remove(project),
            };
        }
        drop(assigned);
        self.changes.browsers();
        let now = self.profile_for(project).name;
        Ok(before.filter(|before| before.profile().name != now))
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

    /// Closes project `project`'s tabs, stops the browser of its own profile, and tells of it no
    /// more, as once the project is removed. A named profile's browser runs on for other projects.
    pub(crate) async fn stop(&self, project: &str) {
        if let Some(browser) = self
            .running(project)
            .and_then(|supervisor| supervisor.current())
        {
            browser.close_project_tabs(project).await;
        }
        let own = locked(&self.supervisors).remove(&profile::auto_name(project));
        let known = locked(&self.known).remove(project);
        if let Some(own) = &own {
            own.stop().await;
        }
        if known || own.is_some() {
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
