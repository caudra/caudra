//! One profile's browser over time: started on first use, started again with its tabs reopened
//! by URL when Chromium dies, and stopped once nobody has used it for a while.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_config::WebUserAgent;
use caudra_config::browser::BrowserWebgl;
use futures_util::future::BoxFuture;
use tokio::sync::{broadcast, watch};
use tokio::task;

use crate::BrowserError;
use crate::discover::Found;
use crate::dom::Capabilities;
use crate::extensions;
use crate::filters::FilterEngine;
use crate::launch::launch;
use crate::names::TabNames;
use crate::profile::Profile;
use crate::sandbox::Sandbox;
use crate::tabs::{Browser, Files, Naming, Reopen};
use crate::wire::ServerMessage;

/// Messages a slow viewer may fall behind by before it rereads the tab list.
const EVENT_BUFFER: usize = 1024;
/// Crashes within [`RESTART_WINDOW`] after which the browser stays down until used again.
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
pub const RESTARTED: &str = "The browser stopped unexpectedly and started again. Its tabs were reopened by URL, but not its incognito tabs.";
pub const GAVE_UP: &str =
    "The browser keeps stopping, so it was not started again. Open a tab to try once more.";
pub const RETIRED: &str = "This browser profile was deleted";
pub const RELOADED: &str = "The browser started again to load the profile's extensions. Its tabs were reopened by URL, but not its incognito tabs.";

/// The directories of a profile's unpacked extensions, `None` once the profile is gone, or why
/// that could not be told. It may block.
pub type ProfileCheck = Arc<dyn Fn() -> Result<Option<Vec<PathBuf>>, String> + Send + Sync>;

/// What starting one profile's browser needs.
pub struct Launch {
    pub executable: Found,
    /// The profile, whose directory is under Caudra's state directory and shared with nothing
    /// else.
    pub profile: Profile,
    /// Asked under the profile's lock before Chromium starts, since another process may have
    /// deleted the profile or changed its extensions after this one looked it up.
    pub extensions: ProfileCheck,
    pub files: Files,
    /// Where Chromium's stderr goes.
    pub log: PathBuf,
    pub sandbox: Sandbox,
    /// The tab names every browser of the server draws from.
    pub names: TabNames,
    /// What the browser tells sites it is.
    pub user_agent: WebUserAgent,
    /// What renders WebGL.
    pub webgl: BrowserWebgl,
}

pub struct Supervisor {
    launch: Launch,
    browser: Mutex<Option<Arc<Browser>>>,
    starting: tokio::sync::Mutex<()>,
    events: broadcast::Sender<Arc<ServerMessage>>,
    /// The viewers that hold the browser, counted per project.
    holds: Mutex<HashMap<String, usize>>,
    last_used: Mutex<Instant>,
    crashes: Mutex<VecDeque<Instant>>,
    capabilities: Capabilities,
    /// Set once the profile is deleted: the browser never starts again.
    retired: AtomicBool,
    /// The profile's filter engine, which every browser it starts filters with from then on.
    filters: watch::Sender<Option<Arc<FilterEngine>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the browser from stopping as idle while it lives, as a viewer of a project does.
pub struct Hold {
    supervisor: Arc<Supervisor>,
    project: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut holds = locked(&self.supervisor.holds);
        if let Some(count) = holds.get_mut(&self.project) {
            *count -= 1;
            if *count == 0 {
                holds.remove(&self.project);
            }
        }
        drop(holds);
        self.supervisor.touch();
    }
}

impl Supervisor {
    pub fn new(launch: Launch) -> Arc<Self> {
        Arc::new(Self {
            launch,
            browser: Mutex::default(),
            starting: tokio::sync::Mutex::default(),
            events: broadcast::Sender::new(EVENT_BUFFER),
            holds: Mutex::default(),
            last_used: Mutex::new(Instant::now()),
            crashes: Mutex::default(),
            capabilities: Capabilities::default(),
            retired: AtomicBool::new(false),
            filters: watch::Sender::new(None),
        })
    }

    /// Filters the profile's requests with `engine` from now on, `None` for none, in the running
    /// browser too.
    pub fn set_filters(&self, engine: Option<Arc<FilterEngine>>) {
        self.filters.send_if_modified(|current| {
            let changed = match (current.as_ref(), engine.as_ref()) {
                (Some(current), Some(engine)) => !Arc::ptr_eq(current, engine),
                (None, None) => false,
                _ => true,
            };
            *current = engine;
            changed
        });
    }

    /// The engine the profile filters with.
    pub fn filters(&self) -> Option<Arc<FilterEngine>> {
        self.filters.borrow().clone()
    }

    /// The DOM viewers' live resource capabilities, across restarts.
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    pub fn executable(&self) -> &Found {
        &self.launch.executable
    }

    pub fn profile(&self) -> &Profile {
        &self.launch.profile
    }

    /// Everything every viewer hears, across restarts.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<ServerMessage>> {
        self.events.subscribe()
    }

    /// The running browser, without starting one.
    pub fn current(&self) -> Option<Arc<Browser>> {
        locked(&self.browser)
            .clone()
            .filter(|browser| !browser.is_closed())
    }

    /// The running browser, started first when there is none.
    pub async fn browser(self: &Arc<Self>) -> Result<Arc<Browser>, BrowserError> {
        self.touch();
        if let Some(browser) = self.current() {
            return Ok(browser);
        }
        let _starting = self.starting.lock().await;
        match self.current() {
            Some(browser) => Ok(browser),
            None => self.start().await,
        }
    }

    /// Whether a viewer holds the browser.
    pub fn held(&self) -> bool {
        !locked(&self.holds).is_empty()
    }

    /// Whether a viewer of a project other than `project` holds the browser.
    pub fn held_beside(&self, project: &str) -> bool {
        locked(&self.holds).keys().any(|held| held != project)
    }

    /// Holds the browser for a viewer of project `project`.
    pub fn hold(self: &Arc<Self>, project: &str) -> Hold {
        *locked(&self.holds).entry(project.to_owned()).or_default() += 1;
        self.touch();
        Hold {
            supervisor: Arc::clone(self),
            project: project.to_owned(),
        }
    }

    fn touch(&self) {
        *locked(&self.last_used) = Instant::now();
    }

    /// Stops the browser when nothing holds it and nobody used it for `idle`.
    pub async fn stop_if_idle(&self, idle: Duration) -> bool {
        let idle =
            !self.held() && locked(&self.last_used).elapsed() >= idle && self.current().is_some();
        if idle {
            self.stop().await;
        }
        idle
    }

    pub async fn stop(&self) {
        let _starting = self.starting.lock().await;
        let browser = locked(&self.browser).take();
        if let Some(browser) = browser {
            browser.close().await;
        }
    }

    /// Stops the browser, after a start or a restart under way, for good: once the profile is
    /// deleted, nothing may write to its directory again.
    pub async fn retire(&self) {
        self.retired.store(true, Ordering::Relaxed);
        self.stop().await;
    }

    /// Starts the browser, unless the profile is retired, gone, or another process owns it. The
    /// caller holds `starting`. A browser that crashed and is not reaped yet still holds the
    /// profile, so it goes first, and its tabs open again in the new one.
    async fn start(self: &Arc<Self>) -> Result<Arc<Browser>, BrowserError> {
        let crashed = locked(&self.browser).take_if(|browser| browser.is_closed());
        if let Some(crashed) = &crashed {
            crashed.reap().await;
        }
        let started = self.launch_browser().await;
        match (&started, crashed) {
            (Ok(browser), Some(crashed)) => self.recover(browser, &crashed).await,
            (Err(error), Some(_)) => self.publish(ServerMessage::Error {
                message: error.to_string(),
            }),
            (_, None) => {}
        }
        started
    }

    /// Starts the running browser again, so it loads the profile's extensions as they are now,
    /// and reopens its tabs by URL. A browser that is not running loads them when it starts.
    pub async fn restart(self: &Arc<Self>) {
        let _starting = self.starting.lock().await;
        let Some(running) = locked(&self.browser).take() else {
            return;
        };
        let tabs = running.reopen_list();
        running.close().await;
        match self.launch_browser().await {
            Ok(restarted) => {
                restore(&restarted, tabs).await;
                self.publish(ServerMessage::Restarted {
                    reason: RELOADED.to_owned(),
                });
                restarted.publish_tabs();
            }
            Err(error) => {
                tracing::warn!(%error, profile = self.launch.profile.name, "browser did not start again");
                self.publish(ServerMessage::Error {
                    message: error.to_string(),
                });
            }
        }
    }

    /// Launches Chromium on the profile once no browser holds it, with the profile's extensions
    /// loaded before any tab opens. The caller holds `starting`.
    async fn launch_browser(self: &Arc<Self>) -> Result<Arc<Browser>, BrowserError> {
        if self.retired.load(Ordering::Relaxed) {
            return Err(BrowserError::Refused(RETIRED.to_owned()));
        }
        let setup = &self.launch;
        let lock = setup.profile.lock()?;
        let (read, executable) = (Arc::clone(&setup.extensions), setup.executable.clone());
        let name = setup.profile.name.clone();
        let extensions = task::spawn_blocking(move || {
            let extensions = read()
                .map_err(BrowserError::Launch)?
                .ok_or(BrowserError::ProfileGone(name))?;
            extensions::usable(&executable, extensions)
        })
        .await
        .map_err(|error| BrowserError::Launch(error.to_string()))??;
        let launched = launch(
            &setup.executable,
            &setup.profile.dir,
            &setup.log,
            &setup.sandbox,
            &extensions,
            &setup.user_agent,
            setup.webgl,
        )
        .await?;
        let browser = Browser::start(
            launched,
            lock,
            self.events.clone(),
            setup.files.clone(),
            setup.executable.flavor,
            self.filters.subscribe(),
            setup.names.clone(),
        )
        .await?;
        #[cfg(unix)]
        if let Err(error) = extensions::load(&browser.cdp, &extensions).await {
            browser.reap().await;
            return Err(error);
        }
        *locked(&self.browser) = Some(Arc::clone(&browser));
        tokio::spawn(Arc::clone(self).restart_when_closed(Arc::clone(&browser)));
        tracing::info!(
            executable = %setup.executable.path.display(),
            profile = setup.profile.name,
            extensions = extensions.len(),
            "browser started"
        );
        Ok(browser)
    }

    /// Boxed as `Send` because restarting starts the browser again, which spawns this.
    fn restart_when_closed(self: Arc<Self>, browser: Arc<Browser>) -> BoxFuture<'static, ()> {
        Box::pin(self.restart_after_crash(browser))
    }

    async fn restart_after_crash(self: Arc<Self>, browser: Arc<Browser>) {
        browser.cdp.closed().cancelled().await;
        let _starting = self.starting.lock().await;
        let crashed = {
            let mut current = locked(&self.browser);
            let crashed = current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &browser));
            if crashed {
                *current = None;
            }
            crashed
        };
        browser.reap().await;
        if !crashed {
            return;
        }
        tracing::warn!(
            profile = self.launch.profile.name,
            "browser stopped unexpectedly"
        );
        if !self.may_restart() {
            self.publish(ServerMessage::Error {
                message: GAVE_UP.to_owned(),
            });
            return;
        }
        match self.launch_browser().await {
            Ok(restarted) => self.recover(&restarted, &browser).await,
            Err(error) => self.publish(ServerMessage::Error {
                message: error.to_string(),
            }),
        }
    }

    /// Opens the tabs `crashed` held in `restarted`, and tells viewers it started again.
    async fn recover(&self, restarted: &Arc<Browser>, crashed: &Browser) {
        restore(restarted, crashed.reopen_list()).await;
        self.publish(ServerMessage::Restarted {
            reason: RESTARTED.to_owned(),
        });
        restarted.publish_tabs();
    }

    fn may_restart(&self) -> bool {
        let mut crashes = locked(&self.crashes);
        crashes.retain(|crash| crash.elapsed() < RESTART_WINDOW);
        crashes.push_back(Instant::now());
        crashes.len() <= MAX_RESTARTS
    }

    fn publish(&self, message: ServerMessage) {
        let _ = self.events.send(Arc::new(message));
    }
}

/// Opens `tabs` again, each in its project under the name it had.
async fn restore(browser: &Arc<Browser>, tabs: Vec<Reopen>) {
    for Reopen {
        url,
        owner,
        project,
        name,
    } in tabs
    {
        if let Err(error) = browser
            .open(&url, owner, &project, false, Naming::Kept(name))
            .await
        {
            tracing::warn!(%error, %url, project, "could not reopen a tab");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_config::WebUserAgent;
    use caudra_config::browser::BrowserWebgl;
    use tempfile::TempDir;

    use super::{Launch, Supervisor, TabNames};
    use crate::BrowserError;
    use crate::discover::{Flavor, Found, Source};
    use crate::profile::Profile;
    use crate::sandbox::Sandbox;
    use crate::tabs::Files;

    const NAME: &str = "work";

    #[tokio::test]
    async fn a_profile_another_process_deleted_never_starts_again() {
        let state = TempDir::new().unwrap();
        let profile = Profile {
            name: NAME.to_owned(),
            dir: state.path().join(NAME),
            lock: state.path().join("work.lock"),
        };
        let supervisor = Supervisor::new(Launch {
            executable: Found {
                path: state.path().join("chrome"),
                source: Source::Config,
                flavor: Flavor::Full,
            },
            profile: profile.clone(),
            extensions: Arc::new(|| Ok(None)),
            files: Files {
                downloads: state.path().join("downloads"),
                uploads: state.path().join("uploads"),
                incognito: state.path().join("incognito"),
                shown: state.path().join("shown"),
                captures: state.path().join("captures"),
            },
            log: state.path().join("chrome.log"),
            sandbox: Sandbox::of_this_machine(true),
            names: TabNames::default(),
            user_agent: WebUserAgent::Auto,
            webgl: BrowserWebgl::Auto,
        });

        let started = supervisor.browser().await.map(drop);

        assert_eq!(started, Err(BrowserError::ProfileGone(NAME.to_owned())));
        assert!(!profile.dir.exists());
    }
}
