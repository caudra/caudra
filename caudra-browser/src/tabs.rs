//! The tabs of one running Chromium: what each shows, who controls it, its console and network
//! rings, and which windows render. A viewer of any kind attaches to a tab through
//! [`Browser::attach`], and its input passes [`Browser::claim_for_user`] first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::process::Child;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, watch};
use tokio::time;

use crate::BrowserError;
use crate::cdp::{BROWSER_SESSION, Cdp, CdpError, Event};
use crate::discover::Flavor;
use crate::launch::Launched;
use crate::origin::sources::{RECORD_STACKS, Sources};
use crate::snapshot::Refs;
use crate::wire::{
    ConsoleEntry, Dialog, Download, DownloadState, FileChooser, NetworkEntry, Owner, Picker,
    ServerMessage, TabSummary, UploadFile,
};

/// Console entries and requests kept per tab.
const RING: usize = 500;
const READY_WAIT: Duration = Duration::from_secs(10);
const BLANK: &str = "about:blank";
const DEVTOOLS_SCHEME: &str = "devtools://";
const PAGE_TYPE: &str = "page";
const PAGE_WORLD: &str = "caudra-page";
const SELECTION_BINDING: &str = "__caudraSelection";
const PICKER_BINDING: &str = "__caudraPicker";
const TITLE_BINDING: &str = "__caudraTitle";
const PAGE_SCRIPT: &str = include_str!("../assets/page.js");
const MAX_UPLOAD_NAME: usize = 200;
const WINDOW_NORMAL: &str = "normal";
const WINDOW_MINIMIZED: &str = "minimized";
const CAPTURE: &str = "Page.captureScreenshot";
const HTTP_OK: u16 = 200;
/// How long a capture may take. Chromium never answers one that a main-frame navigation overtakes,
/// and a navigation that started just before it can hide that from the tab's events.
pub const CAPTURE_DEADLINE: Duration = Duration::from_secs(3);
const TAB_DOMAINS: &[&str] = &[
    "Page.enable",
    "Runtime.enable",
    "Network.enable",
    "Log.enable",
    "DOM.enable",
];
/// Reads the icon the page declares, inside the page, so the UI shows it as a `data:` URL and
/// never loads anything from the page's origin. Chromium requests `/favicon.ico` itself, so a
/// guess at it here would only add a second request to the page's console and network lists.
const FAVICON_SCRIPT: &str = r#"(async () => {
  const link = document.querySelector('link[rel~="icon"]');
  const href = link && link.href;
  if (!href) return null;
  if (href.startsWith('data:')) return href.length < 90000 ? href : null;
  try {
    const response = await fetch(href, { credentials: 'include' });
    if (!response.ok) return null;
    const blob = await response.blob();
    if (blob.size > 65536 || !blob.type.startsWith('image/')) return null;
    return await new Promise(done => { const reader = new FileReader(); reader.onload = () => done(reader.result); reader.readAsDataURL(blob); });
  } catch { return null; }
})()"#;
const PICK_SCRIPT: &str = "function(index) { const select = document.activeElement; if (!(select instanceof HTMLSelectElement)) return false; select.selectedIndex = index; select.dispatchEvent(new Event('input', { bubbles: true })); select.dispatchEvent(new Event('change', { bubbles: true })); return true; }";

pub(crate) struct Tab {
    pub id: String,
    /// The registry's own session, which keeps the tab's state.
    pub session: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub favicon: Option<String>,
    pub owner: Owner,
    pub console: VecDeque<ConsoleEntry>,
    pub network: VecDeque<Request>,
    /// The main document's loader: requests since its last navigation carry it.
    pub loader: String,
    pub refs: Refs,
    pub dialog: Option<Dialog>,
    pub file_chooser: Option<FileChooser>,
    /// Set once every domain is enabled, so nothing navigates before the tab hears it.
    pub ready: bool,
    pub can_back: bool,
    pub can_forward: bool,
    /// Main-frame navigations started, so a capture one overtakes gives up.
    pub navigations: u64,
    /// Held by the capture under way: a clipped capture moves the tab's visual viewport for a
    /// moment, so two in flight spoil each other.
    captures: Arc<AsyncMutex<()>>,
    pub sources: Sources,
}

pub(crate) struct Request {
    pub entry: NetworkEntry,
    pub loader: String,
    /// Whether the response finished loading, so Chromium may still hold its body.
    pub loaded: bool,
}

/// A response the tab already loaded, which `Network.getResponseBody` can read again.
pub(crate) struct Loaded {
    pub request: String,
    pub mime: Option<String>,
}

impl Tab {
    fn summary(&self, active: bool) -> TabSummary {
        TabSummary {
            id: self.id.clone(),
            url: self.url.clone(),
            title: self.title.clone(),
            loading: self.loading,
            favicon: self.favicon.clone(),
            owner: self.owner,
            active,
            can_back: self.can_back,
            can_forward: self.can_forward,
            dialog: self.dialog.clone(),
            file_chooser: self.file_chooser.clone(),
        }
    }
}

#[derive(Default)]
struct Registry {
    tabs: Vec<Tab>,
    active: Option<String>,
    /// Targets that are no tab of the user's, such as the page DevTools assets are read through.
    hidden: HashSet<String>,
    /// Browser contexts whose pages are no tab either, such as a render's throwaway one.
    hidden_contexts: HashSet<String>,
    /// Viewers of every kind per tab: a window renders while any of its tabs has one.
    watchers: HashMap<String, usize>,
    downloads: HashMap<String, Download>,
}

impl Registry {
    fn tab(&self, id: &str) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    fn tab_mut(&mut self, id: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn hides(&self, info: &Value) -> bool {
        self.hidden.contains(target_id(info))
            || info["browserContextId"]
                .as_str()
                .is_some_and(|context| self.hidden_contexts.contains(context))
    }

    fn remove(&mut self, id: &str) -> bool {
        let before = self.tabs.len();
        self.tabs.retain(|tab| tab.id != id);
        if self.active.as_deref() == Some(id) {
            self.active = self.tabs.last().map(|tab| tab.id.clone());
        }
        before != self.tabs.len()
    }
}

/// Where a browser keeps the files its pages download and the ones the user uploads to them.
#[derive(Clone)]
pub struct Files {
    pub downloads: PathBuf,
    pub uploads: PathBuf,
}

pub struct Browser {
    pub(crate) cdp: Arc<Cdp>,
    registry: Mutex<Registry>,
    events: broadcast::Sender<Arc<ServerMessage>>,
    /// Bumped whenever a tab becomes ready.
    adopted: watch::Sender<u64>,
    files: Files,
    flavor: Flavor,
    child: Mutex<Option<Child>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Browser {
    pub(crate) async fn start(
        launched: Launched,
        events: broadcast::Sender<Arc<ServerMessage>>,
        files: Files,
        flavor: Flavor,
    ) -> Result<Arc<Self>, BrowserError> {
        for directory in [&files.downloads, &files.uploads] {
            fs::create_dir_all(directory)
                .map_err(|error| BrowserError::Launch(error.to_string()))?;
        }
        let Launched { child, cdp } = launched;
        let browser = Arc::new(Self {
            cdp: Arc::clone(&cdp),
            registry: Mutex::default(),
            events,
            adopted: watch::Sender::new(0),
            files,
            flavor,
            child: Mutex::new(Some(child)),
        });
        let mut root = cdp.subscribe(BROWSER_SESSION);
        let watcher = Arc::clone(&browser);
        tokio::spawn(async move {
            while let Some(event) = root.recv().await {
                watcher.on_browser_event(&event);
            }
        });
        cdp.call(
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
        )
        .await?;
        cdp.call(
            "Browser.setDownloadBehavior",
            json!({ "behavior": "allowAndName", "downloadPath": browser.files.downloads, "eventsEnabled": true }),
            None,
        )
        .await?;
        let targets = cdp.call("Target.getTargets", json!({}), None).await?;
        for info in targets["targetInfos"].as_array().into_iter().flatten() {
            if is_page(info) && !browser.has_tab(target_id(info)) {
                browser.adopt(info, Owner::Unclaimed).await?;
            }
        }
        Ok(browser)
    }

    /// Whether this browser ships Chrome's DevTools frontend.
    pub fn devtools(&self) -> bool {
        self.flavor == Flavor::Full
    }

    pub fn is_closed(&self) -> bool {
        self.cdp.closed().is_cancelled()
    }

    pub(crate) fn kill(&self) {
        if let Some(mut child) = locked(&self.child).take() {
            let _ = child.start_kill();
        }
    }

    pub fn tabs_message(&self) -> ServerMessage {
        let registry = locked(&self.registry);
        ServerMessage::Tabs {
            tabs: registry
                .tabs
                .iter()
                .map(|tab| tab.summary(registry.active.as_deref() == Some(tab.id.as_str())))
                .collect(),
            active: registry.active.clone(),
        }
    }

    pub fn summaries(&self) -> Vec<TabSummary> {
        match self.tabs_message() {
            ServerMessage::Tabs { tabs, .. } => tabs,
            _ => Vec::new(),
        }
    }

    pub(crate) fn publish(&self, message: ServerMessage) {
        let _ = self.events.send(Arc::new(message));
    }

    fn publish_tabs(&self) {
        self.publish(self.tabs_message());
    }

    /// Every tab's URL and owner, to open again after a restart.
    pub(crate) fn reopen_list(&self) -> Vec<(String, Owner)> {
        locked(&self.registry)
            .tabs
            .iter()
            .map(|tab| (tab.url.clone(), tab.owner))
            .collect()
    }

    pub(crate) fn with_tab<R>(&self, id: &str, read: impl FnOnce(&mut Tab) -> R) -> Option<R> {
        locked(&self.registry).tab_mut(id).map(read)
    }

    pub(crate) fn has_tab(&self, id: &str) -> bool {
        locked(&self.registry).tab(id).is_some()
    }

    pub fn active(&self) -> Option<String> {
        locked(&self.registry).active.clone()
    }

    /// `requested`, when this browser has it, or the active tab.
    pub fn resolve(&self, requested: Option<&str>) -> Result<String, BrowserError> {
        let registry = locked(&self.registry);
        match requested {
            Some(id) if registry.tab(id).is_some() => Ok(id.to_owned()),
            Some(id) => Err(BrowserError::NoTab(id.to_owned())),
            None => registry.active.clone().ok_or(BrowserError::NoTabOpen),
        }
    }

    pub(crate) fn session_of(&self, id: &str) -> Result<String, BrowserError> {
        locked(&self.registry)
            .tab(id)
            .map(|tab| tab.session.clone())
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))
    }

    pub fn owner(&self, id: &str) -> Option<Owner> {
        locked(&self.registry).tab(id).map(|tab| tab.owner)
    }

    pub(crate) fn set_owner(&self, id: &str, owner: Owner) {
        let changed = self
            .with_tab(id, |tab| std::mem::replace(&mut tab.owner, owner) != owner)
            .unwrap_or(false);
        if changed {
            self.publish_tabs();
        }
    }

    /// The user takes `id` over, from the agent too.
    pub fn take_control(&self, id: &str) {
        self.set_owner(id, Owner::User);
    }

    pub fn release(&self, id: &str) {
        self.set_owner(id, Owner::Unclaimed);
    }

    /// Lets a viewer's input reach `id`: an unclaimed tab becomes the user's, and a tab the agent
    /// drives refuses it until the user takes control.
    pub fn claim_for_user(&self, id: &str) -> Result<(), BrowserError> {
        self.claim(id, Owner::User, BrowserError::AgentControls)
    }

    pub(crate) fn claim_for_agent(&self, id: &str) -> Result<(), BrowserError> {
        self.claim(id, Owner::Agent, BrowserError::UserControls)
    }

    fn claim(&self, id: &str, claimant: Owner, refusal: BrowserError) -> Result<(), BrowserError> {
        match self.owner(id) {
            None => Err(BrowserError::NoTab(id.to_owned())),
            Some(owner) if owner == claimant => Ok(()),
            Some(Owner::Unclaimed) => {
                self.set_owner(id, claimant);
                Ok(())
            }
            Some(_) => Err(refusal),
        }
    }

    fn on_browser_event(self: &Arc<Self>, event: &Value) {
        let params = &event["params"];
        match event["method"].as_str().unwrap_or_default() {
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                let id = target_id(info);
                if !is_page(info) || self.has_tab(id) || locked(&self.registry).hides(info) {
                    return;
                }
                let owner = info["openerId"]
                    .as_str()
                    .and_then(|opener| self.owner(opener))
                    .unwrap_or(Owner::Unclaimed);
                let browser = Arc::clone(self);
                let info = info.clone();
                tokio::spawn(async move {
                    if let Err(error) = browser.adopt(&info, owner).await {
                        tracing::warn!(%error, target = target_id(&info), "could not adopt a tab");
                    }
                });
            }
            "Target.targetInfoChanged" => {
                let info = &params["targetInfo"];
                let id = target_id(info);
                let url = info["url"].as_str().unwrap_or_default();
                if url.starts_with(DEVTOOLS_SCHEME) {
                    self.hide(id);
                    return;
                }
                let known = self
                    .with_tab(id, |tab| {
                        tab.url = url.to_owned();
                        tab.title = info["title"].as_str().unwrap_or_default().to_owned();
                    })
                    .is_some();
                if known {
                    self.publish_tabs();
                    let browser = Arc::clone(self);
                    let id = id.to_owned();
                    tokio::spawn(async move { browser.refresh_history(&id).await });
                }
            }
            "Target.targetDestroyed" => {
                let removed =
                    locked(&self.registry).remove(params["targetId"].as_str().unwrap_or_default());
                if removed {
                    self.publish_tabs();
                }
            }
            "Browser.downloadWillBegin" => {
                let download = Download {
                    guid: params["guid"].as_str().unwrap_or_default().to_owned(),
                    url: params["url"].as_str().unwrap_or_default().to_owned(),
                    name: params["suggestedFilename"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    state: DownloadState::InProgress,
                    bytes: None,
                };
                locked(&self.registry)
                    .downloads
                    .insert(download.guid.clone(), download.clone());
                self.publish(ServerMessage::Download { download });
            }
            "Browser.downloadProgress" => {
                let state = match params["state"].as_str() {
                    Some("completed") => DownloadState::Completed,
                    Some("canceled") => DownloadState::Canceled,
                    _ => return,
                };
                let guid = params["guid"].as_str().unwrap_or_default();
                let download = locked(&self.registry)
                    .downloads
                    .get_mut(guid)
                    .map(|download| {
                        download.state = state;
                        download.bytes = params["receivedBytes"].as_u64();
                        download.clone()
                    });
                if let Some(download) = download {
                    self.publish(ServerMessage::Download { download });
                }
            }
            _ => {}
        }
    }

    /// The file a finished download wrote, named by its guid.
    pub fn download(&self, guid: &str) -> Option<(Download, PathBuf)> {
        let download = locked(&self.registry).downloads.get(guid).cloned()?;
        (download.state == DownloadState::Completed)
            .then(|| (download, self.files.downloads.join(guid)))
    }

    fn hide(&self, id: &str) {
        let removed = {
            let mut registry = locked(&self.registry);
            registry.hidden.insert(id.to_owned());
            registry.remove(id)
        };
        if removed {
            self.publish_tabs();
        }
    }

    /// Keeps the pages of browser context `id` out of the tab list, from before the first opens.
    pub(crate) fn hide_context(&self, id: &str) {
        locked(&self.registry).hidden_contexts.insert(id.to_owned());
    }

    pub(crate) fn show_context(&self, id: &str) {
        locked(&self.registry).hidden_contexts.remove(id);
    }

    async fn adopt(self: &Arc<Self>, info: &Value, owner: Owner) -> Result<(), BrowserError> {
        let id = target_id(info).to_owned();
        let attached = self
            .cdp
            .call(
                "Target.attachToTarget",
                json!({ "targetId": id, "flatten": true }),
                None,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut events = self.cdp.subscribe(&session);
        {
            let mut registry = locked(&self.registry);
            if registry.hides(info) || registry.tab(&id).is_some() {
                drop(registry);
                self.cdp.unsubscribe(&session);
                self.cdp.notify(
                    "Target.detachFromTarget",
                    json!({ "sessionId": session }),
                    None,
                );
                return Ok(());
            }
            registry.tabs.push(Tab {
                id: id.clone(),
                session: session.clone(),
                url: info["url"].as_str().unwrap_or_default().to_owned(),
                title: info["title"].as_str().unwrap_or_default().to_owned(),
                loading: false,
                favicon: None,
                owner,
                console: VecDeque::new(),
                network: VecDeque::new(),
                loader: String::new(),
                refs: Refs::default(),
                dialog: None,
                file_chooser: None,
                ready: false,
                can_back: false,
                can_forward: false,
                navigations: 0,
                captures: Arc::default(),
                sources: Sources::default(),
            });
            registry.active.get_or_insert_with(|| id.clone());
        }
        let watcher = Arc::clone(self);
        let tab = id.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                watcher.on_tab_event(&tab, &event);
            }
        });
        let session = Some(session.as_str());
        for method in TAB_DOMAINS {
            self.cdp.call(method, json!({}), session).await?;
        }
        for (method, params) in [
            ("Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
            (
                "Page.setInterceptFileChooserDialog",
                json!({ "enabled": true }),
            ),
            (
                "Runtime.addBinding",
                json!({ "name": SELECTION_BINDING, "executionContextName": PAGE_WORLD }),
            ),
            (
                "Runtime.addBinding",
                json!({ "name": PICKER_BINDING, "executionContextName": PAGE_WORLD }),
            ),
            (
                "Runtime.addBinding",
                json!({ "name": TITLE_BINDING, "executionContextName": PAGE_WORLD }),
            ),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": PAGE_SCRIPT, "worldName": PAGE_WORLD, "runImmediately": true }),
            ),
        ] {
            self.cdp.call(method, params, session).await?;
        }
        let url = info["url"].as_str().unwrap_or_default();
        if let Some(on) = self
            .with_tab(&id, |tab| tab.sources.stacks_at(url))
            .flatten()
        {
            self.record_stacks(&id, on).await;
        }
        let _ = self
            .cdp
            .call("Runtime.runIfWaitingForDebugger", json!({}), session)
            .await;
        self.with_tab(&id, |tab| tab.ready = true);
        self.adopted.send_modify(|generation| *generation += 1);
        self.publish_tabs();
        Ok(())
    }

    fn on_tab_event(self: &Arc<Self>, id: &str, event: &Value) {
        let params = &event["params"];
        let method = event["method"].as_str().unwrap_or_default();
        let mut tabs_changed = false;
        let mut fetch_favicon = None;
        let mut message = None;
        let mut stacks = None;
        {
            let mut registry = locked(&self.registry);
            let Some(tab) = registry.tab_mut(id) else {
                return;
            };
            tab.sources.on_event(method, params);
            match method {
                "Page.frameStartedLoading" | "Page.frameStoppedLoading"
                    if params["frameId"].as_str() == Some(id) =>
                {
                    tab.loading = method == "Page.frameStartedLoading";
                    tab.navigations += u64::from(tab.loading);
                    fetch_favicon = (!tab.loading).then_some(tab.navigations);
                    tabs_changed = true;
                }
                "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                    tab.refs = Refs::default();
                    tab.favicon = None;
                    tab.loader = params["frame"]["loaderId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                }
                "Runtime.consoleAPICalled" => {
                    let text: Vec<String> = params["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(remote_object_text)
                        .collect();
                    message = Some(console(
                        tab,
                        params["type"].as_str().unwrap_or("log"),
                        text.join(" "),
                        None,
                        params["timestamp"].as_f64(),
                    ));
                }
                "Runtime.exceptionThrown" => {
                    let details = &params["exceptionDetails"];
                    let text = details["exception"]["description"]
                        .as_str()
                        .or(details["text"].as_str())
                        .unwrap_or("exception");
                    message = Some(console(
                        tab,
                        "error",
                        text.to_owned(),
                        details["url"].as_str().map(str::to_owned),
                        params["timestamp"].as_f64(),
                    ));
                }
                "Log.entryAdded" => {
                    let entry = &params["entry"];
                    message = Some(console(
                        tab,
                        entry["level"].as_str().unwrap_or("info"),
                        entry["text"].as_str().unwrap_or_default().to_owned(),
                        entry["url"].as_str().map(str::to_owned),
                        entry["timestamp"].as_f64(),
                    ));
                }
                "Network.requestWillBeSent" => {
                    stacks = tab
                        .sources
                        .stacks_for(params, id)
                        .map(|on| (tab.session.clone(), on));
                    if tab.network.len() == RING {
                        tab.network.pop_front();
                    }
                    tab.network.push_back(Request {
                        entry: NetworkEntry {
                            id: params["requestId"].as_str().unwrap_or_default().to_owned(),
                            method: params["request"]["method"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned(),
                            url: params["request"]["url"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned(),
                            resource: params["type"].as_str().map(str::to_owned),
                            status: None,
                            mime: None,
                            failed: None,
                        },
                        loader: params["loaderId"].as_str().unwrap_or_default().to_owned(),
                        loaded: false,
                    });
                }
                "Network.loadingFinished" => {
                    if let Some(request) = request_mut(tab, params) {
                        request.loaded = true;
                    }
                }
                "Network.responseReceived" => {
                    if let Some(request) = request_mut(tab, params) {
                        request.entry.status = params["response"]["status"]
                            .as_u64()
                            .and_then(|status| u16::try_from(status).ok());
                        request.entry.mime =
                            params["response"]["mimeType"].as_str().map(str::to_owned);
                    }
                }
                "Network.loadingFailed" => {
                    if let Some(request) = request_mut(tab, params) {
                        request.entry.failed = params["errorText"].as_str().map(str::to_owned);
                    }
                }
                "Page.javascriptDialogOpening" => {
                    tab.dialog = Some(Dialog {
                        kind: params["type"].as_str().unwrap_or_default().to_owned(),
                        message: params["message"].as_str().unwrap_or_default().to_owned(),
                        default_prompt: params["defaultPrompt"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    });
                    tabs_changed = true;
                }
                "Page.javascriptDialogClosed" => {
                    tab.dialog = None;
                    tabs_changed = true;
                }
                "Page.fileChooserOpened" => {
                    tab.file_chooser = Some(FileChooser {
                        mode: params["mode"].as_str().unwrap_or_default().to_owned(),
                        backend_node_id: params["backendNodeId"].as_i64().unwrap_or_default(),
                    });
                    tabs_changed = true;
                }
                "Runtime.bindingCalled" if params["name"] == PICKER_BINDING => {
                    message = params["payload"]
                        .as_str()
                        .and_then(|payload| serde_json::from_str::<Picker>(payload).ok())
                        .map(|picker| ServerMessage::Picker {
                            tab: id.to_owned(),
                            picker,
                        });
                }
                "Runtime.bindingCalled" if params["name"] == TITLE_BINDING => {
                    let title = params["payload"].as_str().unwrap_or_default();
                    tabs_changed = tab.title != title;
                    tab.title = title.to_owned();
                }
                "Runtime.bindingCalled" if params["name"] == SELECTION_BINDING => {
                    message = Some(ServerMessage::Selection {
                        tab: id.to_owned(),
                        text: params["payload"].as_str().unwrap_or_default().to_owned(),
                    });
                }
                _ => {}
            }
        }
        if tabs_changed {
            self.publish_tabs();
        }
        if let Some(message) = message {
            self.publish(message);
        }
        if let Some(navigation) = fetch_favicon {
            let browser = Arc::clone(self);
            let id = id.to_owned();
            tokio::spawn(async move { browser.fetch_favicon(&id, navigation).await });
        }
        // Sent at once rather than awaited, so it reaches the page before its scripts run.
        if let Some((session, on)) = stacks {
            self.cdp
                .notify(RECORD_STACKS, json!({ "enable": on }), Some(&session));
            if on {
                let browser = Arc::clone(self);
                let id = id.to_owned();
                tokio::spawn(async move {
                    if let Err(error) = browser.capture_sources(&id).await {
                        tracing::debug!(%error, tab = id, "could not track the tab's sources");
                    }
                });
            }
        }
    }

    async fn refresh_history(&self, id: &str) {
        let Ok(session) = self.session_of(id) else {
            return;
        };
        let Ok(history) = self
            .cdp
            .call("Page.getNavigationHistory", json!({}), Some(&session))
            .await
        else {
            return;
        };
        let index = history["currentIndex"].as_u64().unwrap_or_default();
        let count = history["entries"].as_array().map_or(0, Vec::len) as u64;
        let changed = self
            .with_tab(id, |tab| {
                let (back, forward) = (index > 0, index + 1 < count);
                let changed = (tab.can_back, tab.can_forward) != (back, forward);
                (tab.can_back, tab.can_forward) = (back, forward);
                changed
            })
            .unwrap_or(false);
        if changed {
            self.publish_tabs();
        }
    }

    /// Sets the icon of `navigation`, unless the tab navigated again while the page fetched it.
    /// It leaves the title to the page script, since a title read here is stale once the fetch
    /// returns.
    async fn fetch_favicon(&self, id: &str, navigation: u64) {
        let Ok(session) = self.session_of(id) else {
            return;
        };
        let value = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": FAVICON_SCRIPT, "awaitPromise": true, "returnByValue": true }),
                Some(&session),
            )
            .await
            .map(|reply| reply["result"]["value"].clone())
            .unwrap_or_default();
        let icon = value
            .as_str()
            .filter(|icon| icon.starts_with("data:image/"))
            .map(str::to_owned);
        let changed = self
            .with_tab(id, |tab| {
                let updates = tab.navigations == navigation && tab.favicon != icon;
                if updates {
                    tab.favicon = icon;
                }
                updates
            })
            .unwrap_or(false);
        if changed {
            self.publish_tabs();
        }
    }

    /// Opens `url` in a new window of its own, owned by `owner`, and makes it the active tab.
    pub async fn open(self: &Arc<Self>, url: &str, owner: Owner) -> Result<String, BrowserError> {
        let mut adopted = self.adopted.subscribe();
        let created = self
            .cdp
            .call(
                "Target.createTarget",
                json!({ "url": BLANK, "newWindow": true }),
                None,
            )
            .await?;
        let id = target_id(&created).to_owned();
        let ready = async {
            while !self.with_tab(&id, |tab| tab.ready).unwrap_or(false) {
                if adopted.changed().await.is_err() {
                    break;
                }
            }
        };
        time::timeout(READY_WAIT, ready)
            .await
            .map_err(|_| BrowserError::Launch(format!("tab {id} never became ready")))?;
        self.set_owner(&id, owner);
        locked(&self.registry).active = Some(id.clone());
        self.publish_tabs();
        self.sync_window(&id).await;
        if url != BLANK {
            self.navigate(&id, url).await?;
        }
        Ok(id)
    }

    pub async fn navigate(&self, id: &str, url: &str) -> Result<(), BrowserError> {
        let session = self.session_of(id)?;
        let url = normalize_url(url);
        if let Some(on) = self
            .with_tab(id, |tab| tab.sources.stacks_at(&url))
            .flatten()
        {
            self.record_stacks(id, on).await;
        }
        let reply = self
            .cdp
            .call("Page.navigate", json!({ "url": url }), Some(&session))
            .await?;
        match reply["errorText"].as_str() {
            Some(error) if !error.is_empty() => Err(BrowserError::Refused(format!(
                "could not open {url}: {error}"
            ))),
            _ => Ok(()),
        }
    }

    pub async fn history_step(&self, id: &str, forward: bool) -> Result<(), BrowserError> {
        let session = self.session_of(id)?;
        let history = self
            .cdp
            .call("Page.getNavigationHistory", json!({}), Some(&session))
            .await?;
        let current = history["currentIndex"].as_u64().unwrap_or_default();
        let target = match forward {
            true => current.checked_add(1),
            false => current.checked_sub(1),
        };
        let Some(entry) = target.and_then(|index| history["entries"].get(index as usize)) else {
            return Ok(());
        };
        self.cdp
            .call(
                "Page.navigateToHistoryEntry",
                json!({ "entryId": entry["id"] }),
                Some(&session),
            )
            .await?;
        Ok(())
    }

    pub async fn page_call(&self, id: &str, method: &str) -> Result<(), BrowserError> {
        let session = self.session_of(id)?;
        self.cdp.call(method, json!({}), Some(&session)).await?;
        Ok(())
    }

    pub async fn close_tab(&self, id: &str) -> Result<(), BrowserError> {
        self.cdp
            .call("Target.closeTarget", json!({ "targetId": id }), None)
            .await?;
        Ok(())
    }

    pub fn set_active(&self, id: &str) {
        let changed = {
            let mut registry = locked(&self.registry);
            registry.tab(id).is_some()
                && registry.active.replace(id.to_owned()).as_deref() != Some(id)
        };
        if changed {
            self.publish_tabs();
        }
    }

    pub async fn answer_dialog(
        &self,
        id: &str,
        accept: bool,
        text: &str,
    ) -> Result<(), BrowserError> {
        let session = self.session_of(id)?;
        self.cdp
            .call(
                "Page.handleJavaScriptDialog",
                json!({ "accept": accept, "promptText": text }),
                Some(&session),
            )
            .await?;
        if self
            .with_tab(id, |tab| tab.dialog.take().is_some())
            .unwrap_or(false)
        {
            self.publish_tabs();
        }
        Ok(())
    }

    /// Answers the tab's file chooser with `files`, which land in the uploads directory first.
    pub async fn choose_files(&self, id: &str, files: &[UploadFile]) -> Result<(), BrowserError> {
        let chooser = self
            .with_tab(id, |tab| tab.file_chooser.take())
            .flatten()
            .ok_or_else(|| BrowserError::Refused("no file chooser is open".to_owned()))?;
        let directory = self.files.uploads.join(now_millis().to_string());
        fs::create_dir_all(&directory).map_err(|error| BrowserError::Refused(error.to_string()))?;
        let mut paths = Vec::with_capacity(files.len());
        for file in files {
            let bytes = STANDARD
                .decode(&file.data)
                .map_err(|error| BrowserError::Refused(error.to_string()))?;
            let path = directory.join(upload_name(&file.name));
            fs::write(&path, bytes).map_err(|error| BrowserError::Refused(error.to_string()))?;
            paths.push(path);
        }
        let session = self.session_of(id)?;
        let chosen = self
            .cdp
            .call(
                "DOM.setFileInputFiles",
                json!({ "files": paths, "backendNodeId": chooser.backend_node_id }),
                Some(&session),
            )
            .await;
        self.publish_tabs();
        chosen.map(|_| ()).map_err(BrowserError::from)
    }

    /// Chooses option `index` of the `<select>` a [`Picker`] showed.
    pub async fn pick(&self, id: &str, index: i64) -> Result<(), BrowserError> {
        let session = self.session_of(id)?;
        let document = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": "document" }),
                Some(&session),
            )
            .await?;
        self.cdp
            .call(
                "Runtime.callFunctionOn",
                json!({ "objectId": document["result"]["objectId"], "functionDeclaration": PICK_SCRIPT, "arguments": [{ "value": index }], "userGesture": true }),
                Some(&session),
            )
            .await?;
        Ok(())
    }

    /// Races `call` against a JavaScript dialog opening on `id`: input that opens `alert()` blocks
    /// until the dialog closes, so waiting for its reply alone would hang.
    pub(crate) async fn settle<T>(
        &self,
        id: &str,
        call: impl Future<Output = Result<T, CdpError>>,
    ) -> Result<Settled<T>, BrowserError> {
        tokio::select! {
            reply = call => Ok(Settled::Done(reply?)),
            dialog = self.dialog_opens(id) => Ok(Settled::Dialog(dialog)),
        }
    }

    /// Runs `work` on tab `id` unless a JavaScript dialog is open there or opens meanwhile, which
    /// holds every call the page's main thread answers until the dialog closes. `None` then, and
    /// nothing of `work` ran when the dialog was already open.
    pub(crate) async fn unless_dialog<T>(
        &self,
        id: &str,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.dialog_opens(id) => None,
            done = work => Some(done),
        }
    }

    pub(crate) fn dialog_open(&self, id: &str) -> bool {
        self.with_tab(id, |tab| tab.dialog.is_some())
            .unwrap_or(false)
    }

    async fn dialog_opens(&self, id: &str) -> Dialog {
        let mut tabs = self.events.subscribe();
        loop {
            if let Some(dialog) = self.with_tab(id, |tab| tab.dialog.clone()).flatten() {
                return dialog;
            }
            if let Err(broadcast::error::RecvError::Closed) = tabs.recv().await {
                std::future::pending::<()>().await;
            }
        }
    }

    /// `Page.captureScreenshot` on `session` of tab `id`, after the tab's capture under way. It
    /// gives up when the tab starts navigating, and `deadline` after its turn came at the latest.
    pub(crate) async fn capture(
        &self,
        id: &str,
        session: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, BrowserError> {
        let navigations = |browser: &Self| browser.with_tab(id, |tab| tab.navigations);
        let (started, queue) = self
            .with_tab(id, |tab| (tab.navigations, Arc::clone(&tab.captures)))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        let mut tabs = self.events.subscribe();
        let navigated = async {
            while navigations(self) == Some(started) {
                if let Err(broadcast::error::RecvError::Closed) = tabs.recv().await {
                    std::future::pending::<()>().await;
                }
            }
        };
        let shot = async {
            let _turn = queue.lock().await;
            self.cdp
                .call_within(CAPTURE, params, Some(session), deadline)
                .await
        };
        tokio::select! {
            shot = shot => Ok(shot?),
            () = navigated => Err(BrowserError::Navigated),
        }
    }

    /// The newest response to `url` that tab `id` loaded with status 200.
    pub(crate) fn loaded(&self, id: &str, url: &str) -> Option<Loaded> {
        self.with_tab(id, |tab| {
            tab.network
                .iter()
                .rev()
                .find(|request| request.entry.url == url)
                .filter(|request| request.loaded && request.entry.status == Some(HTTP_OK))
                .map(|request| Loaded {
                    request: request.entry.id.clone(),
                    mime: request.entry.mime.clone(),
                })
        })
        .flatten()
    }

    /// Returns once tab `id` is not loading, or is gone.
    pub(crate) async fn stopped_loading(&self, id: &str) {
        let mut tabs = self.events.subscribe();
        while self.with_tab(id, |tab| tab.loading).unwrap_or(false) {
            if let Err(broadcast::error::RecvError::Closed) = tabs.recv().await {
                return;
            }
        }
    }

    /// A viewer's own session on tab `id`: the window renders while it lasts, and the tab comes to
    /// the front of its window.
    pub async fn attach(self: &Arc<Self>, id: &str) -> Result<ViewerSession, BrowserError> {
        if !self.has_tab(id) {
            return Err(BrowserError::NoTab(id.to_owned()));
        }
        let attached = self
            .cdp
            .call(
                "Target.attachToTarget",
                json!({ "targetId": id, "flatten": true }),
                None,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let viewer = ViewerSession {
            events: self.cdp.subscribe(&session),
            browser: Arc::clone(self),
            tab: id.to_owned(),
            session,
        };
        *locked(&self.registry)
            .watchers
            .entry(id.to_owned())
            .or_default() += 1;
        self.sync_window(id).await;
        viewer.call("Page.bringToFront", json!({})).await?;
        self.set_active(id);
        Ok(viewer)
    }

    /// Every tab has a window of its own, `normal` while a viewer of any kind watches one of its
    /// tabs and `minimized` otherwise: a visible headless window renders at full rate whether
    /// anyone looks or not, and a minimized one sends no screencast frames. Popups share their
    /// opener's window.
    pub(crate) async fn sync_window(&self, id: &str) {
        let watched: Vec<String> = locked(&self.registry)
            .watchers
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(tab, _)| tab.clone())
            .collect();
        let Some(window) = self.window_of(id).await else {
            return;
        };
        let mut visible = watched.iter().any(|tab| tab == id);
        for other in watched.iter().filter(|tab| *tab != id) {
            if visible {
                break;
            }
            visible = self.window_of(other).await == Some(window);
        }
        let state = match visible {
            true => WINDOW_NORMAL,
            false => WINDOW_MINIMIZED,
        };
        let _ = self
            .cdp
            .call(
                "Browser.setWindowBounds",
                json!({ "windowId": window, "bounds": { "windowState": state } }),
                None,
            )
            .await;
    }

    async fn window_of(&self, id: &str) -> Option<i64> {
        self.cdp
            .call(
                "Browser.getWindowForTarget",
                json!({ "targetId": id }),
                None,
            )
            .await
            .ok()?["windowId"]
            .as_i64()
    }
}

pub(crate) enum Settled<T> {
    Done(T),
    Dialog(Dialog),
}

/// A viewer's own flattened CDP session on one tab. Dropping it detaches the session and stops
/// counting the viewer as watching.
pub struct ViewerSession {
    browser: Arc<Browser>,
    tab: String,
    session: String,
    /// Every event Chromium sends on this session.
    pub events: mpsc::UnboundedReceiver<Event>,
}

impl ViewerSession {
    pub fn tab(&self) -> &str {
        &self.tab
    }

    pub fn browser(&self) -> &Arc<Browser> {
        &self.browser
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.browser
            .cdp
            .call(method, params, Some(&self.session))
            .await
    }

    /// The CDP session's own id.
    pub(crate) fn id(&self) -> &str {
        &self.session
    }

    /// Sends without waiting for the reply, for input and frame acks.
    pub fn notify(&self, method: &str, params: Value) {
        self.browser.cdp.notify(method, params, Some(&self.session));
    }

    /// A screenshot of the tab with `Page.captureScreenshot` `params`, as [`Browser::capture`]
    /// takes it within [`CAPTURE_DEADLINE`]. It owns what it needs, so a viewer keeps serving
    /// while it runs.
    pub fn capture(
        &self,
        params: Value,
    ) -> impl Future<Output = Result<Value, BrowserError>> + Send + 'static {
        let browser = Arc::clone(&self.browser);
        let (tab, session) = (self.tab.clone(), self.session.clone());
        async move {
            browser
                .capture(&tab, &session, params, CAPTURE_DEADLINE)
                .await
        }
    }
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        let browser = &self.browser;
        if let Some(count) = locked(&browser.registry).watchers.get_mut(&self.tab) {
            *count = count.saturating_sub(1);
        }
        browser.cdp.unsubscribe(&self.session);
        browser.cdp.notify(
            "Target.detachFromTarget",
            json!({ "sessionId": self.session }),
            None,
        );
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let browser = Arc::clone(browser);
            let tab = self.tab.clone();
            runtime.spawn(async move { browser.sync_window(&tab).await });
        }
    }
}

fn console(
    tab: &mut Tab,
    level: &str,
    text: String,
    url: Option<String>,
    ts: Option<f64>,
) -> ServerMessage {
    let entry = ConsoleEntry {
        level: level.to_owned(),
        text,
        url,
        ts: ts.unwrap_or_else(|| now_millis() as f64),
    };
    if tab.console.len() == RING {
        tab.console.pop_front();
    }
    tab.console.push_back(entry.clone());
    ServerMessage::Console {
        tab: tab.id.clone(),
        entry,
    }
}

fn request_mut<'a>(tab: &'a mut Tab, params: &Value) -> Option<&'a mut Request> {
    let id = params["requestId"].as_str()?;
    tab.network
        .iter_mut()
        .rev()
        .find(|request| request.entry.id == id)
}

fn is_page(info: &Value) -> bool {
    info["type"] == PAGE_TYPE
        && !info["url"]
            .as_str()
            .is_some_and(|url| url.starts_with(DEVTOOLS_SCHEME))
}

fn target_id(info: &Value) -> &str {
    info["targetId"].as_str().unwrap_or_default()
}

fn remote_object_text(object: &Value) -> String {
    match object.get("value") {
        Some(Value::String(text)) => text.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => object["description"]
            .as_str()
            .or(object["type"].as_str())
            .unwrap_or_default()
            .to_owned(),
    }
}

/// A URL as typed in an address bar: `localhost:5173` and `example.com` become `http://` URLs.
pub fn normalize_url(url: &str) -> String {
    let url = url.trim();
    let has_scheme = url.contains("://")
        || ["about:", "data:", "file:", "javascript:"]
            .iter()
            .any(|scheme| url.starts_with(scheme));
    match has_scheme {
        true => url.to_owned(),
        false => format!("http://{url}"),
    }
}

fn upload_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            c => c,
        })
        .take(MAX_UPLOAD_NAME)
        .collect();
    match cleaned.trim_start_matches('.') {
        "" => "upload".to_owned(),
        _ => cleaned,
    }
}

pub(crate) fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("localhost:5173", "http://localhost:5173" ; "host_and_port")]
    #[test_case("example.com/a", "http://example.com/a" ; "bare_domain")]
    #[test_case(" https://example.com ", "https://example.com" ; "full_url_trimmed")]
    #[test_case("about:blank", "about:blank" ; "about")]
    fn typed_urls_become_urls(typed: &str, expected: &str) {
        assert_eq!(normalize_url(typed), expected);
    }

    #[test_case("../../etc/passwd", ".._.._etc_passwd" ; "traversal")]
    #[test_case("..", "upload" ; "dots_only")]
    #[test_case("notes.txt", "notes.txt" ; "plain")]
    fn upload_names_stay_in_their_directory(name: &str, expected: &str) {
        assert_eq!(upload_name(name), expected);
    }
}
