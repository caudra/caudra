//! One browser per profile, started on first use and stopped once idle, which profile each
//! project uses, the filter lists each profile blocks with and the extensions it loads, and the
//! Chrome for Testing download the user consented to. A project's tabs
//! live in its profile's browser and in any other profile the agent opened one in, and every
//! listing of them spans those browsers.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_browser::agent::{self, AgentError, AgentRequest};
use caudra_browser::capture::{CaptureError, CaptureInfo, CapturedFile};
use caudra_browser::codrive::{RunEvent, Waiting};
use caudra_browser::cookies::{self, CookieError, Cookies};
use caudra_browser::deck_export::{self, ExportOptions, Exported, Slot};
use caudra_browser::devtools::Assets;
use caudra_browser::discover::{self, Places};
use caudra_browser::dom::Capability;
use caudra_browser::download::{self, CFT_INDEX};
use caudra_browser::extensions::{self, Extension, ExtensionError};
use caudra_browser::filters::FilterLists;
use caudra_browser::profile;
use caudra_browser::supervisor::ProfileCheck;
use caudra_browser::tabs::Files;
use caudra_browser::viewer::ProjectView;
use caudra_browser::wire::{
    BrowserStatus, CookieImport, CookieReport, Download, InstallProgress, ProfileView,
    RunningBrowser, RunningProject, ServerMessage, TabSummary,
};
use caudra_browser::{
    Browser, BrowserError, Flavor, Found, Launch, Profile, Sandbox, Supervisor, TabNames,
};
use caudra_config::WebUserAgent;
use caudra_config::browser::{BrowserWebgl, FilterList};
use caudra_storage::StateDir;
use caudra_storage::browser_profiles::{BrowserProfile, ProfileRemoval};
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{SessionDatabase, SessionError, SessionName};
use caudra_storage::spaces::SpaceError;
use futures_util::future::join_all;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{RwLock, watch};
use tokio::task::{self, JoinError};
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::asker::Asker;
use crate::link::now_ms;
use crate::node::{NodeChanges, SessionNames};
use crate::print_assets;

/// How long a browser nobody watches and the agent does not call keeps running.
pub(crate) const IDLE_STOP: Duration = Duration::from_secs(5 * 60);
const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// How often a download's progress reaches the event stream, however often it moves.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
const BROWSER_DIRECTORY: &str = "browser";
const CACHE_DIRECTORY: &str = "cache";
const PROFILES_DIRECTORY: &str = "profiles";
const LOCKS_DIRECTORY: &str = "locks";
const LOCK_EXTENSION: &str = "lock";
const FILES_DIRECTORY: &str = "files";
const DOWNLOADS_DIRECTORY: &str = "downloads";
const UPLOADS_DIRECTORY: &str = "uploads";
const INCOGNITO_DIRECTORY: &str = "incognito";
const CAPTURES_DIRECTORY: &str = "captures";
const PROJECT_DOWNLOADS_DIRECTORY: &str = "project-downloads";
const LOG_FILE: &str = "caudra-browser.log";
const FILTERS_DIRECTORY: &str = "filters";
const PROFILES_FIELD: &str = "profiles";
const RUNNING_FIELD: &str = "running";
const TABS_FIELD: &str = "tabs";
const ACTIVE_FIELD: &str = "active";
const DOWNLOADS_FIELD: &str = "downloads";
pub(super) const CAPTURES_FIELD: &str = "captures";
/// Marks a deleted profile's directory, moved aside until it is removed. A profile name holds no
/// dot, so no profile ever takes this name.
pub(crate) const DELETED_SUFFIX: &str = ".deleted-";
pub(crate) const PROFILE_EXISTS: &str = "A browser profile by that name exists";
pub(crate) const NO_SUCH_PROFILE: &str = "No browser profile by that name";
pub(crate) const PROFILE_OPEN: &str = "The profile's browser still shows tabs. Close them first";
pub(crate) const PROFILE_ASSIGNED: &str =
    "A project uses this profile. Switch the project to another profile first";
pub(crate) const OWN_FILTER_LISTS: &str = "A project's own profile filters with [browser] filter_lists. Make a named profile to pick its own lists";
pub(crate) const NO_PRINT_PAGE: &str =
    "This build of caudra serve has no web UI, whose print page exports drawings";
pub(crate) const OWN_EXTENSIONS: &str = "A project's own profile loads [browser] extensions. Make a named profile to pick its own extensions";

/// Why the session database was not read or written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Task(#[from] JoinError),
}

/// Why a named profile was not listed, made, removed or given to a project.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProfileError {
    #[error(transparent)]
    Name(#[from] BrowserError),
    #[error("{PROFILE_EXISTS}")]
    Exists,
    #[error("{NO_SUCH_PROFILE}")]
    Missing,
    #[error("{PROFILE_OPEN}")]
    Open,
    #[error("{PROFILE_ASSIGNED}")]
    Assigned,
    #[error("{OWN_FILTER_LISTS}")]
    OwnFilterLists,
    #[error("{OWN_EXTENSIONS}")]
    OwnExtensions,
    #[error(transparent)]
    Extension(#[from] ExtensionError),
    #[error(transparent)]
    Cookies(#[from] CookieError),
    /// The profile's browser did not start or answer.
    #[error(transparent)]
    Browser(BrowserError),
    /// The browser this machine runs loads no extensions.
    #[error("{0}")]
    ExtensionsUnsupported(String),
    /// Another process runs the profile's browser.
    #[error(transparent)]
    Busy(BrowserError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error("could not remove the profile's files: {0}")]
    Files(#[from] io::Error),
}

impl From<SessionError> for ProfileError {
    fn from(error: SessionError) -> Self {
        Self::Store(error.into())
    }
}

/// Why no browser serves a project.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServingError {
    #[error(transparent)]
    Browser(#[from] BrowserError),
    #[error("could not read which browser profile the project uses: {0}")]
    Store(#[from] StoreError),
}

/// Why a drawing was not exported.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ExportError {
    /// The server has no print page or no browser to export with.
    #[error("{0}")]
    Unavailable(String),
    /// The drawing, the options, or the print page refused the export.
    #[error("{0}")]
    Failed(String),
    /// The project exports already, or the server runs as many exports as it takes.
    #[error("{0}")]
    Busy(String),
}

impl From<BrowserError> for ExportError {
    fn from(error: BrowserError) -> Self {
        match error {
            BrowserError::NotFound(_) | BrowserError::Sandbox(_) | BrowserError::Launch(_) => {
                Self::Unavailable(error.to_string())
            }
            BrowserError::ExportBusy => Self::Busy(error.to_string()),
            error => Self::Failed(error.to_string()),
        }
    }
}

impl From<ServingError> for ExportError {
    fn from(error: ServingError) -> Self {
        match error {
            ServingError::Browser(error) => error.into(),
            error => Self::Failed(error.to_string()),
        }
    }
}

/// The browsers a lookup goes through, by profile name.
struct Shown(Vec<Arc<Supervisor>>);

impl Shown {
    fn running(&self) -> Vec<Arc<Browser>> {
        self.0
            .iter()
            .filter_map(|supervisor| supervisor.current())
            .collect()
    }

    /// The browser that holds project `project`'s active tab.
    fn active_holder(&self, project: &str) -> Option<Arc<Supervisor>> {
        self.0
            .iter()
            .filter_map(|supervisor| {
                let (_, activation) = supervisor.current()?.activation(project)?;
                Some((activation, supervisor))
            })
            .max_by_key(|(activation, _)| *activation)
            .map(|(_, supervisor)| Arc::clone(supervisor))
    }

    /// The running browser that holds project `project`'s tab `tab`.
    fn holding(&self, project: &str, tab: &str) -> Option<Arc<Supervisor>> {
        self.running_one(|browser| browser.belongs(tab, project))
    }

    /// The supervisor whose running browser keeps capture `capture` of project `project`.
    fn capture_holder(&self, project: &str, capture: &str) -> Option<Arc<Supervisor>> {
        self.running_one(|browser| browser.captures().holds(capture, project))
    }

    fn running_one(&self, wanted: impl Fn(&Browser) -> bool) -> Option<Arc<Supervisor>> {
        self.0
            .iter()
            .find(|supervisor| supervisor.current().is_some_and(|browser| wanted(&browser)))
            .cloned()
    }
}

/// A lock per key, made on first use.
#[derive(Default)]
struct Guards(Mutex<HashMap<String, Arc<RwLock<()>>>>);

impl Guards {
    fn of(&self, key: &str) -> Arc<RwLock<()>> {
        Arc::clone(locked(&self.0).entry(key.to_owned()).or_default())
    }
}

pub(crate) struct Browsers {
    /// `<state>/browser`: one profile directory, one lock file and one files directory per
    /// profile.
    root: PathBuf,
    /// Keeps the named profiles and which project uses which, which every lookup reads anew:
    /// other Caudra processes on the same state directory run browsers too.
    storage: StateDir,
    /// Where consented downloads go and discovery looks for them.
    cache: PathBuf,
    configured: Option<PathBuf>,
    sandbox: Sandbox,
    index: String,
    /// One browser per profile, by profile name.
    supervisors: Mutex<BTreeMap<String, Arc<Supervisor>>>,
    /// Per project: read while one of its tabs opens or a viewer of it is admitted, written while
    /// it switches profile or goes, so no tab lands in a profile it no longer uses.
    switches: Guards,
    /// Per profile: read while a tab opens in its browser, written while the profile is deleted
    /// or its browser stops after a switch, so neither strands a tab that is opening.
    profile_guards: Guards,
    /// Each project's viewers end when its token is cancelled, as the project switches profile.
    views: Mutex<HashMap<String, CancellationToken>>,
    /// The projects whose browser a page asked about or one started for, which the event
    /// stream tells of.
    known: Mutex<BTreeSet<String>>,
    install: watch::Sender<InstallProgress>,
    assets: Assets,
    /// Told as a project becomes known, its tabs change, its browser starts or stops, or the
    /// download moves on.
    changes: NodeChanges,
    /// Moves whenever any browser's tabs change, so each viewer lists its project's tabs in
    /// every browser again.
    tabs_changed: watch::Sender<u64>,
    filters: Arc<FilterLists>,
    /// `[browser] filter_lists`: a project's own profile's, and a new named profile's.
    filter_lists: Vec<FilterList>,
    /// The lists each profile's browser filters with, by profile name.
    filtering: Arc<Mutex<HashMap<String, Vec<FilterList>>>>,
    /// `[browser] extensions`: a project's own profile's, and a new named profile's.
    extensions: Vec<PathBuf>,
    /// `[browser] user_agent`: what every profile's browser tells sites it is.
    user_agent: WebUserAgent,
    /// `[browser] webgl`: what renders WebGL in every profile's browser.
    webgl: BrowserWebgl,
    /// The titles of the sessions that wait for a tab the user holds.
    names: Mutex<SessionNames>,
    /// The tab names every profile's browser draws from, so none repeats while the server runs.
    tab_names: TabNames,
}

/// Whose profile a cookie import writes to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CookieTarget<'a> {
    /// A named profile.
    Profile(&'a str),
    /// The profile a project uses, named or its own.
    Project(&'a str),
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

/// The folder where project `project`'s finished downloads appear, hard-linked under names
/// that keep their extension, for Caudra's viewers.
pub(crate) fn project_downloads(storage: &StateDir, project: &str) -> PathBuf {
    storage
        .persistent_path()
        .join(BROWSER_DIRECTORY)
        .join(PROJECT_DOWNLOADS_DIRECTORY)
        .join(project)
}

impl Browsers {
    /// Browsers under `storage`, downloads in its own cache until [`Self::configured`] names
    /// Caudra's.
    pub(crate) fn new(storage: &StateDir) -> Self {
        let root = storage.persistent_path().join(BROWSER_DIRECTORY);
        Self {
            cache: root.join(CACHE_DIRECTORY),
            filters: Arc::new(FilterLists::new(&root.join(FILTERS_DIRECTORY))),
            root,
            storage: storage.clone(),
            configured: None,
            sandbox: Sandbox::of_this_machine(false),
            index: CFT_INDEX.to_owned(),
            supervisors: Mutex::default(),
            switches: Guards::default(),
            profile_guards: Guards::default(),
            views: Mutex::default(),
            known: Mutex::default(),
            install: watch::Sender::default(),
            assets: Assets::default(),
            changes: NodeChanges::default(),
            tabs_changed: watch::Sender::default(),
            filter_lists: Vec::new(),
            filtering: Arc::default(),
            extensions: Vec::new(),
            user_agent: WebUserAgent::Auto,
            webgl: BrowserWebgl::Auto,
            names: Mutex::default(),
            tab_names: TabNames::default(),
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

    /// Filters each project's own profile, and each new named one, with `lists`.
    pub(crate) fn filtering(mut self, lists: Vec<FilterList>) -> Self {
        self.filter_lists = lists;
        self
    }

    /// Loads `extensions` in each project's own profile, and in each new named one.
    pub(crate) fn extending(mut self, extensions: Vec<PathBuf>) -> Self {
        self.extensions = extensions;
        self
    }

    /// Has every profile's browser tell sites it is what `user_agent` says.
    pub(crate) fn identifying(mut self, user_agent: WebUserAgent) -> Self {
        self.user_agent = user_agent;
        self
    }

    /// Has every profile's browser render WebGL as `webgl` says.
    pub(crate) fn rendering(mut self, webgl: BrowserWebgl) -> Self {
        self.webgl = webgl;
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

    /// Project `project`'s switch, as an `open`, an admission and a switch take it.
    #[cfg(test)]
    pub(crate) fn switch(&self, project: &str) -> Arc<RwLock<()>> {
        self.switches.of(project)
    }

    pub(crate) fn assets(&self) -> &Assets {
        &self.assets
    }

    pub(super) fn state_dir(&self) -> &StateDir {
        &self.storage
    }

    /// Where discovery looks: `executable` when set, then this machine's browsers, then the
    /// downloads under `cache`, Caudra's cache directory.
    pub(crate) fn places(executable: Option<PathBuf>, cache: &Path) -> Places {
        Places::of_this_machine(executable, cache.join(BROWSER_DIRECTORY))
    }

    /// Where these browsers' discovery looks.
    pub(crate) fn own_places(&self) -> Places {
        Places::of_this_machine(self.configured.clone(), self.cache.clone())
    }

    fn find(&self) -> Result<Found, BrowserError> {
        Ok(discover::discover(&self.own_places())?)
    }

    /// Why no browser can start, with what fixes it.
    pub(crate) fn unavailable(&self) -> Option<String> {
        match self.sandbox.unsandboxed() {
            Err(refused) => Some(refused.to_string()),
            Ok(_) => self.find().err().map(|error| error.to_string()),
        }
    }

    /// The profile project `project` uses: its named one, else its own.
    pub(crate) async fn profile_for(&self, project: &str) -> Result<Profile, StoreError> {
        self.profile_seen(project, |_| true).await
    }

    /// The profile project `project` uses: its named one when `sees` admits it, else its own.
    async fn profile_seen(
        &self,
        project: &str,
        sees: impl Fn(&str) -> bool,
    ) -> Result<Profile, StoreError> {
        let named = self.named(project).await?.filter(|name| sees(name));
        Ok(self.profile(named.unwrap_or_else(|| profile::auto_name(project))))
    }

    fn profile(&self, name: String) -> Profile {
        Profile {
            dir: self.root.join(PROFILES_DIRECTORY).join(&name),
            lock: self
                .root
                .join(LOCKS_DIRECTORY)
                .join(&name)
                .with_extension(LOCK_EXTENSION),
            name,
        }
    }

    /// Project `project`'s named profile, `None` while it uses its own.
    async fn named(&self, project: &str) -> Result<Option<String>, StoreError> {
        let project = project.to_owned();
        self.stored(move |database| database.browser_project_profile(&project))
            .await
    }

    /// Runs `work` on the session database, off the async runtime.
    async fn stored<T: Send + 'static>(
        &self,
        work: impl FnOnce(&SessionDatabase) -> Result<T, SessionError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let storage = self.storage.clone();
        Ok(task::spawn_blocking(move || work(&SessionDatabase::open_state(&storage)?)).await??)
    }

    fn database(&self) -> Result<SessionDatabase, SessionError> {
        SessionDatabase::open_state(&self.storage)
    }

    /// Project `project`'s browser, not started yet when nothing used it.
    pub(crate) async fn supervisor(&self, project: &str) -> Result<Arc<Supervisor>, ServingError> {
        Ok(self.serving(self.profile_for(project).await?, Some(project))?)
    }

    /// The browser of `asker`'s project, not started yet when nothing used it.
    async fn supervisor_of(&self, asker: &Asker) -> Result<Arc<Supervisor>, ServingError> {
        let project = asker.project.as_str();
        let profile = self.profile_seen(project, |name| asker.sees(name)).await?;
        Ok(self.serving(profile, Some(project))?)
    }

    /// The browsers of the profiles `sees` admits. `sees` may read the session database, so it is
    /// asked without the lock that every other call takes.
    fn shown(&self, sees: impl Fn(&str) -> bool) -> Shown {
        let supervisors = locked(&self.supervisors).clone();
        Shown(
            supervisors
                .into_iter()
                .filter(|(name, _)| sees(name))
                .map(|(_, supervisor)| supervisor)
                .collect(),
        )
    }

    /// Every browser, as the user sees them.
    fn all(&self) -> Shown {
        self.shown(|_| true)
    }

    /// The browser a new viewer of project `project` shows, which is the one holding its tab
    /// `tab`, else the project's own, and what it sees of the project. Both are read together:
    /// a profile switch comes before them, or ends the viewer.
    pub(crate) async fn admit(
        self: &Arc<Self>,
        project: &str,
        tab: Option<&str>,
    ) -> Result<(Arc<Supervisor>, ProjectView), ServingError> {
        let switch = self.switches.of(project);
        let _admitting = switch.read().await;
        let supervisor = match tab.and_then(|tab| self.holding(project, tab)) {
            Some(holding) => holding,
            None => self.supervisor(project).await?,
        };
        Ok((supervisor, self.view(project)))
    }

    /// What project `project`'s viewers see of it, until it switches profile.
    fn view(self: &Arc<Self>, project: &str) -> ProjectView {
        let (listing, holding) = (Arc::clone(self), Arc::clone(self));
        let (listed, held) = (project.to_owned(), project.to_owned());
        ProjectView {
            project: project.to_owned(),
            retired: locked(&self.views)
                .entry(project.to_owned())
                .or_default()
                .clone(),
            tabs: Arc::new(move || listing.tabs_message(&listed)),
            holding: Arc::new(move |tab| {
                holding
                    .holding(&held, tab)
                    .and_then(|supervisor| supervisor.current())
            }),
            tabs_changed: self.tabs_changed.subscribe(),
        }
    }

    /// Ends project `project`'s viewers: they reconnect to the profile it uses now.
    fn retire_views(&self, project: &str) {
        if let Some(retired) = locked(&self.views).remove(project) {
            retired.cancel();
        }
    }

    /// The browser of `profile`, which project `project`, when one asks, uses and the event
    /// stream tells of from now on. A browser found since the last one stopped replaces it.
    fn serving(
        &self,
        profile: Profile,
        project: Option<&str>,
    ) -> Result<Arc<Supervisor>, BrowserError> {
        let found = self.find()?;
        let mut supervisors = locked(&self.supervisors);
        if let Some(existing) = supervisors.get(&profile.name)
            && (existing.executable() == &found || existing.current().is_some())
        {
            let existing = Arc::clone(existing);
            drop(supervisors);
            if let Some(project) = project {
                self.know(project);
            }
            return Ok(existing);
        }
        let name = profile.name.clone();
        let supervisor = Supervisor::new(self.launch(profile, found));
        supervisors.insert(name.clone(), Arc::clone(&supervisor));
        drop(supervisors);
        if let Some(project) = project {
            locked(&self.known).insert(project.to_owned());
        }
        self.tell_tabs(&supervisor);
        self.filter(&name, &supervisor);
        self.changes.browsers();
        Ok(supervisor)
    }

    /// Makes `supervisor`, profile `name`'s, filter with the lists the profile names now, once
    /// they are read and built off the async runtime. Does nothing off a runtime, as in a test
    /// that never starts a browser.
    fn filter(&self, name: &str, supervisor: &Arc<Supervisor>) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let (storage, filters) = (self.storage.clone(), Arc::clone(&self.filters));
        let (own, filtering) = (self.filter_lists.clone(), Arc::clone(&self.filtering));
        let (name, supervisor) = (name.to_owned(), Arc::clone(supervisor));
        runtime.spawn_blocking(move || {
            let lists = match name.starts_with(profile::AUTO_PREFIX) {
                true => own,
                false => match SessionDatabase::open_state(&storage)
                    .and_then(|database| stored_lists(&database, &name))
                {
                    Ok(lists) => lists,
                    Err(error) => {
                        tracing::warn!(%error, profile = name, "could not read a browser profile's filter lists");
                        return;
                    }
                },
            };
            locked(&filtering).insert(name, lists.clone());
            supervisor.set_filters(filters.engine(&lists));
        });
    }

    /// Builds each running profile's filter engine again whose lists are due, off the async
    /// runtime.
    async fn refresh_filters(&self) {
        let due: Vec<(Arc<Supervisor>, Vec<FilterList>)> = {
            let filtering = locked(&self.filtering);
            let supervisors = locked(&self.supervisors);
            filtering
                .iter()
                .filter_map(|(name, lists)| {
                    let supervisor = supervisors.get(name)?;
                    let engine = supervisor.filters();
                    self.filters
                        .due(lists, engine.as_deref())
                        .then(|| (Arc::clone(supervisor), lists.clone()))
                })
                .collect()
        };
        if due.is_empty() {
            return;
        }
        let filters = Arc::clone(&self.filters);
        let built = task::spawn_blocking(move || {
            for (supervisor, lists) in due {
                supervisor.set_filters(filters.engine(&lists));
            }
        })
        .await;
        if let Err(error) = built {
            tracing::warn!(%error, "could not refresh the browsers' filter lists");
        }
    }

    /// Tells of project `id`'s browser from now on.
    fn know(&self, id: &str) {
        if locked(&self.known).insert(id.to_owned()) {
            self.changes.browsers();
        }
    }

    /// Tells the changes each time `supervisor` publishes its tabs, restarts or gives up, until
    /// it goes, and moves `tabs_changed` with its tabs. Tells nothing off a runtime, as in a test
    /// that never starts a browser.
    fn tell_tabs(&self, supervisor: &Supervisor) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let mut events = supervisor.subscribe();
        let changes = self.changes.clone();
        let tabs_changed = self.tabs_changed.clone();
        let moved = move || {
            changes.browsers();
            tabs_changed.send_modify(|generation| *generation += 1);
        };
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
                            moved();
                        }
                    }
                    Err(RecvError::Lagged(_)) => moved(),
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    /// Moves whenever any browser's tabs change.
    pub(crate) fn tabs_changes(&self) -> watch::Receiver<u64> {
        self.tabs_changed.subscribe()
    }

    /// The tabs of every running browser that wait for the user.
    pub(crate) fn waiting(&self) -> Vec<Waiting> {
        self.running_browsers()
            .iter()
            .flat_map(|browser| browser.waiting())
            .collect()
    }

    /// The projects whose browser the event stream tells of.
    pub(crate) fn known(&self) -> BTreeSet<String> {
        locked(&self.known).clone()
    }

    /// Every known project's browser, ordered by project. It reads the database, so it runs off
    /// the async runtime.
    pub(crate) fn states(&self) -> Result<Vec<BrowserState>, SessionError> {
        let assigned = self.database()?.browser_project_profiles()?;
        let known: Vec<String> = locked(&self.known).iter().cloned().collect();
        let install = self.install.borrow().clone();
        let all = self.all();
        Ok(known
            .into_iter()
            .map(|project| {
                let profile = assigned.get(&project).cloned();
                let own = profile
                    .clone()
                    .unwrap_or_else(|| profile::auto_name(&project));
                let (running, tabs, _) = self.project_state(&all, &project, &own);
                BrowserState {
                    running,
                    profile,
                    tabs,
                    install: install.clone(),
                    project,
                }
            })
            .collect())
    }

    /// Whether project `project`'s browsers run, its tabs in all of `shown` and its active one,
    /// read together. It runs while its own profile `own`'s browser does or any of its tabs is
    /// open.
    fn project_state(
        &self,
        shown: &Shown,
        project: &str,
        own: &str,
    ) -> (bool, Vec<TabSummary>, Option<String>) {
        let (tabs, active) = self.tabs(shown, project);
        let running = self.running_profile(own).is_some() || !tabs.is_empty();
        (running, tabs, active)
    }

    fn running_profile(&self, name: &str) -> Option<Arc<Supervisor>> {
        locked(&self.supervisors)
            .get(name)
            .filter(|supervisor| supervisor.current().is_some())
            .cloned()
    }

    /// Every running browser, by profile name.
    fn running_browsers(&self) -> Vec<Arc<Browser>> {
        self.all().running()
    }

    /// Project `project`'s tabs in every browser of `shown`, and its active one: the one it made
    /// active last in any of them.
    fn tabs(&self, shown: &Shown, project: &str) -> (Vec<TabSummary>, Option<String>) {
        let browsers = shown.running();
        let active = browsers
            .iter()
            .filter_map(|browser| browser.activation(project))
            .max_by_key(|(_, activation)| *activation)
            .map(|(tab, _)| tab);
        let tabs = browsers
            .iter()
            .flat_map(|browser| browser.summaries(project))
            .map(|tab| TabSummary {
                active: active.as_ref() == Some(&tab.id),
                ..tab
            })
            .collect();
        (self.titled(tabs), active)
    }

    /// `tabs` with the title of each session that waits for one or for an approval of one, from
    /// the session store. A session it does not hold, such as a linked node's, stays untitled.
    fn titled(&self, mut tabs: Vec<TabSummary>) -> Vec<TabSummary> {
        let waiter = |session: &str| session.parse::<SessionId>().ok();
        let waiters: Vec<SessionId> = tabs
            .iter()
            .flat_map(|tab| {
                let held = tab.hold.as_ref().map(|hold| hold.session.as_str());
                let asking = tab
                    .approval
                    .as_ref()
                    .map(|approval| approval.session.as_str());
                held.into_iter().chain(asking).filter_map(waiter)
            })
            .collect();
        let names = locked(&self.names).of(&self.storage, &waiters);
        let title = |session: &str| match waiter(session).and_then(|session| names.get(&session)) {
            Some(SessionName::Title(title)) => Some(title.clone()),
            _ => None,
        };
        for tab in &mut tabs {
            if let Some(hold) = tab.hold.as_mut() {
                hold.title = title(&hold.session);
            }
            if let Some(approval) = tab.approval.as_mut() {
                approval.title = title(&approval.session);
            }
        }
        tabs
    }

    /// Project `project`'s tabs in every browser, as a viewer sends them.
    pub(crate) fn tabs_message(&self, project: &str) -> ServerMessage {
        let (tabs, active) = self.tabs(&self.all(), project);
        ServerMessage::Tabs { tabs, active }
    }

    /// The running browser that holds project `project`'s active tab, found without the
    /// database, so a DevTools frontend reading its many files reads none.
    pub(crate) fn running(&self, project: &str) -> Option<Arc<Browser>> {
        self.all()
            .active_holder(project)
            .and_then(|supervisor| supervisor.current())
    }

    /// The running browser that holds project `project`'s tab `tab`.
    pub(crate) fn holding(&self, project: &str, tab: &str) -> Option<Arc<Supervisor>> {
        self.all().holding(project, tab)
    }

    /// The finished download `guid` of project `project`, and the file it wrote.
    pub(crate) fn download(&self, project: &str, guid: &str) -> Option<(Download, PathBuf)> {
        self.running_browsers()
            .iter()
            .find_map(|browser| browser.download(guid, project))
    }

    /// Project `project`'s captures in every running browser, oldest first, with the summaries
    /// of the ready ones.
    pub(crate) fn captures(&self, project: &str) -> Vec<CaptureInfo> {
        let mut captures: Vec<CaptureInfo> = self
            .running_browsers()
            .iter()
            .flat_map(|browser| browser.captures().reported(project))
            .collect();
        captures.sort_by(|a, b| (a.created, &a.capture).cmp(&(b.created, &b.capture)));
        captures
    }

    /// The file of ready capture `capture` of project `project`.
    pub(crate) fn capture_file(&self, project: &str, capture: &str) -> Option<CapturedFile> {
        self.running_browsers()
            .iter()
            .find_map(|browser| browser.captures().file(capture, project).ok())
    }

    /// The DOM view capability `id` of one of project `project`'s tabs, in whichever browser
    /// holds it.
    pub(crate) fn capability(&self, project: &str, id: &str) -> Option<Arc<Capability>> {
        locked(&self.supervisors)
            .values()
            .find_map(|supervisor| supervisor.capabilities().get(id))
            .filter(|capability| capability.serves(project))
    }

    fn files(&self, profile: &str) -> PathBuf {
        self.root.join(FILES_DIRECTORY).join(profile)
    }

    fn launch(&self, profile: Profile, executable: Found) -> Launch {
        let files = self.files(&profile.name);
        let extensions: ProfileCheck = match profile.name.starts_with(profile::AUTO_PREFIX) {
            true => {
                let own = self.extensions.clone();
                Arc::new(move || Ok(Some(own.clone())))
            }
            false => {
                let (storage, name) = (self.storage.clone(), profile.name.clone());
                Arc::new(move || {
                    let profiles = SessionDatabase::open_state(&storage)
                        .and_then(|database| database.browser_profiles())
                        .map_err(|error| error.to_string())?;
                    Ok(profiles
                        .into_iter()
                        .find(|profile| profile.name == name)
                        .map(|profile| profile.extensions))
                })
            }
        };
        Launch {
            executable,
            log: profile.dir.join(LOG_FILE),
            extensions,
            profile,
            files: Files {
                downloads: files.join(DOWNLOADS_DIRECTORY),
                uploads: files.join(UPLOADS_DIRECTORY),
                incognito: files.join(INCOGNITO_DIRECTORY),
                shown: self.root.join(PROJECT_DOWNLOADS_DIRECTORY),
                captures: files.join(CAPTURES_DIRECTORY),
            },
            sandbox: self.sandbox.clone(),
            names: self.tab_names.clone(),
            user_agent: self.user_agent.clone(),
            webgl: self.webgl,
        }
    }

    /// Project `project`'s browser, which the event stream tells of from now on.
    pub(crate) async fn status(&self, project: &str) -> Result<BrowserStatus, ServingError> {
        self.know(project);
        let profile = self.named(project).await?;
        let own = profile
            .clone()
            .unwrap_or_else(|| profile::auto_name(project));
        let found = self.find();
        let (running, tabs, _) = self.project_state(&self.all(), project, &own);
        let sandbox = self.sandbox.unsandboxed();
        let (filter_lists, extensions) = match &profile {
            Some(name) => {
                let name = name.clone();
                self.stored(move |database| {
                    let stored = stored_profile(database, &name)?;
                    Ok((
                        stored
                            .as_ref()
                            .map(|profile| parsed(&profile.filter_lists))
                            .unwrap_or_default(),
                        read_extensions(
                            stored.map(|profile| profile.extensions).unwrap_or_default(),
                        ),
                    ))
                })
                .await?
            }
            None => {
                let own = self.extensions.clone();
                let extensions = task::spawn_blocking(move || read_extensions(own))
                    .await
                    .map_err(StoreError::from)?;
                (self.filter_lists.clone(), extensions)
            }
        };
        Ok(BrowserStatus {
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
            running,
            profile,
            filter_lists,
            extensions,
            tabs,
            install: self.install.borrow().clone(),
        })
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

    /// Ends the run of `session` that `request` ends, and answers as its tab does. `None` when no
    /// such run drives a tab. A session may end its run in a profile or a project it may no longer
    /// use, or once its space is gone, since no other run can start on the tab until then.
    pub(super) fn end_own_run(
        &self,
        session: Option<&str>,
        request: &AgentRequest,
    ) -> Option<Value> {
        let AgentRequest::Drive {
            tab: Some(tab),
            event: RunEvent::End { run, waiting },
        } = request
        else {
            return None;
        };
        let session = session?;
        self.running_browsers()
            .iter()
            .any(|browser| browser.end_own_run(tab, session, run, waiting.as_deref()))
            .then(|| json!({ "tab": tab }))
    }

    /// Runs one agent call of `asker` in the browsers of the profiles they see: an `open` in the
    /// profile it names, else in the project's own; a call that names a tab on the browser holding
    /// it; a `download` on whichever browser holds it; a call that names a capture on the browser
    /// that keeps it; any other on the browser holding the project's active tab, else the
    /// project's own. A `status` lists the project's tabs, downloads and captures in every browser
    /// and the named profiles. An `open` holds the project's switch and its profile's guard, so
    /// neither a switch nor a deletion strands its tab. A session opens no tab while it waits for
    /// one the user holds in any browser.
    pub(super) async fn agent(
        &self,
        asker: &Asker,
        request: AgentRequest,
    ) -> Result<Value, AgentError> {
        let project = asker.project.as_str();
        let caller = asker.caller();
        let shown = self.shown(|name| asker.sees(name));
        if agent::opens_without_a_tab(&request)
            && let Some(held) = shown
                .running()
                .iter()
                .find_map(|browser| browser.awaited_by(project, caller.session))
        {
            return Err(BrowserError::UserHolds(held).into());
        }
        if let AgentRequest::Download { guid } = &request {
            let found = shown
                .running()
                .iter()
                .find_map(|browser| browser.agent_download(guid, project));
            return Ok(agent::downloaded(found, guid)?);
        }
        if let AgentRequest::DrawingExport { drawing, options } = request {
            let slot = deck_export::admit(project)?;
            let drawing = deck_export::drawing_text(&drawing)?;
            let exported = export_drawing(&slot, self.supervisor_of(asker), &drawing, options)
                .await
                .map_err(|error| error.to_string())?;
            return Ok(json!(exported));
        }
        let switch = self.switches.of(project);
        let _switching = match request {
            AgentRequest::Open { .. } => Some(switch.read().await),
            _ => None,
        };
        let failed = |error: ServingError| error.to_string();
        let mut _opening_in = None;
        let supervisor = match &request {
            AgentRequest::Open { profile, .. } => {
                let profile = match profile {
                    Some(name) => self.chosen(project, name)?,
                    None => self
                        .profile_seen(project, |name| asker.sees(name))
                        .await
                        .map_err(|error| failed(error.into()))?,
                };
                _opening_in = Some(self.profile_guards.of(&profile.name).read_owned().await);
                if profile.name != profile::auto_name(project)
                    && !self.names(asker).await?.contains(&profile.name)
                {
                    return Err(NO_SUCH_PROFILE.to_owned().into());
                }
                self.serving(profile, Some(project))?
            }
            AgentRequest::Status | AgentRequest::Render { .. } | AgentRequest::Prerender { .. } => {
                self.supervisor_of(asker).await.map_err(failed)?
            }
            request if let Some(capture) = request.capture() => shown
                .capture_holder(project, capture)
                .ok_or_else(|| BrowserError::from(CaptureError::Missing(capture.to_owned())))?,
            request => {
                let holding = match request.tab() {
                    Some(tab) => shown.holding(project, tab),
                    None => shown.active_holder(project),
                };
                match holding {
                    Some(holding) => holding,
                    None => self.supervisor_of(asker).await.map_err(failed)?,
                }
            }
        };
        let own = &supervisor.profile().name;
        asker.check(own, &request)?;
        let listing = matches!(request, AgentRequest::Status);
        let mut answer = agent::run(&supervisor, project, caller, request).await?;
        if listing {
            let (running, tabs, active) = self.project_state(&shown, project, own);
            answer[RUNNING_FIELD] = json!(running);
            answer[TABS_FIELD] = json!(agent::listed(&tabs));
            answer[ACTIVE_FIELD] = json!(active);
            answer[PROFILES_FIELD] = json!(self.names(asker).await?);
            let browsers = shown.running();
            answer[DOWNLOADS_FIELD] = json!(
                browsers
                    .iter()
                    .flat_map(|browser| browser.downloads(project))
                    .collect::<Vec<_>>()
            );
            answer[CAPTURES_FIELD] = json!(
                browsers
                    .iter()
                    .flat_map(|browser| browser.captures().listed(project))
                    .collect::<Vec<_>>()
            );
        }
        asker.mask(&mut answer);
        Ok(answer)
    }

    /// Profile `name` for project `project`'s `open`: its own, or one a named profile may take.
    fn chosen(&self, project: &str, name: &str) -> Result<Profile, String> {
        if name != profile::auto_name(project) && profile::check_name(name).is_err() {
            return Err(NO_SUCH_PROFILE.to_owned());
        }
        Ok(self.profile(name.to_owned()))
    }

    /// The names of the named profiles `asker` sees.
    async fn names(&self, asker: &Asker) -> Result<Vec<String>, String> {
        let profiles = self
            .stored(SessionDatabase::browser_profiles)
            .await
            .map_err(|error| error.to_string())?;
        Ok(profiles
            .into_iter()
            .map(|profile| profile.name)
            .filter(|name| asker.sees(name))
            .collect())
    }

    /// The named profiles, each with the projects that use it.
    pub(crate) fn profiles(&self) -> Result<Vec<ProfileView>, ProfileError> {
        let database = self.database()?;
        let assigned = database.browser_project_profiles()?;
        Ok(database
            .browser_profiles()?
            .into_iter()
            .map(|profile| self.view_of(profile, &assigned))
            .collect())
    }

    /// It reads the disk.
    fn view_of(&self, profile: BrowserProfile, assigned: &HashMap<String, String>) -> ProfileView {
        let running = self.running_profile(&profile.name).is_some();
        profile_view(profile, assigned, running)
    }

    /// Makes profile `name` in `space`. It filters with `[browser] filter_lists` and loads
    /// `[browser] extensions`.
    pub(crate) fn create_profile(
        &self,
        name: &str,
        space: SpaceId,
    ) -> Result<ProfileView, ProfileError> {
        profile::check_name(name)?;
        let created = BrowserProfile {
            name: name.to_owned(),
            created_ms: now_ms(),
            filter_lists: self.filter_lists.iter().map(ToString::to_string).collect(),
            extensions: self.extensions.clone(),
        };
        if !self.database()?.create_browser_profile(
            &created.name,
            created.created_ms,
            &created.filter_lists,
            &created.extensions,
            space,
        )? {
            return Err(ProfileError::Exists);
        }
        Ok(self.view_of(created, &HashMap::new()))
    }

    /// Makes named profile `name` filter with `lists`, each once in the order given, from its
    /// browser's next request on.
    pub(crate) fn set_filter_lists(
        &self,
        name: &str,
        lists: Vec<FilterList>,
    ) -> Result<ProfileView, ProfileError> {
        if name.starts_with(profile::AUTO_PREFIX) {
            return Err(ProfileError::OwnFilterLists);
        }
        profile::check_name(name)?;
        let mut stored: Vec<String> = Vec::with_capacity(lists.len());
        for list in lists.iter().map(ToString::to_string) {
            if !stored.contains(&list) {
                stored.push(list);
            }
        }
        let database = self.database()?;
        if !database.set_browser_profile_filter_lists(name, &stored)? {
            return Err(ProfileError::Missing);
        }
        let supervisor = locked(&self.supervisors).get(name).cloned();
        if let Some(supervisor) = supervisor {
            self.filter(name, &supervisor);
        }
        let assigned = database.browser_project_profiles()?;
        let profile = database
            .browser_profiles()?
            .into_iter()
            .find(|profile| profile.name == name)
            .ok_or(ProfileError::Missing)?;
        Ok(self.view_of(profile, &assigned))
    }

    /// Makes named profile `name` load the unpacked extensions in `directories`, each once in the
    /// order given, once each holds a Manifest V3 extension and the browser this machine runs
    /// loads extensions. A running browser of the profile starts again to load them, its tabs
    /// reopened. It holds the profile's guard, so a deletion never races it.
    pub(crate) async fn set_extensions(
        &self,
        name: &str,
        directories: Vec<PathBuf>,
    ) -> Result<ProfileView, ProfileError> {
        if name.starts_with(profile::AUTO_PREFIX) {
            return Err(ProfileError::OwnExtensions);
        }
        profile::check_name(name)?;
        let mut unique: Vec<PathBuf> = Vec::with_capacity(directories.len());
        for directory in directories {
            if !unique.contains(&directory) {
                unique.push(directory);
            }
        }
        if !unique.is_empty()
            && let Some(reason) = self.find().ok().as_ref().and_then(extensions::unsupported)
        {
            return Err(ProfileError::ExtensionsUnsupported(reason));
        }
        let checked = unique.clone();
        task::spawn_blocking(move || checked.iter().try_for_each(|path| extensions::check(path)))
            .await
            .map_err(StoreError::from)??;
        let _setting = self.profile_guards.of(name).read_owned().await;
        let stored = name.to_owned();
        if !self
            .stored(move |database| database.set_browser_profile_extensions(&stored, &unique))
            .await?
        {
            return Err(ProfileError::Missing);
        }
        let supervisor = locked(&self.supervisors).get(name).cloned();
        if let Some(supervisor) = supervisor {
            supervisor.restart().await;
            self.changes.browsers();
        }
        let wanted = name.to_owned();
        let (profile, assigned) = self
            .stored(move |database| {
                Ok((
                    stored_profile(database, &wanted)?,
                    database.browser_project_profiles()?,
                ))
            })
            .await?;
        let profile = profile.ok_or(ProfileError::Missing)?;
        let running = self.running_profile(name).is_some();
        Ok(
            task::spawn_blocking(move || profile_view(profile, &assigned, running))
                .await
                .map_err(StoreError::from)?,
        )
    }

    /// What importing the cookies `request` names into `target`'s profile would bring in, per
    /// domain. Nothing is written, and the browser does not start.
    pub(crate) async fn preview_cookies(
        &self,
        target: CookieTarget<'_>,
        request: CookieImport,
    ) -> Result<CookieReport, ProfileError> {
        let profile = self.cookie_profile(target).await?;
        self.exists(&profile).await?;
        Ok(read_cookies(request).await?.preview(cookies::now()))
    }

    /// Imports the cookies `request` names into `target`'s profile, its own context and never an
    /// incognito one, starting its browser when it does not run, and reports what it imported.
    /// The source is read first, as a key store may ask the user, and then the import holds the
    /// project's switch and the profile's guard, so neither a switch nor a deletion races it.
    pub(crate) async fn import_cookies(
        &self,
        target: CookieTarget<'_>,
        request: CookieImport,
    ) -> Result<CookieReport, ProfileError> {
        let read = read_cookies(request).await?;
        let project = match target {
            CookieTarget::Project(project) => Some(project),
            CookieTarget::Profile(_) => None,
        };
        let switch = project.map(|project| self.switches.of(project));
        let _switching = match &switch {
            Some(switch) => Some(switch.read().await),
            None => None,
        };
        let profile = self.cookie_profile(target).await?;
        let _importing = self.profile_guards.of(&profile.name).read_owned().await;
        self.exists(&profile).await?;
        let supervisor = self.serving(profile, project).map_err(served)?;
        let browser = supervisor.browser().await.map_err(served)?;
        read.import(&browser, cookies::now()).await.map_err(served)
    }

    /// The profile cookies for `target` go to: the named one, or the one the project uses.
    async fn cookie_profile(&self, target: CookieTarget<'_>) -> Result<Profile, ProfileError> {
        match target {
            CookieTarget::Profile(name) => {
                profile::check_name(name)?;
                Ok(self.profile(name.to_owned()))
            }
            CookieTarget::Project(project) => Ok(self.profile_for(project).await?),
        }
    }

    /// Refuses a named `profile` the database does not keep.
    async fn exists(&self, profile: &Profile) -> Result<(), ProfileError> {
        if profile.name.starts_with(profile::AUTO_PREFIX) {
            return Ok(());
        }
        let name = profile.name.clone();
        match self
            .stored(move |database| stored_profile(database, &name))
            .await?
        {
            Some(_) => Ok(()),
            None => Err(ProfileError::Missing),
        }
    }

    /// Removes profile `name` and its files, unless a project uses it, its browser here still
    /// shows a tab or a viewer, or another process runs it. Its browser here stops for good, even
    /// one starting or restarting. Under the profile's lock its directories move aside, so a
    /// profile made again by the same name at once starts empty, and then go.
    pub(crate) async fn delete_profile(&self, name: &str) -> Result<(), ProfileError> {
        profile::check_name(name)?;
        let guard = self.profile_guards.of(name);
        let (tombstones, _owned) = {
            let _deleting = guard.write().await;
            let ours = locked(&self.supervisors).get(name).cloned();
            let open = ours.is_some_and(|supervisor| {
                supervisor.held()
                    || supervisor
                        .current()
                        .is_some_and(|browser| !browser.tab_projects().is_empty())
            });
            if open {
                return Err(ProfileError::Open);
            }
            if self.assigned(name).await? {
                return Err(ProfileError::Assigned);
            }
            let retired = locked(&self.supervisors).remove(name);
            locked(&self.filtering).remove(name);
            if let Some(retired) = retired {
                retired.retire().await;
                self.changes.browsers();
            }
            let profile = self.profile(name.to_owned());
            let owned = profile.lock().map_err(ProfileError::Busy)?;
            let deleted = name.to_owned();
            match self
                .stored(move |database| database.delete_browser_profile(&deleted))
                .await?
            {
                ProfileRemoval::Removed => {}
                ProfileRemoval::Missing => return Err(ProfileError::Missing),
                ProfileRemoval::InUse => return Err(ProfileError::Assigned),
            }
            let directories = [profile.dir, self.files(name)];
            let tombstones = task::spawn_blocking(move || {
                directories
                    .iter()
                    .filter_map(|directory| move_aside(directory).transpose())
                    .collect::<io::Result<Vec<PathBuf>>>()
            })
            .await
            .map_err(StoreError::from)??;
            (tombstones, owned)
        };
        task::spawn_blocking(move || tombstones.iter().try_for_each(fs::remove_dir_all))
            .await
            .map_err(StoreError::from)??;
        Ok(())
    }

    /// Makes project `project` use named profile `profile`, or its own with `None`. When that is
    /// another profile, the project's viewers end so they reconnect to it, its tabs in the one it
    /// used close, and that browser stops once nothing else uses it.
    pub(crate) async fn assign(
        &self,
        project: &str,
        profile: Option<&str>,
    ) -> Result<(), ProfileError> {
        if let Some(name) = profile {
            profile::check_name(name)?;
        }
        let switch = self.switches.of(project);
        let before = {
            let _switching = switch.write().await;
            let before = self.profile_for(project).await?.name;
            let (id, named) = (project.to_owned(), profile.map(str::to_owned));
            let assigned = self
                .stored(move |database| database.assign_browser_profile(&id, named.as_deref()))
                .await?;
            if !assigned {
                return Err(ProfileError::Missing);
            }
            self.changes.browsers();
            let after = profile.map_or_else(|| profile::auto_name(project), str::to_owned);
            if after == before {
                return Ok(());
            }
            self.retire_views(project);
            let old = locked(&self.supervisors).get(&before).cloned();
            if let Some(browser) = old.and_then(|old| old.current()) {
                browser.close_project_tabs(project).await;
            }
            before
        };
        self.stop_unused(&before, project).await?;
        Ok(())
    }

    /// Stops profile `name`'s browser, even one starting or restarting, unless a project uses
    /// the profile, a tab of any project is open in it, or a viewer of a project other than
    /// `leaving`, which just left it, holds it.
    async fn stop_unused(&self, name: &str, leaving: &str) -> Result<(), StoreError> {
        let guard = self.profile_guards.of(name);
        let _stopping = guard.write().await;
        let supervisor = locked(&self.supervisors).get(name).cloned();
        let Some(supervisor) = supervisor else {
            return Ok(());
        };
        let assigned = self.assigned(name).await?;
        let open = supervisor
            .current()
            .is_some_and(|browser| !browser.tab_projects().is_empty());
        if assigned || open || supervisor.held_beside(leaving) {
            return Ok(());
        }
        supervisor.stop().await;
        self.changes.browsers();
        Ok(())
    }

    /// Every running browser, by profile name, each project named as `names` does by its id.
    pub(crate) async fn running_list(
        &self,
        names: &HashMap<String, String>,
    ) -> Result<Vec<RunningBrowser>, StoreError> {
        let assigned = self
            .stored(SessionDatabase::browser_project_profiles)
            .await?;
        let listed = self.all().0.into_iter().filter_map(|supervisor| {
            let browser = supervisor.current()?;
            let profile = supervisor.profile().name.clone();
            let mut projects = browser.tab_projects();
            projects.extend(
                profile
                    .strip_prefix(profile::AUTO_PREFIX)
                    .map(str::to_owned),
            );
            projects.extend(
                assigned
                    .iter()
                    .filter(|(_, named)| **named == profile)
                    .map(|(project, _)| project.clone()),
            );
            Some(async move {
                RunningBrowser {
                    projects: projects
                        .into_iter()
                        .map(|id| RunningProject {
                            name: names.get(&id).cloned(),
                            tabs: browser.summaries(&id).len(),
                            id,
                        })
                        .collect(),
                    pid: browser.pid(),
                    memory_bytes: browser.memory_bytes().await,
                    profile,
                }
            })
        });
        Ok(join_all(listed).await)
    }

    /// Stops profile `name`'s browser with every tab in it, whoever uses them, and says whether
    /// it ran. Pages that show its tabs close, and the next use starts it again.
    pub(crate) async fn stop_running(&self, name: &str) -> bool {
        let guard = self.profile_guards.of(name);
        let _stopping = guard.write().await;
        let Some(supervisor) = self.running_profile(name) else {
            return false;
        };
        supervisor.stop().await;
        self.tabs_changed.send_modify(|generation| *generation += 1);
        self.changes.browsers();
        true
    }

    /// Whether a project uses named profile `name`.
    async fn assigned(&self, name: &str) -> Result<bool, StoreError> {
        let wanted = name.to_owned();
        self.stored(move |database| {
            Ok(database
                .browser_project_profiles()?
                .values()
                .any(|named| *named == wanted))
        })
        .await
    }

    /// Stops each browser nothing used for [`IDLE_STOP`], until `stop`.
    pub(crate) async fn stop_when_idle(self: Arc<Self>, stop: CancellationToken) {
        let mut sweeps = time::interval(SWEEP_EVERY);
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = sweeps.tick() => {
                    self.refresh_filters().await;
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

    /// Forgets project `project`, as once it is removed: its viewers end, its tabs close in every
    /// browser, its own profile's browser stops, it no longer uses a named profile, whose browser
    /// stops once nothing else uses it, and the event stream tells of it no more. Its switch is
    /// held while its tabs close, so no tab of it opens meanwhile.
    pub(crate) async fn remove(&self, project: &str) {
        let switch = self.switches.of(project);
        let named = {
            let _removing = switch.write().await;
            self.retire_views(project);
            for browser in self.running_browsers() {
                browser.close_project_tabs(project).await;
            }
            let named = self.named(project).await;
            let id = project.to_owned();
            if let Err(error) = self
                .stored(move |database| database.assign_browser_profile(&id, None))
                .await
            {
                tracing::warn!(%error, project, "a removed project kept its browser profile");
            }
            locked(&self.known).remove(project);
            named
        };
        let own = locked(&self.supervisors).remove(&profile::auto_name(project));
        if let Some(own) = own {
            own.stop().await;
        }
        let stopped = match named {
            Ok(Some(named)) => self.stop_unused(&named, project).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = stopped {
            tracing::warn!(%error, project, "a removed project's browser profile may still run");
        }
        self.changes.browsers();
    }

    /// Stops every browser at once, each as gracefully as [`Supervisor::stop`] does.
    pub(crate) async fn stop_all(&self) {
        self.stop(self.take_supervisors()).await;
    }

    /// Stops this process's browsers, when it runs any, so the `caudra serve` that now serves
    /// the state directory can take their profiles. They are gone from this process's lists at
    /// once.
    pub(crate) fn yield_to_server(self: &Arc<Self>, runtime: &Handle) {
        let supervisors = self.take_supervisors();
        if supervisors.is_empty() {
            return;
        }
        let browsers = Arc::clone(self);
        runtime.spawn(async move { browsers.stop(supervisors).await });
    }

    /// Whether this process supervises any browser.
    #[cfg(test)]
    pub(crate) fn supervises(&self) -> bool {
        !locked(&self.supervisors).is_empty()
    }

    fn take_supervisors(&self) -> Vec<Arc<Supervisor>> {
        std::mem::take(&mut *locked(&self.supervisors))
            .into_values()
            .collect()
    }

    async fn stop(&self, supervisors: Vec<Arc<Supervisor>>) {
        join_all(supervisors.iter().map(|supervisor| supervisor.stop())).await;
        self.changes.browsers();
    }
}

/// Exports the deck the drawing file `drawing` holds in a throwaway tab of `supervisor`'s browser,
/// with the print page of the embedded web UI, by the deadline of `slot`, which starting the
/// browser counts against.
pub(crate) async fn export_drawing(
    slot: &Slot<'_>,
    supervisor: impl Future<Output = Result<Arc<Supervisor>, ServingError>>,
    drawing: &str,
    options: ExportOptions,
) -> Result<Exported, ExportError> {
    let assets =
        print_assets().ok_or_else(|| ExportError::Unavailable(NO_PRINT_PAGE.to_owned()))?;
    slot.within(async {
        let browser = supervisor.await?.browser().await?;
        Ok(deck_export::export(&browser, assets, drawing, options).await?)
    })
    .await
}

/// The cookies `request` names, read off the async runtime.
async fn read_cookies(request: CookieImport) -> Result<Cookies, ProfileError> {
    let domains = cookies::domains(&request.domains)?;
    let declined = match request.declined.is_empty() {
        true => Vec::new(),
        false => cookies::domains(&request.declined)?,
    };
    Ok(
        task::spawn_blocking(move || Cookies::read(&request.from, domains, &declined))
            .await
            .map_err(StoreError::from)??,
    )
}

/// Why the browser a cookie import writes to did not take it.
fn served(error: BrowserError) -> ProfileError {
    match error {
        BrowserError::ProfileBusy { .. } => ProfileError::Busy(error),
        error => ProfileError::Browser(error),
    }
}

/// Named profile `name`, `None` when there is no such profile.
fn stored_profile(
    database: &SessionDatabase,
    name: &str,
) -> Result<Option<BrowserProfile>, SessionError> {
    Ok(database
        .browser_profiles()?
        .into_iter()
        .find(|profile| profile.name == name))
}

/// The filter lists named profile `name` keeps, none when there is no such profile.
fn stored_lists(database: &SessionDatabase, name: &str) -> Result<Vec<FilterList>, SessionError> {
    Ok(stored_profile(database, name)?
        .map(|profile| parsed(&profile.filter_lists))
        .unwrap_or_default())
}

/// Named profile `profile` with the projects in `assigned` that use it. It reads the disk.
fn profile_view(
    profile: BrowserProfile,
    assigned: &HashMap<String, String>,
    running: bool,
) -> ProfileView {
    let mut projects: Vec<String> = assigned
        .iter()
        .filter(|(_, named)| **named == profile.name)
        .map(|(project, _)| project.clone())
        .collect();
    projects.sort();
    ProfileView {
        running,
        filter_lists: parsed(&profile.filter_lists),
        extensions: read_extensions(profile.extensions),
        name: profile.name,
        created_ms: profile.created_ms,
        projects,
    }
}

/// The extensions in `directories`, each as its manifest names it now. It reads the disk.
fn read_extensions(directories: Vec<PathBuf>) -> Vec<Extension> {
    directories
        .iter()
        .map(|directory| Extension::read(directory))
        .collect()
}

/// The filter lists `stored` names, without any this build cannot read.
fn parsed(stored: &[String]) -> Vec<FilterList> {
    stored
        .iter()
        .filter_map(|list| {
            list.parse()
                .inspect_err(|error| tracing::warn!(%error, "skipped a stored filter list"))
                .ok()
        })
        .collect()
}

/// Renames `directory` aside, so nothing that starts again at its path finds any of it: where it
/// went, `None` when nothing was there.
fn move_aside(directory: &Path) -> io::Result<Option<PathBuf>> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut aside = directory.as_os_str().to_owned();
    aside.push(format!("{DELETED_SUFFIX}{stamp}"));
    let aside = PathBuf::from(aside);
    match fs::rename(directory, &aside) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
        Ok(()) => Ok(Some(aside)),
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

#[cfg(test)]
mod tests {
    use std::env;

    use caudra_browser::observe::Op;
    use caudra_browser::wire::{ApprovalOp, Owner, TabApproval, TabHold};
    use caudra_storage::sessions::Session;
    use tempfile::TempDir;

    use super::*;
    use crate::sessions::tests::Message;

    const ALLOW_UNSANDBOXED: bool = true;
    const PROJECT: &str = "project-1";
    const MODEL: &str = "anthropic/claude-test";
    const CWD: &str = "/project";
    const TITLE: &str = "Order the parts";
    const NOT_A_SESSION: &str = "cli";
    const APPROVAL: &str = "apr_order-1";

    fn held_by(session: String) -> TabSummary {
        TabSummary {
            id: session.clone(),
            url: String::new(),
            title: String::new(),
            loading: false,
            favicon: None,
            owner: Owner::User,
            incognito: false,
            active: false,
            can_back: false,
            can_forward: false,
            dialog: None,
            file_chooser: None,
            driving: None,
            blocked: 0,
            hold: Some(TabHold {
                session,
                title: None,
                reason: None,
                since: 0,
            }),
            approval: None,
            emulating: None,
            routes: Vec::new(),
        }
    }

    #[test]
    fn a_held_tab_names_the_waiting_session_by_its_title_only_when_the_store_has_one() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let mut store = SessionDatabase::open_state(&state).unwrap();
        let mut titled = Session::<Message, Value, Value>::new(MODEL, CWD);
        titled.set_title(TITLE.to_owned());
        store.save(&titled, None).unwrap();
        let untitled = Session::<Message, Value, Value>::new(MODEL, CWD);
        store.save(&untitled, None).unwrap();
        let browsers = Browsers::new(&state);

        let tabs = browsers.titled(vec![
            held_by(titled.id.to_string()),
            held_by(untitled.id.to_string()),
            held_by(SessionId::generate().to_string()),
            held_by(NOT_A_SESSION.to_owned()),
        ]);

        let titles: Vec<Option<&str>> = tabs
            .iter()
            .map(|tab| tab.hold.as_ref().unwrap().title.as_deref())
            .collect();
        assert_eq!(titles, [Some(TITLE), None, None, None]);
    }

    #[test]
    fn an_approval_names_the_asking_session_by_its_title() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let mut store = SessionDatabase::open_state(&state).unwrap();
        let mut titled = Session::<Message, Value, Value>::new(MODEL, CWD);
        titled.set_title(TITLE.to_owned());
        store.save(&titled, None).unwrap();
        let asked = TabSummary {
            hold: None,
            approval: Some(TabApproval {
                id: APPROVAL.to_owned(),
                session: titled.id.to_string(),
                title: None,
                reason: TITLE.to_owned(),
                op: ApprovalOp::Page(Op::Click),
                label: None,
                role: None,
                value: None,
                clipped: false,
                rect: None,
                since: 0,
            }),
            ..held_by(NOT_A_SESSION.to_owned())
        };

        let tabs = Browsers::new(&state).titled(vec![asked]);

        assert_eq!(
            tabs[0].approval.as_ref().unwrap().title.as_deref(),
            Some(TITLE)
        );
    }

    #[tokio::test]
    async fn no_call_waits_while_a_space_is_asked_which_browsers_it_sees() {
        let temp = TempDir::new().unwrap();
        let browsers = Browsers::new(&StateDir::from_path(temp.path().to_owned())).configured(
            Some(env::current_exe().unwrap()),
            temp.path().to_owned(),
            ALLOW_UNSANDBOXED,
        );
        browsers.supervisor(PROJECT).await.unwrap();

        let shown = browsers.shown(|_| browsers.supervisors.try_lock().is_ok());

        assert_eq!(shown.0.len(), 1);
    }
}
