//! One project's browser over time: started on first use, started again with its tabs reopened
//! by URL when Chromium dies, and stopped once nobody has used it for a while.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tokio::sync::broadcast;

use crate::BrowserError;
use crate::discover::Found;
use crate::dom::Capabilities;
use crate::launch::launch;
use crate::sandbox::Sandbox;
use crate::tabs::{Browser, Files};
use crate::wire::{Owner, ServerMessage};

/// Messages a slow viewer may fall behind by before it rereads the tab list.
const EVENT_BUFFER: usize = 1024;
/// Crashes within [`RESTART_WINDOW`] after which the browser stays down until used again.
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
pub const RESTARTED: &str =
    "The browser stopped unexpectedly and started again; its tabs were reopened by URL.";
pub const GAVE_UP: &str =
    "The browser keeps stopping, so it was not started again. Open a tab to try once more.";

/// What starting this project's browser needs.
pub struct Launch {
    pub executable: Found,
    /// The profile directory, under Caudra's state directory and shared with nothing else.
    pub profile: PathBuf,
    pub files: Files,
    /// Where Chromium's stderr goes.
    pub log: PathBuf,
    pub sandbox: Sandbox,
}

pub struct Supervisor {
    launch: Launch,
    browser: Mutex<Option<Arc<Browser>>>,
    starting: tokio::sync::Mutex<()>,
    events: broadcast::Sender<Arc<ServerMessage>>,
    holds: AtomicUsize,
    last_used: Mutex<Instant>,
    crashes: Mutex<VecDeque<Instant>>,
    capabilities: Capabilities,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the browser from stopping as idle while it lives, as a viewer does.
pub struct Hold(Arc<Supervisor>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.holds.fetch_sub(1, Ordering::Relaxed);
        self.0.touch();
    }
}

impl Supervisor {
    pub fn new(launch: Launch) -> Arc<Self> {
        Arc::new(Self {
            launch,
            browser: Mutex::default(),
            starting: tokio::sync::Mutex::default(),
            events: broadcast::Sender::new(EVENT_BUFFER),
            holds: AtomicUsize::default(),
            last_used: Mutex::new(Instant::now()),
            crashes: Mutex::default(),
            capabilities: Capabilities::default(),
        })
    }

    /// The DOM viewers' live resource capabilities, across restarts.
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    pub fn executable(&self) -> &Found {
        &self.launch.executable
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

    pub fn hold(self: &Arc<Self>) -> Hold {
        self.holds.fetch_add(1, Ordering::Relaxed);
        self.touch();
        Hold(Arc::clone(self))
    }

    fn touch(&self) {
        *locked(&self.last_used) = Instant::now();
    }

    /// Stops the browser when nothing holds it and nobody used it for `idle`.
    pub async fn stop_if_idle(&self, idle: Duration) -> bool {
        let idle = self.holds.load(Ordering::Relaxed) == 0
            && locked(&self.last_used).elapsed() >= idle
            && self.current().is_some();
        if idle {
            self.stop().await;
        }
        idle
    }

    pub async fn stop(&self) {
        let _starting = self.starting.lock().await;
        if let Some(browser) = locked(&self.browser).take() {
            browser.kill();
        }
    }

    async fn start(self: &Arc<Self>) -> Result<Arc<Browser>, BrowserError> {
        let setup = &self.launch;
        let launched = launch(
            &setup.executable,
            &setup.profile,
            &setup.log,
            &setup.sandbox,
        )
        .await?;
        let browser = Browser::start(
            launched,
            self.events.clone(),
            setup.files.clone(),
            setup.executable.flavor,
        )
        .await?;
        *locked(&self.browser) = Some(Arc::clone(&browser));
        tokio::spawn(Arc::clone(self).restart_when_closed(Arc::clone(&browser)));
        tracing::info!(
            executable = %setup.executable.path.display(),
            profile = %setup.profile.display(),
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
        browser.kill();
        if !crashed {
            return;
        }
        tracing::warn!(profile = %self.launch.profile.display(), "browser stopped unexpectedly");
        if !self.may_restart() {
            self.publish(ServerMessage::Error {
                message: GAVE_UP.to_owned(),
            });
            return;
        }
        match self.start().await {
            Ok(restarted) => {
                restore(&restarted, browser.reopen_list()).await;
                self.publish(ServerMessage::Restarted {
                    reason: RESTARTED.to_owned(),
                });
                self.publish(restarted.tabs_message());
            }
            Err(error) => self.publish(ServerMessage::Error {
                message: error.to_string(),
            }),
        }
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

/// Opens `tabs` again, the first in the window Chromium starts with.
async fn restore(browser: &Arc<Browser>, tabs: Vec<(String, Owner)>) {
    let mut first = browser.active();
    for (url, owner) in tabs {
        let reopened = match first.take() {
            Some(id) => browser.navigate(&id, &url).await.map(|()| id),
            None => browser.open(&url, owner).await,
        };
        match reopened {
            Ok(id) => browser.set_owner(&id, owner),
            Err(error) => tracing::warn!(%error, %url, "could not reopen a tab"),
        }
    }
}
