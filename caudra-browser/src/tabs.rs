//! The tabs of one running Chromium: what each shows, which project it belongs to, whether it is
//! incognito, who controls it, its console and network rings, what its policies blocked, and which windows render. A viewer of any kind attaches to a tab through
//! [`Browser::attach`], and its input passes [`Browser::claim_for_user`] first.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::future::Future;
use std::io;
use std::iter;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::process::Child;
use tokio::sync::mpsc::WeakUnboundedSender;
use tokio::sync::{
    Mutex as AsyncMutex, OnceCell, RwLock as AsyncRwLock, broadcast, mpsc, oneshot, watch,
};
use tokio::time::{self, Instant};
use url::Url;

use crate::BrowserError;
use crate::approval::{APPROVAL_ASKED, Approval, Decision, MAX_ENDED_APPROVALS, NOT_ASKING};
use crate::busy::{Pause, RESUME_SCRIPT};
use crate::capture::{CaptureKind, Captures, DEFAULT_QUOTA, Spool, Subject};
use crate::cdp::{BROWSER_SESSION, Cdp, CdpError, Event, Reply};
use crate::child::{self, ATTACHED, AUTO_ATTACH, ChildKind, DETACH, DETACHED, RESUME};
use crate::codrive::{self, CoDrive, MAX_REASON_CHARS, RunControl, RunEvent, RunStep, Waiting};
use crate::discover::Flavor;
use crate::emulation::{Calls, Emulation};
use crate::filters::{
    COSMETIC_BINDING, COSMETIC_SCRIPT, COSMETIC_WORLD, FilterEngine, cosmetic_answer,
};
use crate::frames::Frames;
use crate::hold::{
    self, HANDOFF_NEEDS_SESSION, HandBack, Held, Hold, NOT_WAITER, PageMark, Resolution,
    USED_MEANWHILE,
};
use crate::launch::Launched;
use crate::memory;
use crate::names::{self, TabNames};
use crate::network::{self, Loaded, Mark, NetworkLog, Seen};
use crate::origin::sources::{MAX_SCRIPTS_CACHE, RECORD_STACKS, Sources};
use crate::perform::{ACTION_STILL_RUNNING, FENCE_WAIT};
use crate::policy::{
    self, BLOCKED_BY_CLIENT, NO_SOCKETS, PATTERN, Paused, REQUEST_STAGE, RequestPolicy, Verdict,
};
use crate::profile::ProfileLock;
use crate::routes::{
    self, Answer, CONTINUE_REQUEST, FAIL_REQUEST, Removal, Route, RouteSummary, Routes,
};
use crate::shown;
use crate::wire::{
    BlockedRequest, ConsoleEntry, Dialog, Download, DownloadState, FileChooser, Owner, Picker,
    ServerMessage, TabSummary, UploadFile,
};

/// Console entries kept per tab.
const RING: usize = 500;
const READY_WAIT: Duration = Duration::from_secs(10);
const CLOSE_WAIT: Duration = Duration::from_secs(5);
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
const INTERCEPT_FILE_CHOOSER: &str = "Page.setInterceptFileChooserDialog";
const FILE_CHOOSER_OPENED: &str = "Page.fileChooserOpened";
const WINDOW_MINIMIZED: &str = "minimized";
const CAPTURE: &str = "Page.captureScreenshot";
/// How long the tab list waits after a blocked request before it tells of the new count, so a
/// page that loads many blocked requests tells once.
const BLOCKED_TELL_AFTER: Duration = Duration::from_millis(250);
/// How many blocked requests a tab keeps to show, the latest.
const MAX_BLOCKED_KEPT: usize = 100;
const MAX_BLOCKED_URL_CHARS: usize = 2048;
/// How long a page or frame that left is still held to its policy. Chromium drops what it was
/// asking for after 30 seconds.
const LEFT_KEPT: Duration = Duration::from_secs(60);
/// How long a capture may take. Chromium never answers one that a main-frame navigation overtakes,
/// and a navigation that started just before it can hide that from the tab's events.
pub const CAPTURE_DEADLINE: Duration = Duration::from_secs(3);
const NETWORK_ENABLE: &str = "Network.enable";
const NETWORK_EVENTS: &str = "Network.";
const NETWORK_SENT: &str = "Network.requestWillBeSent";
const REQUEST_PAUSED: &str = "Fetch.requestPaused";
/// Sends a page's requests past its service worker, which would send them where none pauses.
/// Chromium ignores it in a session without [`NETWORK_ENABLE`].
const BYPASS_SERVICE_WORKER: &str = "Network.setBypassServiceWorker";
/// The mark a tab's watcher reads once it read every event Chromium sent before a hand-back.
const HANDED_BACK: &str = "Caudra.handedBack";
const TAB_DOMAINS: &[&str] = &["Page.enable", "Runtime.enable", "Log.enable", "DOM.enable"];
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
const NO_CONTEXT: &str = "Chromium made a browser context without naming it";
const NO_DEFAULT_CONTEXT: &str = "Chromium did not name the profile's own browser context";
const ALLOW_AND_NAME: &str = "allowAndName";
/// Ended holds a tab keeps until their waiters hear how they ended.
const MAX_ENDED_HOLDS: usize = 4;
const HOLD_PREFIX: &str = "hld_";
const AGENT_CONTROLS: &str = "the agent controls this tab; take it over first";
const PICK_SCRIPT: &str = "function(index) { const select = document.activeElement; if (!(select instanceof HTMLSelectElement)) return false; select.selectedIndex = index; select.dispatchEvent(new Event('input', { bubbles: true })); select.dispatchEvent(new Event('change', { bubbles: true })); return true; }";

/// The browser context a tab's cookies and storage live in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum TabContext {
    /// The profile's own, kept on disk.
    #[default]
    Default,
    /// A throwaway context of the tab's own and its popups', disposed with the last of them.
    Incognito(String),
}

/// What a browser context other than the profile's own is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextUse {
    /// Its pages are no tab, such as a render's.
    Hidden,
    /// Its pages are tabs. `pages` counts them from creation to destruction, adopted yet or not,
    /// so a popup still attaching keeps the context alive.
    Incognito { pages: usize },
}

/// Orders activations across every browser, so a project with tabs in several knows its newest.
static ACTIVATIONS: AtomicU64 = AtomicU64::new(0);
/// Numbers holds across every browser, so no two holds of this process share an id.
static HOLDS: AtomicU64 = AtomicU64::new(0);
/// Numbers dialogs across every browser, so an answer names the one it meant.
static DIALOGS: AtomicU64 = AtomicU64::new(0);

/// A tab the user took over: the fence of the agent's action on it, and the document it showed.
pub struct Taken {
    pub fence: Arc<AsyncMutex<()>>,
    pub(crate) tab: String,
    pub(crate) document: String,
}

/// Who a page belongs to, until the registry adopts it as a tab.
struct Claim {
    project: String,
    owner: Owner,
    /// The name `open` reserved for it, `None` for a popup, which gets three random words.
    name: Option<String>,
    policy: Option<Arc<dyn RequestPolicy>>,
}

/// A download, and the tab's project and context it started in.
struct Started {
    download: Download,
    project: String,
    context: TabContext,
    /// Whether the agent may see it: the user did not control its tab when it started.
    agents: bool,
    /// Its link in the project's folder of downloads, once it finished.
    shown: Option<PathBuf>,
}

/// What a tab [`Browser::open`] creates is called.
pub enum Naming<'a> {
    /// Three random words, as the user's tabs get.
    Words,
    /// The agent's name for it, else what its page is called.
    Agent(Option<&'a str>),
    /// The name it had before the browser started again, which stays reserved.
    Kept(String),
}

/// A tab to open again after a restart.
pub(crate) struct Reopen {
    pub url: String,
    pub owner: Owner,
    pub project: String,
    pub name: String,
    pub policy: Option<Arc<dyn RequestPolicy>>,
}

pub(crate) struct Tab {
    /// The name every surface knows the tab by, such as `tab_github-pulls`.
    pub id: String,
    /// Chromium's id of the page, which its main frame shares. Only CDP calls name it.
    pub target: String,
    /// The registry's own session, which keeps the tab's state.
    pub session: String,
    /// The project whose viewers and agent see the tab.
    pub project: String,
    pub context: TabContext,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub favicon: Option<String>,
    pub owner: Owner,
    pub console: VecDeque<ConsoleEntry>,
    pub(crate) network: NetworkLog,
    /// The main document's loader, which a takeover remembers to tell whether the page changed.
    pub loader: String,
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
    /// The tab's debugger, which runs from adoption so that a page stuck in script can still be
    /// paused: `Debugger.enable` waits for the main thread, `Debugger.pause` does not. Its
    /// breakpoints stay off, so no `debugger` statement stops the page.
    pub(crate) pause: Pause,
    /// The frames of the page below its main one, which a download names.
    frames: HashSet<String>,
    pub(crate) codrive: CoDrive,
    /// What the agent that last used it may load in it, besides what the profile's filters block.
    policy: Option<Arc<dyn RequestPolicy>>,
    /// Requests its policies blocked since the main frame last navigated.
    blocked: Blocked,
    /// The document its main frame asked for and does not show yet.
    arriving: Option<Arriving>,
    /// Why a policy stopped the navigation [`Browser::navigate`] has under way.
    stopped: Option<String>,
    enforced: Enforced,
    /// The agent's routes of its requests, which stay through the user's takeover.
    routes: Routes,
    /// The requests a delay route holds back, by their `Fetch` request id. Whoever removes one
    /// lets its request go on; removing it wakes its timer.
    delays: HashMap<String, Delayed>,
    /// The session whose agent last claimed or drove the tab, which waits for it once the user
    /// takes it over.
    last_agent_session: Option<String>,
    /// The user's holds of the tab, newest last: the one its waiter waits for, and the ended ones
    /// whose waiters have not heard how yet.
    holds: Vec<Hold>,
    /// The agent's approvals of ops on the tab, newest last: the open one, and the ended ones
    /// whose waiters have not heard how yet.
    approvals: Vec<Approval>,
    /// The user's takeovers of the tab, so an agent's call that one overtook drops its answer.
    takeovers: u64,
    /// Held by the agent's action under way, so the user's input taking the tab over reaches the
    /// page only after it.
    fence: Arc<AsyncMutex<()>>,
    /// Held while the tab's interception changes, so Chromium hears the changes in the order the
    /// registry made them.
    interception_order: Arc<AsyncMutex<()>>,
    /// What the agent emulates on the tab, which lasts only while the agent controls it.
    pub(crate) emulation: Emulation,
    /// The dedicated workers and frames of other sites its page runs, by the session Chromium
    /// attached each to.
    pub(crate) children: HashMap<String, TabChild>,
    /// The frames of other origins that observations of its page read.
    pub(crate) read_frames: Frames,
    /// Whether the network log takes what the page sends as the user's: from the user's
    /// takeover until the tab's watcher reads every event Chromium sent before the hand-back.
    network_held: bool,
    /// The user's hand-backs of the tab, so only the newest one's [`HANDED_BACK`] ends
    /// `network_held`.
    handbacks: u64,
}

/// Requests that policies blocked.
#[derive(Default)]
struct Blocked {
    count: u64,
    /// The latest [`MAX_BLOCKED_KEPT`] of them, oldest first.
    latest: VecDeque<BlockedRequest>,
}

impl Blocked {
    fn push(&mut self, request: BlockedRequest) {
        self.append(Self {
            count: 1,
            latest: VecDeque::from([request]),
        });
    }

    fn append(&mut self, later: Self) {
        self.count += later.count;
        self.latest.extend(later.latest);
        let over = self.latest.len().saturating_sub(MAX_BLOCKED_KEPT);
        self.latest.drain(..over);
    }
}

/// The document a tab's main frame loads. Chromium may pause what it asks for before it tells that
/// the frame shows it.
struct Arriving {
    url: String,
    blocked: Blocked,
}

impl Arriving {
    fn at(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            blocked: Blocked::default(),
        }
    }

    /// Whether paused request `params` names this document as its referrer, in full or, to another
    /// site, by its origin.
    fn asks(&self, params: &Value) -> bool {
        params["request"]["headers"]["Referer"]
            .as_str()
            .is_some_and(|referrer| {
                referrer == self.url
                    || Url::parse(&self.url).is_ok_and(|url| {
                        referrer.strip_suffix('/') == Some(&url.origin().ascii_serialization())
                    })
            })
    }
}

impl Tab {
    /// The main document that paused request `params` is first- or third-party to.
    fn page_of(&self, params: &Value) -> &str {
        self.arriving
            .as_ref()
            .filter(|arriving| arriving.asks(params))
            .map_or(&self.url, |arriving| &arriving.url)
    }

    fn new(
        id: String,
        target: &str,
        session: String,
        project: String,
        context: TabContext,
        owner: Owner,
        info: &Value,
    ) -> Self {
        Self {
            id,
            target: target.to_owned(),
            session,
            project,
            context,
            url: info["url"].as_str().unwrap_or_default().to_owned(),
            title: info["title"].as_str().unwrap_or_default().to_owned(),
            loading: false,
            favicon: None,
            owner,
            console: VecDeque::new(),
            network: NetworkLog::default(),
            loader: String::new(),
            dialog: None,
            file_chooser: None,
            ready: false,
            can_back: false,
            can_forward: false,
            navigations: 0,
            captures: Arc::default(),
            sources: Sources::default(),
            pause: Pause::default(),
            frames: HashSet::new(),
            codrive: CoDrive::default(),
            policy: None,
            blocked: Blocked::default(),
            arriving: None,
            stopped: None,
            enforced: Enforced::default(),
            routes: Routes::default(),
            delays: HashMap::new(),
            last_agent_session: None,
            holds: Vec::new(),
            approvals: Vec::new(),
            takeovers: 0,
            fence: Arc::default(),
            interception_order: Arc::default(),
            emulation: Emulation::default(),
            children: HashMap::new(),
            read_frames: Frames::default(),
            network_held: owner == Owner::User,
            handbacks: 0,
        }
    }

    /// Whether `key` names the tab: its name, or inside this crate its target.
    fn is(&self, key: &str) -> bool {
        self.id == key || self.target == key
    }

    /// The policy its requests are held to now: none while the user controls the tab.
    pub(crate) fn policy(&self) -> Option<&Arc<dyn RequestPolicy>> {
        self.policy.as_ref().filter(|_| self.owner != Owner::User)
    }

    /// Its page and the workers and frames of other sites it runs, by their targets.
    fn targets(&self) -> impl Iterator<Item = &str> {
        let children = self.children.values().map(|child| child.target.as_str());
        iter::once(self.target.as_str()).chain(children)
    }

    /// Whether its page is or has frame `frame`.
    fn shows(&self, frame: &str) -> bool {
        self.frames.contains(frame) || self.targets().any(|target| target == frame)
    }

    /// The user's hold of the tab while its waiter still waits.
    fn pending_hold(&self) -> Option<&Hold> {
        self.holds.last().filter(|hold| hold.pending())
    }

    /// The hold `session` waits for, as its refusals name it.
    fn held_for(&self, session: Option<&str>) -> Option<Held> {
        self.pending_hold()
            .filter(|hold| hold.waits(session))
            .map(|hold| Held {
                tab: self.id.clone(),
                hold: hold.id.clone(),
            })
    }

    /// Why `session`'s agent may not use the tab, which the user controls.
    fn held_refusal(&self, session: Option<&str>) -> BrowserError {
        match (self.held_for(session), session) {
            (Some(held), _) => BrowserError::UserHolds(held),
            (None, Some(_)) => BrowserError::UserControls(self.id.clone()),
            (None, None) => BrowserError::UserUses(self.id.clone()),
        }
    }

    /// The user's takeovers of the tab so far, when `session`'s agent may read it: why not when
    /// the user controls it.
    fn readable(&self, session: Option<&str>) -> Result<u64, BrowserError> {
        match self.owner {
            Owner::User => Err(self.held_refusal(session)),
            _ => Ok(self.takeovers),
        }
    }

    /// Why what `session`'s agent read of or did to the tab since the user's `takeovers`
    /// takeovers of it may not reach the agent: the user controls the tab, or took it over since.
    fn kept(&self, session: Option<&str>, takeovers: u64) -> Result<(), BrowserError> {
        match self.readable(session)? == takeovers {
            true => Ok(()),
            false => Err(refused(USED_MEANWHILE)),
        }
    }

    /// Hands the tab to the user. A tab the agent controlled starts a hold its last agent session
    /// waits on; one held already keeps its hold.
    /// An open approval ends as the takeover's: its op never runs, and its waiter waits for the
    /// hold instead, which goes by the approval's id.
    fn take(&mut self, reason: Option<String>) {
        let mut started = false;
        let open = self
            .open_approval()
            .map(|open| (open.id.clone(), open.waiter.clone()));
        let waiter = open
            .as_ref()
            .map(|(_, waiter)| waiter.clone())
            .or_else(|| self.last_agent_session.clone());
        if self.owner == Owner::Agent
            && let Some(waiter) = waiter
        {
            let id = open.map_or_else(
                || format!("{HOLD_PREFIX}{}", HOLDS.fetch_add(1, Ordering::Relaxed) + 1),
                |(id, _)| id,
            );
            let run = self.codrive.run_id().map(str::to_owned);
            let before = PageMark::of(&self.url, &self.title);
            self.holds.push(Hold::new(id, waiter, run, reason, before));
            while self.holds.len() > MAX_ENDED_HOLDS + 1 {
                self.holds.remove(0);
            }
            started = true;
        }
        if let Some(open) = self.approvals.last_mut().filter(|open| open.open()) {
            if started {
                open.decision = Some(Decision::TakenOver);
            } else {
                self.approvals.pop();
            }
        }
        if self.owner != Owner::User {
            self.takeovers += 1;
        }
        self.owner = Owner::User;
        self.network_held = true;
    }

    /// Forgets `session`'s hold or approval `hold`, which it no longer waits for: whether it was
    /// still pending, which the tab list shows. A forgotten approval's op never runs.
    fn forget_wait(&mut self, hold: &str, session: Option<&str>) -> bool {
        let waits = |waiter: &str| session == Some(waiter);
        let pending = self.pending_hold().is_some_and(|kept| kept.id == hold)
            || self.open_approval().is_some_and(|open| open.id == hold);
        let before = self.holds.len() + self.approvals.len();
        self.holds
            .retain(|kept| kept.id != hold || !waits(&kept.waiter));
        self.approvals
            .retain(|kept| kept.id != hold || !waits(&kept.waiter));
        pending && self.holds.len() + self.approvals.len() < before
    }

    /// The approval the agent may not use the tab until the user answers.
    fn open_approval(&self) -> Option<&Approval> {
        self.approvals.last().filter(|approval| approval.open())
    }

    /// Refused while an approval is open, which keeps the agent off the tab.
    fn usable(&self) -> Result<(), BrowserError> {
        self.open_approval()
            .map_or(Ok(()), |open| Err(open.refusal()))
    }

    /// Approval `id`, while the user has not answered it.
    pub(crate) fn asking_approval(&mut self, id: &str) -> Option<&mut Approval> {
        self.approvals
            .last_mut()
            .filter(|approval| approval.id == id && approval.asking())
    }

    /// The agent's `approval` of an op on the tab, which it controls: refused while the user
    /// controls the tab or another approval is open.
    pub(crate) fn ask(&mut self, approval: Approval) -> Result<(), BrowserError> {
        if self.owner == Owner::User {
            return Err(self.held_refusal(Some(&approval.waiter)));
        }
        if let Some(open) = self.open_approval() {
            return Err(BrowserError::Refused(format!(
                "{APPROVAL_ASKED} {}",
                open.id
            )));
        }
        self.approvals.push(approval);
        while self.approvals.len() > MAX_ENDED_APPROVALS + 1 {
            self.approvals.remove(0);
        }
        Ok(())
    }

    /// The user takes the tab over in place of answering approval `id`, for its reason.
    pub(crate) fn take_for_approval(&mut self, id: &str) -> Result<(), BrowserError> {
        let reason = self
            .asking_approval(id)
            .map(|approval| approval.reason.clone())
            .ok_or_else(|| BrowserError::Refused(NOT_ASKING.to_owned()))?;
        self.take(Some(reason));
        Ok(())
    }

    /// Records what approval `id`'s op did, unless the user took the tab over while it ran or
    /// its waiter stopped waiting: whether it did.
    pub(crate) fn ran(&mut self, id: &str, ran: Decision) -> bool {
        match self
            .approvals
            .iter_mut()
            .find(|approval| approval.id == id && approval.decision == Some(Decision::Running))
        {
            Some(approval) => {
                approval.decision = Some(ran);
                true
            }
            None => false,
        }
    }

    /// How hold `hold` of the tab that `session` waits for ended, once it did: told once, as the
    /// hold goes with it. One the tab no longer keeps answers that the tab closed.
    fn hold_answer(
        &mut self,
        hold: &str,
        session: Option<&str>,
    ) -> Result<Option<HandBack>, BrowserError> {
        let Some(index) = self.holds.iter().position(|kept| kept.id == hold) else {
            return Ok(Some(HandBack::closed(&self.id)));
        };
        if session != Some(self.holds[index].waiter.as_str()) {
            return Err(refused(NOT_WAITER));
        }
        let answer = self.holds[index].answer(&self.id);
        if answer.is_some() {
            self.holds.remove(index);
        }
        Ok(answer)
    }

    /// [`Self::hold_answer`] of approval `id`.
    fn approval_answer(
        &mut self,
        id: &str,
        session: Option<&str>,
    ) -> Result<Option<HandBack>, BrowserError> {
        let Some(index) = self.approvals.iter().position(|kept| kept.id == id) else {
            return Ok(Some(HandBack::closed(&self.id)));
        };
        if session != Some(self.approvals[index].waiter.as_str()) {
            return Err(refused(NOT_WAITER));
        }
        let answer = self.approvals[index].answer(&self.id);
        if answer.is_some() {
            self.approvals.remove(index);
        }
        Ok(answer)
    }

    fn resolve_hold(&mut self, resolution: Resolution) -> bool {
        match self.holds.last_mut().filter(|hold| hold.pending()) {
            Some(hold) => {
                hold.resolution = Some(resolution);
                true
            }
            None => false,
        }
    }

    /// Run `run` drives the tab for the agent of `session`, unless the user controls it or another
    /// run's call drives it: then nothing changes.
    fn start_run(
        &mut self,
        run: String,
        goal: &str,
        session: Option<&str>,
    ) -> Result<(), BrowserError> {
        self.usable()?;
        if self.owner == Owner::User {
            return Err(self.held_refusal(session));
        }
        self.codrive
            .start(run, goal, session.map(str::to_owned))
            .map_err(refused)?;
        self.owner = Owner::Agent;
        if let Some(session) = session {
            self.last_agent_session = Some(session.to_owned());
        }
        Ok(())
    }

    fn summary(&self, active: bool) -> TabSummary {
        TabSummary {
            id: self.id.clone(),
            url: self.url.clone(),
            title: self.title.clone(),
            loading: self.loading,
            favicon: self.favicon.clone(),
            owner: self.owner,
            incognito: matches!(self.context, TabContext::Incognito(_)),
            active,
            can_back: self.can_back,
            can_forward: self.can_forward,
            dialog: self.dialog.clone(),
            file_chooser: self.file_chooser.clone(),
            driving: self.codrive.view(),
            blocked: self.blocked.count,
            hold: self.pending_hold().map(Hold::summary),
            approval: self
                .approvals
                .last()
                .filter(|approval| approval.asking())
                .map(Approval::summary),
            emulating: Some(self.emulation.clone()).filter(Emulation::is_active),
            routes: self.routes.summaries(),
        }
    }

    /// The sessions of its page, and of the page's workers and frames of other sites.
    fn sessions(&mut self) -> impl Iterator<Item = (&str, ChildKind, &mut Enforced)> {
        let children = self
            .children
            .iter_mut()
            .map(|(session, child)| (session.as_str(), child.kind, &mut child.enforced));
        iter::once((self.session.as_str(), ChildKind::Frame, &mut self.enforced)).chain(children)
    }

    /// Whether the request `Network.requestWillBeSent` tells of in `params` pauses at the tab's
    /// interception.
    fn intercepts(&self, params: &Value) -> bool {
        let url = params["request"]["url"].as_str().unwrap_or_default();
        self.enforced
            .interception
            .iter()
            .any(|pattern| routes::matches(pattern, url))
    }

    /// Lets every request a delay route holds that `released` takes go on now.
    fn release_delays(&mut self, cdp: &Cdp, released: impl Fn(&Delayed) -> bool) {
        for (request, delayed) in self.delays.extract_if(|_, delayed| released(delayed)) {
            cdp.notify(
                CONTINUE_REQUEST,
                json!({ "requestId": request }),
                Some(&delayed.session),
            );
        }
    }

    /// Takes network event `method` of the tab's page, or of its worker or frame `from`, into
    /// its log.
    fn on_network(&mut self, method: &str, params: &Value, from: Option<(ChildKind, &str)>) {
        let seen = Seen {
            main_frame: &self.target,
            user_held: self.network_held,
            intercepted: method == NETWORK_SENT && self.intercepts(params),
            from,
        };
        self.network.on_event(method, params, seen);
    }
}

/// What one session of a tab holds its frames or its worker to.
#[derive(Default)]
struct Enforced {
    /// The URL patterns the session's requests pause at, for the tab's policies or the agent's
    /// routes, once Chromium agreed: none while nothing intercepts them.
    interception: Vec<String>,
    /// Set while they lose [`NO_SOCKETS`]: the answer to the call that made it so, which names the
    /// script that a frame's next documents run.
    no_sockets: Option<Reply>,
}

/// A worker or frame of a tab's page.
pub(crate) struct TabChild {
    pub(crate) kind: ChildKind,
    /// Chromium's id of it, which a frame's own id is too.
    pub(crate) target: String,
    /// The session that Chromium attached it to: the tab's own, or another child's.
    parent: String,
    enforced: Enforced,
}

/// A page or frame that left while a policy held it.
struct Left {
    /// The target it was, which its requests name as their frame, as do those of its workers.
    target: String,
    policy: Arc<dyn RequestPolicy>,
    at: Instant,
}

/// A request a delay route holds back.
struct Delayed {
    route: String,
    /// The session that paused it: the tab's own, or one of a frame of another site.
    session: String,
    /// Dropped as the entry goes, which ends its timer.
    _wake: oneshot::Sender<()>,
}

#[derive(Default)]
struct Registry {
    tabs: Vec<Tab>,
    /// Each project's active tab, and when it became active in [`ACTIVATIONS`].
    active: HashMap<String, (String, u64)>,
    /// Targets that are no tab of the user's, such as the page DevTools assets are read through.
    hidden: HashSet<String>,
    /// The profile's own browser context, which the first page Chromium opened is in.
    default_context: Option<String>,
    /// Browser contexts other than the profile's own, by id.
    contexts: HashMap<String, ContextUse>,
    /// The incognito context of each page in one, from its creation on.
    members: HashMap<String, String>,
    /// Viewers of every kind per tab's target: a window renders while any of its tabs has one.
    watchers: HashMap<String, usize>,
    downloads: HashMap<String, Started>,
    /// Who owns each page the registry has not adopted yet: [`Browser::open`] created it, or a
    /// page with an owner opened it.
    claims: HashMap<String, Claim>,
    /// The pages that may become tabs, each with the session that keeps it paused until then,
    /// once Chromium attached it.
    held: HashMap<String, Option<String>>,
    /// The pages that close instead. Nothing they ask for loads.
    closing: HashSet<String>,
    /// The pages and frames that left in the last [`LEFT_KEPT`], oldest first.
    left: VecDeque<Left>,
}

impl Registry {
    fn tab(&self, key: &str) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.is(key))
    }

    fn tab_mut(&mut self, key: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.is(key))
    }

    /// The context a page of `info` is a tab in, `None` when it is no tab: hidden, or in a context
    /// that is neither the profile's own nor a live incognito one, or in one Chromium does not
    /// name.
    fn context_of(&self, info: &Value) -> Option<TabContext> {
        if self.hidden.contains(target_id(info)) {
            return None;
        }
        let context = info["browserContextId"].as_str()?;
        match self.contexts.get(context) {
            Some(ContextUse::Incognito { .. }) => Some(TabContext::Incognito(context.to_owned())),
            Some(_) => None,
            None => {
                (self.default_context.as_deref() == Some(context)).then_some(TabContext::Default)
            }
        }
    }

    /// Counts page `info` in its incognito context, as Chromium creates it.
    fn join_context(&mut self, info: &Value) {
        let Some(context) = info["browserContextId"].as_str() else {
            return;
        };
        if let Some(ContextUse::Incognito { pages }) = self.contexts.get_mut(context)
            && self
                .members
                .insert(target_id(info).to_owned(), context.to_owned())
                .is_none()
        {
            *pages += 1;
        }
    }

    /// Takes page `id` out of its incognito context: the context, once no page is left in it,
    /// which goes with it.
    fn leave_context(&mut self, id: &str) -> Option<String> {
        let context = self.members.remove(id)?;
        let Some(ContextUse::Incognito { pages }) = self.contexts.get_mut(&context) else {
            return None;
        };
        *pages = pages.saturating_sub(1);
        if *pages > 0 {
            return None;
        }
        self.contexts.remove(&context);
        Some(context)
    }

    /// Holds page `info`, which Chromium just created, until it is adopted or closed: whether it
    /// has an owner by now. A popup gets its opener's, who may be gone before it is adopted.
    fn hold(&mut self, info: &Value) -> bool {
        let target = target_id(info);
        self.held.insert(target.to_owned(), None);
        let opener = info["openerId"].as_str();
        if let Some(claim) = opener.and_then(|opener| self.opener_claim(opener)) {
            self.claims.insert(target.to_owned(), claim);
        }
        self.claims.contains_key(target)
    }

    /// Makes `id` project `project`'s active tab; whether it was another before.
    fn activate(&mut self, project: &str, id: &str) -> bool {
        let activation = ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
        self.active
            .insert(project.to_owned(), (id.to_owned(), activation))
            .is_none_or(|(before, _)| before != id)
    }

    /// Who a popup of page `opener` belongs to: its opener's project and owner, under its
    /// opener's policy.
    fn opener_claim(&self, opener: &str) -> Option<Claim> {
        let (project, owner, policy) = match self.tab(opener) {
            Some(tab) => (&tab.project, tab.owner, &tab.policy),
            None => {
                let claim = self.claims.get(opener)?;
                (&claim.project, claim.owner, &claim.policy)
            }
        };
        Some(Claim {
            project: project.clone(),
            owner,
            name: None,
            policy: policy.clone(),
        })
    }

    /// Holds what `targets`, which leave now, still ask for to `policy`.
    fn leave(
        &mut self,
        targets: impl IntoIterator<Item = String>,
        policy: &Arc<dyn RequestPolicy>,
    ) {
        let at = Instant::now();
        let gone = self.left.partition_point(|left| at - left.at > LEFT_KEPT);
        self.left.drain(..gone);
        self.left.extend(targets.into_iter().map(|target| Left {
            target,
            policy: Arc::clone(policy),
            at,
        }));
    }

    /// The policy that holds the requests of frame `frame`: its tab's, or the one it left with.
    fn policy_of(&self, frame: &str) -> Option<Arc<dyn RequestPolicy>> {
        let tab = self
            .tabs
            .iter()
            .find(|tab| tab.targets().any(|target| target == frame));
        let policy = match tab {
            Some(tab) => tab.policy(),
            None => self
                .left
                .iter()
                .rfind(|left| left.target == frame)
                .map(|left| &left.policy),
        };
        policy.cloned()
    }

    /// The tabs to open again after a restart: incognito ones kept nothing worth reopening.
    fn reopen_list(&self) -> Vec<Reopen> {
        self.tabs
            .iter()
            .filter(|tab| tab.context == TabContext::Default)
            .map(|tab| Reopen {
                url: tab.url.clone(),
                owner: tab.owner,
                project: tab.project.clone(),
                name: tab.id.clone(),
                policy: tab.policy.clone(),
            })
            .collect()
    }

    fn project_tabs<'a>(&'a self, project: &'a str) -> impl Iterator<Item = &'a Tab> {
        self.tabs.iter().filter(move |tab| tab.project == project)
    }

    /// Removes tab `key`, and its project's active tab becomes its last one left, as recent as
    /// the one that went.
    fn remove(&mut self, key: &str) -> Option<Tab> {
        let index = self.tabs.iter().position(|tab| tab.is(key))?;
        let tab = self.tabs.remove(index);
        if let Some((active, activation)) = self.active.get(&tab.project)
            && *active == tab.id
        {
            let activation = *activation;
            match self
                .project_tabs(&tab.project)
                .last()
                .map(|last| last.id.clone())
            {
                Some(last) => self.active.insert(tab.project.clone(), (last, activation)),
                None => self.active.remove(&tab.project),
            };
        }
        Some(tab)
    }
}

/// Where a browser keeps the files its pages download and the ones the user uploads to them.
#[derive(Clone)]
pub struct Files {
    pub downloads: PathBuf,
    pub uploads: PathBuf,
    /// One directory per incognito context for what its pages download, removed with the
    /// context, and all of them as the browser starts.
    pub incognito: PathBuf,
    /// One folder per project, which every profile shares, where each finished download also
    /// appears for Caudra's viewers.
    pub shown: PathBuf,
    /// The agent's captures, which only their owner may read, removed as the browser starts.
    pub captures: PathBuf,
}

/// Chromium's process and the profile lock it runs under, which goes once the process is reaped.
struct Process {
    child: Child,
    _lock: ProfileLock,
}

pub struct Browser {
    pub(crate) cdp: Arc<Cdp>,
    registry: Mutex<Registry>,
    events: broadcast::Sender<Arc<ServerMessage>>,
    /// Bumped whenever a tab becomes ready.
    adopted: watch::Sender<u64>,
    /// Held to read while Chromium creates a page for [`Self::create_page`], which then says whose
    /// it is. A page still without an owner once this can be held to write is nobody's.
    creating: AsyncRwLock<()>,
    files: Files,
    flavor: Flavor,
    process: Mutex<Option<Process>>,
    /// The profile's filter engine, which its supervisor may change while the browser runs.
    filters: watch::Receiver<Option<Arc<FilterEngine>>>,
    /// Set while a tab list that tells of blocked requests waits to go out.
    blocked_due: AtomicBool,
    /// Set once every new page starts paused, from the first policy on: a popup's opener reaches
    /// into it before a session of ours could hold it. Every request pauses for the browser too,
    /// after the session of its frame let it go on. Chromium loads a page without an opener
    /// whatever holds it, such as a ctrl+clicked link's, and a page or frame that leaves takes its
    /// session with it, but not what it still asks for.
    pausing: OnceCell<()>,
    /// Bumped whenever a hold ends or a tab goes, which wakes the sessions awaiting a hand-back.
    holds: watch::Sender<u64>,
    names: TabNames,
    /// What every page is told the browser is, as `Emulation.setUserAgentOverride` takes it.
    user_agent: Value,
    captures: Arc<Captures>,
}

fn refused(refusal: &'static str) -> BrowserError {
    BrowserError::Refused(refusal.to_owned())
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Browser {
    /// Takes over Chromium as `launched` under the profile's `lock`, which goes once the process
    /// is reaped. What incognito tabs of an earlier run downloaded, and what its agent captured,
    /// goes first.
    pub(crate) async fn start(
        launched: Launched,
        lock: ProfileLock,
        events: broadcast::Sender<Arc<ServerMessage>>,
        files: Files,
        flavor: Flavor,
        filters: watch::Receiver<Option<Arc<FilterEngine>>>,
        names: TabNames,
    ) -> Result<Arc<Self>, BrowserError> {
        let Launched {
            child,
            cdp,
            user_agent,
        } = launched;
        let captures = Arc::new(Captures::new(files.captures.clone(), DEFAULT_QUOTA));
        let browser = Arc::new(Self {
            cdp: Arc::clone(&cdp),
            registry: Mutex::default(),
            events,
            adopted: watch::Sender::new(0),
            creating: AsyncRwLock::default(),
            files,
            flavor,
            process: Mutex::new(Some(Process { child, _lock: lock })),
            filters,
            blocked_due: AtomicBool::new(false),
            pausing: OnceCell::new(),
            holds: watch::Sender::new(0),
            names,
            user_agent,
            captures,
        });
        if let Err(error) = browser.prepare().await {
            browser.reap().await;
            return Err(error);
        }
        Ok(browser)
    }

    /// Tells the page behind `session` what the browser is, before it loads anything more.
    pub(crate) async fn identify(&self, session: &str) -> Result<(), BrowserError> {
        self.cdp
            .call(
                "Emulation.setUserAgentOverride",
                self.user_agent.clone(),
                Some(session),
            )
            .await?;
        Ok(())
    }

    async fn prepare(self: &Arc<Self>) -> Result<(), BrowserError> {
        let failed = |error: io::Error| BrowserError::Launch(error.to_string());
        remove_directory(&self.files.incognito).map_err(failed)?;
        if let Err(error) = shown::prune(&self.files.shown) {
            tracing::warn!(%error, "could not remove the links of downloads that are gone");
        }
        for directory in [&self.files.downloads, &self.files.uploads] {
            fs::create_dir_all(directory).map_err(failed)?;
        }
        self.captures.reset().map_err(failed)?;
        let cdp = &self.cdp;
        let mut root = cdp.subscribe(BROWSER_SESSION);
        let watcher = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(event) = root.recv().await {
                watcher.on_browser_event(&event);
            }
        });
        tokio::spawn(Arc::clone(self).intercept_as_filters_change());
        let targets = cdp.call("Target.getTargets", json!({}), None).await?;
        let first_pages: Vec<&Value> = targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|info| is_page(info))
            .collect();
        let default_context = match first_pages
            .iter()
            .find_map(|info| info["browserContextId"].as_str())
        {
            Some(context) => context.to_owned(),
            None => self.probe_default_context().await?,
        };
        {
            let mut registry = locked(&self.registry);
            registry.default_context = Some(default_context);
            registry
                .hidden
                .extend(first_pages.iter().map(|info| target_id(info).to_owned()));
        }
        let first_pages: Vec<&str> = first_pages.into_iter().map(target_id).collect();
        cdp.call(
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
        )
        .await?;
        cdp.call(
            "Browser.setDownloadBehavior",
            json!({ "behavior": ALLOW_AND_NAME, "downloadPath": self.files.downloads, "eventsEnabled": true }),
            None,
        )
        .await?;
        for page in first_pages {
            self.sync_window(page).await;
        }
        Ok(())
    }

    /// The profile's own browser context, read off a page opened for the purpose without naming
    /// one, for a browser that lists no page of its own yet. The page is hidden while it lives.
    async fn probe_default_context(&self) -> Result<String, BrowserError> {
        let created = self
            .cdp
            .call("Target.createTarget", json!({ "url": BLANK }), None)
            .await?;
        let id = target_id(&created).to_owned();
        locked(&self.registry).hidden.insert(id.clone());
        let info = self
            .cdp
            .call("Target.getTargetInfo", json!({ "targetId": id }), None)
            .await;
        self.cdp
            .notify("Target.closeTarget", json!({ "targetId": id }), None);
        info?["targetInfo"]["browserContextId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| BrowserError::Launch(NO_DEFAULT_CONTEXT.to_owned()))
    }

    /// Whether [`Self::probe_default_context`] finds the context the browser started with.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub async fn probe_finds_the_default_context(&self) -> Result<bool, BrowserError> {
        let probed = self.probe_default_context().await?;
        Ok(locked(&self.registry).default_context.as_deref() == Some(probed.as_str()))
    }

    /// Whether this browser ships Chrome's DevTools frontend.
    pub fn devtools(&self) -> bool {
        self.flavor == Flavor::Full
    }

    pub fn is_closed(&self) -> bool {
        self.cdp.closed().is_cancelled()
    }

    /// Chromium's main process, `None` once it was asked to quit.
    pub fn pid(&self) -> Option<u32> {
        locked(&self.process).as_ref()?.child.id()
    }

    /// The memory Chromium's processes hold, `None` where the system does not tell.
    pub async fn memory_bytes(&self) -> Option<u64> {
        memory::held(&self.cdp).await
    }

    /// Kills Chromium and waits for it to exit, which frees the profile.
    pub(crate) async fn reap(&self) {
        let process = locked(&self.process).take();
        if let Some(mut process) = process {
            let _ = process.child.start_kill();
            let _ = process.child.wait().await;
        }
    }

    /// Asks Chromium to quit, so it writes its cookies and the rest of the profile to disk, and
    /// kills it once it has not exited within [`CLOSE_WAIT`] of the asking. The profile is free
    /// once it returns.
    pub(crate) async fn close(&self) {
        let process = locked(&self.process).take();
        let Some(mut process) = process else {
            return;
        };
        let quitting = async {
            let _ = self.cdp.call("Browser.close", json!({}), None).await;
            process.child.wait().await
        };
        if time::timeout(CLOSE_WAIT, quitting).await.is_err() {
            tracing::warn!("a browser did not quit in time and was killed");
            let _ = process.child.start_kill();
            let _ = process.child.wait().await;
        }
    }

    /// Project `project`'s tabs and its active one.
    pub fn tabs_message(&self, project: &str) -> ServerMessage {
        let registry = locked(&self.registry);
        let active = registry.active.get(project).map(|(tab, _)| tab);
        ServerMessage::Tabs {
            tabs: registry
                .project_tabs(project)
                .map(|tab| tab.summary(active == Some(&tab.id)))
                .collect(),
            active: active.cloned(),
        }
    }

    /// The projects that have tabs here.
    pub fn tab_projects(&self) -> BTreeSet<String> {
        locked(&self.registry)
            .tabs
            .iter()
            .map(|tab| tab.project.clone())
            .collect()
    }

    pub fn summaries(&self, project: &str) -> Vec<TabSummary> {
        match self.tabs_message(project) {
            ServerMessage::Tabs { tabs, .. } => tabs,
            _ => Vec::new(),
        }
    }

    pub(crate) fn publish(&self, message: ServerMessage) {
        let _ = self.events.send(Arc::new(message));
    }

    /// Tells that the tabs changed. Every project's are in it, so a viewer sends its own project's
    /// [`Self::tabs_message`] in its place.
    pub(crate) fn publish_tabs(&self) {
        let tabs = locked(&self.registry)
            .tabs
            .iter()
            .map(|tab| tab.summary(false))
            .collect();
        self.publish(ServerMessage::Tabs { tabs, active: None });
    }

    pub(crate) fn reopen_list(&self) -> Vec<Reopen> {
        locked(&self.registry).reopen_list()
    }

    pub(crate) fn with_tab<R>(&self, id: &str, read: impl FnOnce(&mut Tab) -> R) -> Option<R> {
        locked(&self.registry).tab_mut(id).map(read)
    }

    pub(crate) fn has_tab(&self, id: &str) -> bool {
        locked(&self.registry).tab(id).is_some()
    }

    /// Whether tab `id` is one of project `project`'s.
    pub fn belongs(&self, id: &str, project: &str) -> bool {
        locked(&self.registry)
            .tab(id)
            .is_some_and(|tab| tab.project == project)
    }

    /// Project `project`'s active tab.
    pub fn active(&self, project: &str) -> Option<String> {
        self.activation(project).map(|(tab, _)| tab)
    }

    /// Project `project`'s active tab and when it became active, which orders it against the
    /// project's tabs in other browsers.
    pub fn activation(&self, project: &str) -> Option<(String, u64)> {
        locked(&self.registry).active.get(project).cloned()
    }

    /// `requested`, when it is one of project `project`'s tabs, or the project's active tab.
    pub fn resolve(&self, project: &str, requested: Option<&str>) -> Result<String, BrowserError> {
        match requested {
            Some(id) if self.belongs(id, project) => Ok(id.to_owned()),
            Some(id) => Err(BrowserError::NoTab(id.to_owned())),
            None => self.active(project).ok_or(BrowserError::NoTabOpen),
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

    /// The latest requests `id`'s policies blocked since its page loaded, oldest first.
    pub fn blocked_requests(&self, id: &str) -> Vec<BlockedRequest> {
        self.with_tab(id, |tab| tab.blocked.latest.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Makes `id` the user's, from the agent too, whose session then waits for it in place of any
    /// approval it waited for: `None` when the tab is gone.
    pub fn take_over(&self, id: &str) -> Option<Taken> {
        self.take_over_when(id, |_| true)
    }

    /// [`Self::take_over`] of `id` while `takes` its state: `None` when it does not.
    fn take_over_when(&self, id: &str, takes: impl FnOnce(&Tab) -> bool) -> Option<Taken> {
        let (taken, changed) = self
            .with_tab(id, |tab| {
                if !takes(tab) {
                    return None;
                }
                let changed = tab.owner != Owner::User;
                tab.take(None);
                let taken = Taken {
                    fence: Arc::clone(&tab.fence),
                    tab: tab.id.clone(),
                    document: tab.loader.clone(),
                };
                Some((taken, changed))
            })
            .flatten()?;
        if changed {
            self.taken_over(&taken.tab);
            self.holds_changed(true);
            self.publish_tabs();
        }
        Some(taken)
    }

    /// Ends what the agent had under way on tab `id`, which the user just took over: the
    /// captures it recorded before, what it emulated, and what its policy took from the page.
    pub(crate) fn taken_over(&self, id: &str) {
        self.sync_sockets(id);
        if let Some((tab, takeovers)) = self.with_tab(id, |tab| (tab.id.clone(), tab.takeovers)) {
            self.captures.overtaken(&tab, takeovers);
        }
        if let Some(emulated) = self.take_emulation(id) {
            emulated.undo_soon(&self.cdp);
        }
    }

    /// Takes what the agent emulates off tab `id`, answered with the calls that clear it in
    /// Chromium.
    fn take_emulation(&self, id: &str) -> Option<Calls> {
        self.with_tab(id, |tab| {
            let emulated = mem::take(&mut tab.emulation);
            Calls::new(tab.session.clone(), &emulated, &Emulation::default())
        })
    }

    /// Records `emulation` as what the agent of `session` emulates on `id`, unless the user took
    /// the tab over since its `takeovers` takeovers of it: whether that changed what it emulates.
    pub(crate) fn keep_emulation(
        &self,
        id: &str,
        session: Option<&str>,
        takeovers: u64,
        emulation: Emulation,
    ) -> Result<bool, BrowserError> {
        let mut registry = locked(&self.registry);
        let tab = registry
            .tab_mut(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        tab.kept(session, takeovers)?;
        let changed = tab.emulation != emulation;
        tab.emulation = emulation;
        Ok(changed)
    }

    /// Adds `route` to tab `id` for the agent of `session`, unless the user took the tab over
    /// since its `takeovers` takeovers of it, and pauses the requests it matches from then on.
    /// Answers with the route's id and the tab's routes.
    pub(crate) async fn add_route(
        &self,
        id: &str,
        session: Option<&str>,
        takeovers: u64,
        route: Route,
    ) -> Result<(String, Vec<RouteSummary>), BrowserError> {
        let added = {
            let mut registry = locked(&self.registry);
            let tab = registry
                .tab_mut(id)
                .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
            tab.kept(session, takeovers)?;
            let route = tab.routes.add(route)?;
            (route, tab.routes.summaries())
        };
        self.sync_interception(id).await;
        self.publish_tabs();
        Ok(added)
    }

    /// Removes the routes of tab `id` that `removal` takes for the agent of `session`, as
    /// [`Self::add_route`] adds one, and lets the requests they hold back go on at once. Answers
    /// with the routes left.
    pub(crate) async fn remove_routes(
        &self,
        id: &str,
        session: Option<&str>,
        takeovers: u64,
        removal: &Removal,
    ) -> Result<Vec<RouteSummary>, BrowserError> {
        self.routes_removed(id, removal, |tab| tab.kept(session, takeovers))
            .await
    }

    /// Removes every route of tab `id`, as the user asked, whoever holds the tab, and lets the
    /// requests they hold back go on at once.
    pub async fn clear_routes(&self, id: &str) -> Result<(), BrowserError> {
        self.routes_removed(id, &Removal::All, |_| Ok(()))
            .await
            .map(drop)
    }

    /// Clears what the agent emulates on tab `id`, as the user asked, whoever holds the tab.
    pub async fn clear_emulation(&self, id: &str) -> Result<(), BrowserError> {
        let emulated = self
            .take_emulation(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        emulated.undo(&self.cdp).await;
        self.publish_tabs();
        Ok(())
    }

    async fn routes_removed(
        &self,
        id: &str,
        removal: &Removal,
        allowed: impl FnOnce(&Tab) -> Result<(), BrowserError>,
    ) -> Result<Vec<RouteSummary>, BrowserError> {
        let left = {
            let mut registry = locked(&self.registry);
            let tab = registry
                .tab_mut(id)
                .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
            allowed(tab)?;
            let holding = tab
                .delays
                .values()
                .any(|delayed| removal.takes(&delayed.route));
            if let Err(error) = tab.routes.remove(removal)
                && !holding
            {
                return Err(error.into());
            }
            tab.release_delays(&self.cdp, |delayed| removal.takes(&delayed.route));
            tab.routes.summaries()
        };
        self.sync_interception(id).await;
        self.publish_tabs();
        Ok(left)
    }

    /// How many requests a delay route of tab `id` holds back now.
    #[cfg(debug_assertions)]
    pub fn held_back(&self, id: &str) -> usize {
        self.with_tab(id, |tab| tab.delays.len())
            .unwrap_or_default()
    }

    pub fn captures(&self) -> &Arc<Captures> {
        &self.captures
    }

    /// Starts capture of kind `kind` of tab `id` for the agent of `session`, which may read the
    /// tab. The user's next takeover of the tab cancels it: it starts under the tab list's lock,
    /// so no takeover slips between reading the tab and starting.
    pub fn begin_capture(
        &self,
        id: &str,
        session: Option<&str>,
        kind: CaptureKind,
    ) -> Result<Spool, BrowserError> {
        let registry = locked(&self.registry);
        let tab = registry
            .tab(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        tab.usable()?;
        let subject = Subject {
            project: tab.project.clone(),
            tab: tab.id.clone(),
            takeovers: tab.readable(session)?,
            session: session.map(str::to_owned),
            incognito: match &tab.context {
                TabContext::Incognito(context) => Some(context.clone()),
                TabContext::Default => None,
            },
        };
        Ok(self.captures.start(subject, kind)?)
    }

    /// Whether the tab `taken` names still shows the document it showed when the user took it.
    pub fn shows(&self, taken: &Taken) -> bool {
        self.with_tab(&taken.tab, |tab| tab.loader == taken.document)
            .unwrap_or(false)
    }

    /// The user answers `id`'s dialog `dialog`, taking the tab over, unless that dialog closed.
    pub async fn answer_user_dialog(
        &self,
        id: &str,
        dialog: u64,
        accept: bool,
        text: &str,
    ) -> Result<(), BrowserError> {
        let open = |tab: &Tab| tab.dialog.as_ref().is_some_and(|open| open.id == dialog);
        match self.take_over_when(id, open) {
            Some(_) => self.answer_dialog(id, accept, text).await,
            None => Ok(()),
        }
    }

    /// The user hands `id` back with `note` for the session waiting for it, whose agent controls
    /// it from then on and hears of it only once the hand-back is recorded. A tab nobody waits
    /// for goes back to nobody.
    pub fn hand_back(&self, id: &str, note: Option<String>) -> Result<(), BrowserError> {
        let note = hold::note(note).map_err(BrowserError::Refused)?;
        let (resolved, session, handback) = self
            .with_tab(id, |tab| {
                let after = PageMark::of(&tab.url, &tab.title);
                let resolved = tab.resolve_hold(Resolution::HandedBack { note, after });
                tab.owner = match resolved {
                    true => Owner::Agent,
                    false => Owner::Unclaimed,
                };
                tab.handbacks += 1;
                (resolved, tab.session.clone(), tab.handbacks)
            })
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        self.sync_sockets(id);
        let mark = json!({ "method": HANDED_BACK, "sessionId": session, "params": { "handback": handback } });
        self.cdp.mark(&session, mark);
        self.holds_changed(resolved);
        self.publish_tabs();
        Ok(())
    }

    /// Session `session` stops waiting for hold `hold` of `id`: the tab stays the user's, and
    /// nobody waits for it.
    pub fn forget_wait(&self, id: &str, hold: &str, session: Option<&str>) {
        if self
            .with_tab(id, |tab| tab.forget_wait(hold, session))
            .unwrap_or_default()
        {
            self.publish_tabs();
        }
    }

    /// The user keeps `id` and tells the session waiting for it to stop.
    pub fn stop_waiting(&self, id: &str) -> Result<(), BrowserError> {
        let resolved = self
            .with_tab(id, |tab| tab.resolve_hold(Resolution::Stopped))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        self.holds_changed(resolved);
        self.publish_tabs();
        Ok(())
    }

    /// The agent of `session` hands `id` to the user for `reason`, and waits for it from then on:
    /// answered with the hold to await. A tab the user holds for the session already keeps that
    /// hold, and one they handed back that the session has not heard of yet stays its agent's,
    /// answered with how the hold ended.
    pub(crate) fn handoff(
        &self,
        id: &str,
        session: Option<&str>,
        reason: &str,
    ) -> Result<HandBack, BrowserError> {
        let Some(waiter) = session else {
            return Err(refused(HANDOFF_NEEDS_SESSION));
        };
        let answer = {
            let mut registry = locked(&self.registry);
            let tab = registry
                .tab_mut(id)
                .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
            let latest = tab.holds.last().filter(|hold| hold.waiter == waiter);
            if let Some(hold) = latest.filter(|hold| hold.pending()) {
                return Ok(hold.waiting(id));
            }
            if tab.owner == Owner::Agent
                && tab.last_agent_session.as_deref() == Some(waiter)
                && let Some(ended) = latest.and_then(|hold| hold.answer(id))
            {
                return Ok(ended);
            }
            tab.usable()?;
            if tab.owner == Owner::User {
                return Err(tab.held_refusal(session));
            }
            tab.owner = Owner::Agent;
            tab.last_agent_session = Some(waiter.to_owned());
            tab.take(Some(codrive::clip(reason, MAX_REASON_CHARS)));
            tab.pending_hold().map(|hold| hold.waiting(id))
        };
        self.taken_over(id);
        self.publish_tabs();
        answer.ok_or_else(|| BrowserError::NoTab(id.to_owned()))
    }

    /// Lets a viewer's input reach `id`: a tab the agent controls becomes the user's, its session
    /// waiting for it, and the input goes once the agent's action under way finished. Refused
    /// when that took longer than [`FENCE_WAIT`].
    pub async fn claim_for_user(&self, id: &str) -> Result<(), BrowserError> {
        let taken = self
            .take_over(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        Self::after_action(taken).await
    }

    /// Lets input the user gave `id`'s page reach it, which makes a tab no one controls the
    /// user's but never takes one from the agent: only an explicit take-over does that.
    pub(crate) async fn claim_for_input(&self, id: &str) -> Result<(), BrowserError> {
        let taken = self
            .take_over_for_input(id)
            .ok_or_else(|| refused(AGENT_CONTROLS))?;
        Self::after_action(taken).await
    }

    /// [`Self::take_over`] for input the user gave `id`'s page: `None` when the agent controls
    /// the tab, or it is gone.
    pub(crate) fn take_over_for_input(&self, id: &str) -> Option<Taken> {
        self.take_over_when(id, |tab| tab.owner != Owner::Agent)
    }

    async fn after_action(taken: Taken) -> Result<(), BrowserError> {
        time::timeout(FENCE_WAIT, taken.fence.lock())
            .await
            .map(drop)
            .map_err(|_| refused(ACTION_STILL_RUNNING))
    }

    /// The fence the agent's actions on `id` hold while they act.
    pub fn fence(&self, id: &str) -> Result<Arc<AsyncMutex<()>>, BrowserError> {
        self.with_tab(id, |tab| Arc::clone(&tab.fence))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))
    }

    /// Wakes the sessions awaiting a hand-back when a hold or an approval ended.
    pub(crate) fn holds_changed(&self, changed: bool) {
        if changed {
            self.holds.send_modify(|generation| *generation += 1);
        }
    }

    /// [`Tab::readable`] of `id`, refused while an approval of it is open.
    pub(crate) fn readable(&self, id: &str, session: Option<&str>) -> Result<u64, BrowserError> {
        let registry = locked(&self.registry);
        let tab = registry
            .tab(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        tab.usable()?;
        tab.readable(session)
    }

    /// [`Tab::kept`] of `id`, refused too once an approval of it opened.
    pub(crate) fn kept(
        &self,
        id: &str,
        session: Option<&str>,
        takeovers: u64,
    ) -> Result<(), BrowserError> {
        let registry = locked(&self.registry);
        let tab = registry
            .tab(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        tab.usable()?;
        tab.kept(session, takeovers)
    }

    /// Whether approval `approval` of `id` may run its op now: the user approved it, its waiter
    /// still waits for it, and the user did not take the tab over since the agent asked.
    pub(crate) fn approved_runs(&self, id: &str, approval: &Approval) -> Result<(), BrowserError> {
        let registry = locked(&self.registry);
        let tab = registry
            .tab(id)
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        if !tab
            .approvals
            .iter()
            .any(|kept| kept.id == approval.id && kept.decision == Some(Decision::Running))
        {
            return Err(refused(NOT_ASKING));
        }
        tab.kept(Some(&approval.waiter), approval.takeovers)
    }

    /// A hold of a tab of project `project` that `session` waits for.
    pub fn awaited_by(&self, project: &str, session: Option<&str>) -> Option<Held> {
        locked(&self.registry)
            .project_tabs(project)
            .find_map(|tab| tab.held_for(session))
    }

    /// How the user's hold `hold` of `id` that `session` waits for ended, or how they answered
    /// the approval `hold` names, waiting `within` at most for it to end. The answer that tells
    /// how is the session's to hear once: the hold goes with it. A tab that went, a browser that
    /// stopped, or a hold the tab no longer keeps answers that the tab closed.
    pub async fn await_hand_back(
        &self,
        id: &str,
        hold: &str,
        session: Option<&str>,
        within: Duration,
    ) -> Result<HandBack, BrowserError> {
        let mut changes = self.holds.subscribe();
        let deadline = time::Instant::now() + within;
        loop {
            if self.is_closed() {
                return Ok(HandBack::closed(id));
            }
            let answer = {
                let mut registry = locked(&self.registry);
                let Some(tab) = registry.tab_mut(id) else {
                    return Ok(HandBack::closed(id));
                };
                match tab.approvals.iter().any(|kept| kept.id == hold) {
                    true => tab.approval_answer(hold, session),
                    false => tab.hold_answer(hold, session),
                }?
            };
            if let Some(answer) = answer {
                return Ok(answer);
            }
            tokio::select! {
                changed = time::timeout_at(deadline, changes.changed()) => {
                    if changed.is_err() {
                        return Ok(HandBack::waiting(id));
                    }
                }
                () = self.cdp.closed().cancelled() => {}
            }
        }
    }

    /// Changes tab `id`'s co-drive state, and tells the tabs when the list shows it otherwise.
    pub(crate) fn co_drive<R>(
        &self,
        id: &str,
        change: impl FnOnce(&mut CoDrive) -> R,
    ) -> Result<R, BrowserError> {
        let (result, changed) = self
            .with_tab(id, |tab| {
                let before = tab.codrive.view();
                let result = change(&mut tab.codrive);
                (result, tab.codrive.view() != before)
            })
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        if changed {
            self.publish_tabs();
        }
        Ok(result)
    }

    /// What the run of `session` driving tab `id` tells its viewers. A start the tab refuses
    /// changes nothing.
    pub(crate) fn on_run(
        &self,
        id: &str,
        session: Option<&str>,
        event: RunEvent,
    ) -> Result<(), BrowserError> {
        match event {
            RunEvent::Start { run, goal } => {
                locked(&self.registry)
                    .tab_mut(id)
                    .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?
                    .start_run(run, &goal, session)?;
                self.publish_tabs();
                Ok(())
            }
            RunEvent::End { run, waiting } => self
                .co_drive(id, |codrive| codrive.end(&run, waiting.as_deref()))?
                .map_err(refused),
            RunEvent::Step { run, step } => {
                self.co_drive(id, |codrive| codrive.driven_by(&run))?
                    .map_err(refused)?;
                let RunStep {
                    op,
                    target,
                    top,
                    status,
                } = codrive::bounded(step);
                self.publish(ServerMessage::RunStep {
                    tab: id.to_owned(),
                    run,
                    op,
                    target,
                    top,
                    status,
                });
                Ok(())
            }
        }
    }

    /// Ends run `run` on tab `id` when `session` drives the tab with it, and says whether it did.
    pub fn end_own_run(&self, id: &str, session: &str, run: &str, waiting: Option<&str>) -> bool {
        self.co_drive(id, |codrive| {
            codrive.session() == Some(session) && codrive.end(run, waiting).is_ok()
        })
        .unwrap_or_default()
    }

    /// What the run driving tab `id` reads before a step, `None` when no run drives it. Only
    /// that run, as `reader`, takes the user's steer texts.
    pub(crate) fn run_control(&self, id: &str, reader: Option<&str>) -> Option<RunControl> {
        self.with_tab(id, |tab| tab.codrive.control(reader))
            .flatten()
    }

    /// Whether the agent may act on tab `id` now, which the user's pause of its run holds back.
    pub(crate) fn admit_action(&self, id: &str) -> Result<(), BrowserError> {
        self.with_tab(id, |tab| tab.codrive.admit())
            .unwrap_or(Ok(()))
            .map_err(|refusal| BrowserError::Refused(refusal.to_owned()))
    }

    /// The tabs that wait for the user: the ones the agent handed over for a reason, the ones
    /// with an op the agent asked them to approve, and the ones runs that stopped for the user
    /// left.
    pub fn waiting(&self) -> Vec<Waiting> {
        locked(&self.registry)
            .tabs
            .iter()
            .filter_map(|tab| {
                let asking = tab.approvals.last().filter(|approval| approval.asking());
                match (tab.pending_hold(), asking) {
                    (Some(hold), _) => hold.reason.as_ref().map(|reason| Waiting {
                        project: tab.project.clone(),
                        tab: tab.id.clone(),
                        run: hold.run.clone().unwrap_or_default(),
                        session: Some(hold.waiter.clone()),
                        reason: reason.clone(),
                    }),
                    (None, Some(approval)) => Some(approval.waiting(&tab.project, &tab.id)),
                    (None, None) => tab.codrive.waiting(&tab.project, &tab.id),
                }
            })
            .collect()
    }

    /// Gives `id` to the agent of `session`, which waits for it should the user take it over:
    /// answered with the user's takeovers of it so far.
    pub(crate) fn claim_for_agent(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<u64, BrowserError> {
        let (claimed, takeovers) = {
            let mut registry = locked(&self.registry);
            let tab = registry
                .tab_mut(id)
                .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
            tab.usable()?;
            if tab.owner == Owner::User {
                return Err(tab.held_refusal(session));
            }
            if let Some(session) = session {
                tab.last_agent_session = Some(session.to_owned());
            }
            let claimed = std::mem::replace(&mut tab.owner, Owner::Agent) != Owner::Agent;
            (claimed, tab.takeovers)
        };
        if claimed {
            self.publish_tabs();
        }
        Ok(takeovers)
    }

    fn on_browser_event(self: &Arc<Self>, event: &Value) {
        let params = &event["params"];
        match event["method"].as_str().unwrap_or_default() {
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                if !is_page(info) {
                    return;
                }
                let owned = {
                    let mut registry = locked(&self.registry);
                    registry.join_context(info);
                    if registry.tab(target_id(info)).is_some()
                        || registry.context_of(info).is_none()
                    {
                        return;
                    }
                    registry.hold(info)
                };
                // `open` starts its pages blank, so this is none of them.
                if !owned && !matches!(info["url"].as_str(), None | Some("" | BLANK)) {
                    return self.turn_away(target_id(info));
                }
                let browser = Arc::clone(self);
                let info = info.clone();
                tokio::spawn(async move {
                    let target = target_id(&info);
                    if let Err(error) = browser.adopt(&info).await {
                        tracing::warn!(%error, target, "could not adopt a tab");
                        browser.turn_away(target);
                    }
                });
            }
            ATTACHED if params["waitingForDebugger"] == true => {
                let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
                let mut registry = locked(&self.registry);
                match registry.held.get_mut(target_id(&params["targetInfo"])) {
                    Some(paused_by) => *paused_by = Some(session),
                    None => self.let_go(None, session),
                }
            }
            REQUEST_PAUSED => {
                let mut answer = json!({ "requestId": params["requestId"] });
                let frame = params["frameId"].as_str().unwrap_or_default();
                let url = params["request"]["url"].as_str().unwrap_or_default();
                let (closing, policy) = {
                    let registry = locked(&self.registry);
                    (registry.closing.contains(frame), registry.policy_of(frame))
                };
                let blocked = closing
                    || policy.is_some_and(|policy| policy::refusal(&*policy, url).is_some());
                let method = match blocked {
                    true => {
                        answer["errorReason"] = json!(BLOCKED_BY_CLIENT);
                        FAIL_REQUEST
                    }
                    false => CONTINUE_REQUEST,
                };
                self.cdp.notify(method, answer, None);
            }
            "Target.targetInfoChanged" => {
                let info = &params["targetInfo"];
                let id = target_id(info);
                let url = info["url"].as_str().unwrap_or_default();
                if url.starts_with(DEVTOOLS_SCHEME) {
                    self.forget(id, true);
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
                let id = params["targetId"].as_str().unwrap_or_default();
                {
                    let mut registry = locked(&self.registry);
                    registry.claims.remove(id);
                    registry.held.remove(id);
                    registry.closing.remove(id);
                }
                self.forget(id, false);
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
                let frame = params["frameId"].as_str().unwrap_or_default();
                let project = {
                    let mut registry = locked(&self.registry);
                    let (project, context, agents) = registry
                        .tabs
                        .iter()
                        .find(|tab| tab.shows(frame))
                        .map(|tab| {
                            let agents = tab.owner != Owner::User;
                            (tab.project.clone(), tab.context.clone(), agents)
                        })
                        .unwrap_or_default();
                    registry.downloads.insert(
                        download.guid.clone(),
                        Started {
                            download: download.clone(),
                            project: project.clone(),
                            context,
                            agents,
                            shown: None,
                        },
                    );
                    project
                };
                self.publish(ServerMessage::Download {
                    download,
                    path: None,
                    project,
                });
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
                    .map(|started| {
                        started.download.state = state;
                        started.download.bytes = params["receivedBytes"].as_u64();
                        (
                            started.download.clone(),
                            self.file_of(started),
                            started.project.clone(),
                        )
                    });
                let Some((download, file, project)) = download else {
                    return;
                };
                let shown = file
                    .as_ref()
                    .and_then(|file| self.show(file, &download, &project));
                if let Some(shown) = &shown
                    && let Some(started) = locked(&self.registry).downloads.get_mut(guid)
                {
                    started.shown = Some(shown.clone());
                }
                self.publish(ServerMessage::Download {
                    download,
                    path: shown.or(file),
                    project,
                });
            }
            _ => {}
        }
    }

    /// Project `project`'s downloads the agent may see, finished or not: none that started in a
    /// tab the user controlled.
    pub fn downloads(&self, project: &str) -> Vec<Download> {
        locked(&self.registry)
            .downloads
            .values()
            .filter(|started| started.project == project && started.agents)
            .map(|started| started.download.clone())
            .collect()
    }

    /// Every download of project `project`, the user's too, as a viewer that connects hears of
    /// them, with the file of each finished one.
    pub fn viewer_downloads(&self, project: &str) -> Vec<ServerMessage> {
        locked(&self.registry)
            .downloads
            .values()
            .filter(|started| started.project == project)
            .map(|started| ServerMessage::Download {
                download: started.download.clone(),
                path: started.shown.clone().or_else(|| self.file_of(started)),
                project: started.project.clone(),
            })
            .collect()
    }

    /// The file a finished download of project `project` wrote, named by its guid: in the
    /// profile's downloads, or in its incognito context's own directory.
    pub fn download(&self, guid: &str, project: &str) -> Option<(Download, PathBuf)> {
        self.download_where(guid, project, |_| true)
    }

    /// [`Self::download`] when the agent may see it.
    pub fn agent_download(&self, guid: &str, project: &str) -> Option<(Download, PathBuf)> {
        self.download_where(guid, project, |started| started.agents)
    }

    fn download_where(
        &self,
        guid: &str,
        project: &str,
        seen: impl FnOnce(&Started) -> bool,
    ) -> Option<(Download, PathBuf)> {
        locked(&self.registry)
            .downloads
            .get(guid)
            .filter(|started| started.project == project && seen(started))
            .and_then(|started| Some((started.download.clone(), self.file_of(started)?)))
    }

    /// Links finished download `file` into the folder of project `project`, where it appears for
    /// Caudra's viewers, and says where.
    fn show(&self, file: &Path, download: &Download, project: &str) -> Option<PathBuf> {
        let link = shown::link_path(&self.files.shown, project, &download.guid, &download.name)?;
        match shown::link(file, &link) {
            Ok(()) => Some(link),
            Err(error) => {
                tracing::warn!(%error, guid = download.guid, project, "a download could not appear in its project's folder");
                None
            }
        }
    }

    /// The file a download wrote, once it finished: in the profile's downloads, or in its
    /// incognito context's own directory.
    fn file_of(&self, started: &Started) -> Option<PathBuf> {
        if started.download.state != DownloadState::Completed {
            return None;
        }
        let guid = &started.download.guid;
        Some(match &started.context {
            TabContext::Default => self.files.downloads.join(guid),
            TabContext::Incognito(context) => self.files.incognito.join(context).join(guid),
        })
    }

    /// Takes page `id` out of the tab list, and out of the list for good when `hide`. Its
    /// incognito context goes once no page is left in it, and the captures still recording it
    /// are cancelled.
    fn forget(&self, id: &str, hide: bool) {
        let (removed, emptied) = {
            let mut registry = locked(&self.registry);
            if hide {
                registry.hidden.insert(id.to_owned());
            }
            let removed = registry.remove(id).map(|tab| {
                if let Some(policy) = tab.policy() {
                    registry.leave(tab.targets().map(str::to_owned), policy);
                }
                (tab.id, tab.session, tab.children)
            });
            (removed, registry.leave_context(id))
        };
        let removed = removed.map(|(tab, session, children)| {
            for child in children.keys() {
                self.cdp.unsubscribe(child);
            }
            self.cdp.unsubscribe(&session);
            self.cdp.notify(
                "Target.detachFromTarget",
                json!({ "sessionId": session }),
                None,
            );
            tab
        });
        if let Some(context) = emptied {
            self.dispose_context(&context);
        }
        self.holds_changed(removed.is_some());
        if let Some(tab) = removed {
            self.captures.closed(&tab);
            self.publish_tabs();
        }
    }

    /// Keeps the pages of browser context `id` out of the tab list, from before the first opens.
    pub(crate) fn hide_context(&self, id: &str) {
        locked(&self.registry)
            .contexts
            .insert(id.to_owned(), ContextUse::Hidden);
    }

    /// Forgets browser context `id`, which the caller disposed: a page that still shows up in a
    /// context the registry does not know never becomes a tab.
    pub(crate) fn retire_context(&self, id: &str) {
        locked(&self.registry).contexts.remove(id);
    }

    /// A new incognito context, whose pages are tabs and download into a directory of its own.
    async fn incognito_context(&self) -> Result<String, BrowserError> {
        let created = self
            .cdp
            .call(
                "Target.createBrowserContext",
                json!({ "disposeOnDetach": false }),
                None,
            )
            .await?;
        let context = created["browserContextId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol(NO_CONTEXT.to_owned()))?
            .to_owned();
        locked(&self.registry)
            .contexts
            .insert(context.clone(), ContextUse::Incognito { pages: 0 });
        if let Err(error) = self.download_apart(&context).await {
            self.dispose_context(&context);
            return Err(error);
        }
        Ok(context)
    }

    /// Sends what incognito context `context`'s pages download to its own directory.
    async fn download_apart(&self, context: &str) -> Result<(), BrowserError> {
        let directory = self.files.incognito.join(context);
        fs::create_dir_all(&directory).map_err(|error| BrowserError::Launch(error.to_string()))?;
        self.cdp
            .call(
                "Browser.setDownloadBehavior",
                json!({ "behavior": ALLOW_AND_NAME, "browserContextId": context, "downloadPath": directory, "eventsEnabled": true }),
                None,
            )
            .await?;
        Ok(())
    }

    /// Disposes incognito context `id`, which closes its pages and forgets their cookies, then
    /// deletes what they downloaded and captured.
    fn dispose_context(&self, id: &str) {
        self.captures.context_gone(id);
        let deleted = {
            let mut registry = locked(&self.registry);
            registry.contexts.remove(id);
            let incognito = TabContext::Incognito(id.to_owned());
            registry
                .downloads
                .extract_if(|_, started| started.context == incognito)
                .map(|(_, started)| started)
                .collect::<Vec<_>>()
        };
        for mut started in deleted {
            if let Some(link) = &started.shown
                && let Err(error) = shown::unlink(link)
            {
                tracing::warn!(%error, context = id, "could not delete an incognito download's link");
            }
            started.download.state = DownloadState::Deleted;
            self.publish(ServerMessage::Download {
                download: started.download,
                path: None,
                project: started.project,
            });
        }
        let cdp = Arc::clone(&self.cdp);
        let (context, directory) = (id.to_owned(), self.files.incognito.join(id));
        tokio::spawn(async move {
            let _ = cdp
                .call(
                    "Target.disposeBrowserContext",
                    json!({ "browserContextId": context }),
                    None,
                )
                .await;
            if let Err(error) = remove_directory(&directory) {
                tracing::warn!(%error, context, "could not delete what an incognito context downloaded");
            }
        });
    }

    /// Writes one cookie, `Storage.setCookies` parameters, into the profile's own context,
    /// never an incognito one. Its value never reaches the log.
    pub(crate) async fn set_cookie(&self, cookie: Value) -> Result<(), BrowserError> {
        self.cdp
            .call("Storage.setCookies", json!({ "cookies": [cookie] }), None)
            .await?;
        Ok(())
    }

    /// The domain and name of each cookie in the profile's own context.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub async fn cookie_names(&self) -> Result<Vec<(String, String)>, BrowserError> {
        let reply = self.cdp.call("Storage.getCookies", json!({}), None).await?;
        Ok(reply["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|cookie| {
                let field = |name: &str| cookie[name].as_str().unwrap_or_default().to_owned();
                (field("domain"), field("name"))
            })
            .collect())
    }

    /// The ids of the browser contexts Chromium holds besides the profile's own.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub async fn browser_contexts(&self) -> Result<Vec<String>, BrowserError> {
        let reply = self
            .cdp
            .call("Target.getBrowserContexts", json!({}), None)
            .await?;
        Ok(reply["browserContextIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect())
    }

    /// Opens a page as a client of the browser's own would, outside [`Self::open`] and with no
    /// opener.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub async fn open_unowned(&self) -> Result<String, BrowserError> {
        let created = self
            .cdp
            .call(
                "Target.createTarget",
                json!({ "url": BLANK, "newWindow": true }),
                None,
            )
            .await?;
        Ok(target_id(&created).to_owned())
    }

    /// Whether Chromium still holds page `id`, a tab or not.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub async fn holds_page(&self, id: &str) -> Result<bool, BrowserError> {
        let targets = self.cdp.call("Target.getTargets", json!({}), None).await?;
        Ok(targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|info| target_id(info) == id))
    }

    /// Makes page `info` a tab of its owner's project. One without an owner closes, once no `open`
    /// under way can turn out to have created it.
    async fn adopt(self: &Arc<Self>, info: &Value) -> Result<(), BrowserError> {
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
        let (sender, mut events) = mpsc::unbounded_channel();
        let children = sender.downgrade();
        self.cdp.subscribe_with(&session, sender);
        if !locked(&self.registry).claims.contains_key(&id) {
            drop(self.creating.write().await);
        }
        let adopted = {
            let mut registry = locked(&self.registry);
            let context = registry.context_of(info);
            match context.zip(registry.claims.remove(&id)) {
                Some((context, claim)) => {
                    let Claim {
                        project,
                        owner,
                        name,
                        policy,
                    } = claim;
                    let name = name.unwrap_or_else(|| self.names.reserve([]));
                    if !registry.active.contains_key(&project) {
                        registry.activate(&project, &name);
                    }
                    let mut tab =
                        Tab::new(name, &id, session.clone(), project, context, owner, info);
                    tab.policy = policy;
                    registry.tabs.push(tab);
                    true
                }
                None => false,
            }
        };
        if !adopted {
            let hidden = locked(&self.registry).context_of(info).is_none();
            match hidden {
                true => self.release(&id),
                false => self.turn_away(&id),
            }
            self.cdp.unsubscribe(&session);
            self.cdp.notify(
                "Target.detachFromTarget",
                json!({ "sessionId": session }),
                None,
            );
            return Ok(());
        }
        let watcher = Arc::clone(self);
        let tab = id.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                watcher.on_tab_event(&tab, &event, &children);
            }
        });
        self.cdp
            .notify(NETWORK_ENABLE, network::enable_params(), Some(&session));
        self.sync_sockets(&id);
        self.sync_interception(&id).await;
        self.cdp
            .call(AUTO_ATTACH, child::auto_attach(true), Some(&session))
            .await?;
        self.release(&id);
        self.identify(&session).await?;
        let session = Some(session.as_str());
        for method in TAB_DOMAINS {
            self.cdp.call(method, json!({}), session).await?;
        }
        for (method, params) in [
            (
                "Debugger.enable",
                json!({ "maxScriptsCacheSize": MAX_SCRIPTS_CACHE }),
            ),
            ("Debugger.setBreakpointsActive", json!({ "active": false })),
            ("Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
            (INTERCEPT_FILE_CHOOSER, json!({ "enabled": true })),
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
            (
                "Runtime.addBinding",
                json!({ "name": COSMETIC_BINDING, "executionContextName": COSMETIC_WORLD }),
            ),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": COSMETIC_SCRIPT, "worldName": COSMETIC_WORLD, "runImmediately": true }),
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

    /// Takes in `event` of tab `id`'s session or of one of its children's, which subscribe with
    /// `children`.
    fn on_tab_event(
        self: &Arc<Self>,
        id: &str,
        event: &Value,
        children: &WeakUnboundedSender<Event>,
    ) {
        let params = &event["params"];
        let method = event["method"].as_str().unwrap_or_default();
        let from = event["sessionId"].as_str().unwrap_or_default();
        match method {
            REQUEST_PAUSED => return self.on_paused(id, from, params),
            HANDED_BACK => {
                self.with_tab(id, |tab| {
                    if params["handback"].as_u64() == Some(tab.handbacks)
                        && tab.owner != Owner::User
                    {
                        tab.network_held = false;
                    }
                });
                return;
            }
            ATTACHED => return self.on_attached(id, from, params, children),
            DETACHED => return self.on_detached(id, params),
            _ => {}
        }
        let mut cosmetic = None;
        let mut tabs_changed = false;
        let mut fetch_favicon = None;
        let mut message = None;
        let mut stacks = None;
        let mut resume = None;
        {
            let mut registry = locked(&self.registry);
            let Some(tab) = registry.tab_mut(id) else {
                return;
            };
            if from != tab.session && method != FILE_CHOOSER_OPENED {
                if let Some(kind) = tab.children.get(from).map(|child| child.kind)
                    && method.starts_with(NETWORK_EVENTS)
                {
                    tab.on_network(method, params, Some((kind, from)));
                }
                return;
            }
            tab.sources.on_event(method, params);
            if tab.pause.on_event(method, params) {
                resume = Some(tab.session.clone());
            }
            if method.starts_with(NETWORK_EVENTS) {
                tab.on_network(method, params, None);
            }
            match method {
                "Page.frameStartedLoading" | "Page.frameStoppedLoading"
                    if params["frameId"].as_str() == Some(id) =>
                {
                    tab.loading = method == "Page.frameStartedLoading";
                    tab.navigations += u64::from(tab.loading);
                    if !tab.loading
                        && let Some(abandoned) = tab.arriving.take()
                    {
                        tab.blocked.append(abandoned.blocked);
                    }
                    fetch_favicon = (!tab.loading).then_some(tab.navigations);
                    tabs_changed = true;
                }
                "Page.frameAttached" => {
                    if let Some(frame) = params["frameId"].as_str() {
                        tab.frames.insert(frame.to_owned());
                    }
                }
                "Page.frameDetached" => {
                    if let Some(frame) = params["frameId"].as_str() {
                        tab.frames.remove(frame);
                    }
                }
                "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                    tab.favicon = None;
                    tab.loader = params["frame"]["loaderId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    if let Some(url) = params["frame"]["url"].as_str() {
                        url.clone_into(&mut tab.url);
                    }
                    let blocked = tab
                        .arriving
                        .take_if(|arriving| arriving.url == tab.url)
                        .map(|arrived| arrived.blocked)
                        .unwrap_or_default();
                    tabs_changed = tab.blocked.count > 0 || blocked.count > 0;
                    tab.blocked = blocked;
                    tab.read_frames.clear();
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
                NETWORK_SENT => {
                    stacks = tab
                        .sources
                        .stacks_for(params, id)
                        .map(|on| (tab.session.clone(), on));
                }
                "Page.javascriptDialogOpening" => {
                    tab.dialog = Some(Dialog {
                        id: DIALOGS.fetch_add(1, Ordering::Relaxed) + 1,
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
                FILE_CHOOSER_OPENED => {
                    tab.file_chooser = Some(FileChooser {
                        mode: params["mode"].as_str().unwrap_or_default().to_owned(),
                        session: from.to_owned(),
                        backend_node_id: params["backendNodeId"].as_i64().unwrap_or_default(),
                    });
                    tabs_changed = true;
                }
                "Runtime.bindingCalled" if params["name"] == PICKER_BINDING => {
                    message = params["payload"]
                        .as_str()
                        .and_then(|payload| serde_json::from_str::<Picker>(payload).ok())
                        .map(|picker| ServerMessage::Picker {
                            tab: tab.id.clone(),
                            picker,
                        });
                }
                "Runtime.bindingCalled" if params["name"] == TITLE_BINDING => {
                    let title = params["payload"].as_str().unwrap_or_default();
                    tabs_changed = tab.title != title;
                    tab.title = title.to_owned();
                }
                "Runtime.bindingCalled" if params["name"] == COSMETIC_BINDING => {
                    cosmetic = params["payload"].as_str().map(|payload| {
                        (
                            tab.session.clone(),
                            params["executionContextId"].clone(),
                            payload.to_owned(),
                        )
                    });
                }
                "Runtime.bindingCalled" if params["name"] == SELECTION_BINDING => {
                    message = Some(ServerMessage::Selection {
                        tab: tab.id.clone(),
                        text: params["payload"].as_str().unwrap_or_default().to_owned(),
                    });
                }
                _ => {}
            }
        }
        if let Some(session) = resume {
            self.cdp.notify(RESUME_SCRIPT, json!({}), Some(&session));
        }
        if tabs_changed {
            self.publish_tabs();
        }
        if let Some(message) = message {
            self.publish(message);
        }
        if let Some((session, context, payload)) = cosmetic {
            self.answer_cosmetic(&session, &context, &payload);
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

    /// Takes in the target that Chromium attached, paused, to session `parent` of tab `id`, as
    /// `params` describe it. A dedicated worker or frame of another site becomes the tab's, and
    /// [`Self::prepare_child`] readies it before it runs. Any other, such as a service worker that
    /// the browser shares across tabs, runs on without the tab, as does one whose tab went.
    fn on_attached(
        self: &Arc<Self>,
        id: &str,
        parent: &str,
        params: &Value,
        children: &WeakUnboundedSender<Event>,
    ) {
        let Some(child) = params["sessionId"].as_str() else {
            return;
        };
        let kept = ChildKind::of(&params["targetInfo"]).filter(|kind| {
            let mut registry = locked(&self.registry);
            let (Some(tab), Some(sender)) = (registry.tab_mut(id), children.upgrade()) else {
                return false;
            };
            self.cdp.subscribe_with(child, sender);
            let parent = parent.to_owned();
            tab.children.insert(
                child.to_owned(),
                TabChild {
                    kind: *kind,
                    target: target_id(&params["targetInfo"]).to_owned(),
                    parent,
                    enforced: Enforced::default(),
                },
            );
            true
        });
        match kept {
            Some(kind) => {
                let browser = Arc::clone(self);
                let (id, child) = (id.to_owned(), child.to_owned());
                tokio::spawn(async move { browser.prepare_child(&id, &child, kind).await });
            }
            None => self.let_go(Some(parent.to_owned()), child.to_owned()),
        }
    }

    /// Lets the target that Chromium attached, paused, as session `child` to session `parent`, or
    /// to the browser's own, run on without that session.
    fn let_go(&self, parent: Option<String>, child: String) {
        let cdp = Arc::clone(&self.cdp);
        // A service worker detached before its resume lands waits on, and its page with it.
        tokio::spawn(async move {
            let _ = cdp.call(RESUME, json!({}), Some(&child)).await;
            cdp.notify(DETACH, json!({ "sessionId": child }), parent.as_deref());
        });
    }

    /// Readies worker or frame `child` of tab `id`, which waits for it: holds it to the tab's
    /// policies, records its requests, and attaches what it starts in turn. Then it runs, whatever
    /// failed, so no page waits on it.
    async fn prepare_child(&self, id: &str, child: &str, kind: ChildKind) {
        let session = Some(child);
        self.cdp
            .notify(NETWORK_ENABLE, network::enable_params(), session);
        if kind == ChildKind::Frame {
            // Without it, an upload button in the frame opens a native dialog on this machine.
            self.cdp.notify("Page.enable", json!({}), session);
            self.cdp
                .notify(INTERCEPT_FILE_CHOOSER, json!({ "enabled": true }), session);
        }
        self.sync_sockets(id);
        if kind == ChildKind::Frame {
            self.sync_interception(id).await;
        }
        if let Err(error) = self
            .cdp
            .call(AUTO_ATTACH, child::auto_attach(true), session)
            .await
        {
            tracing::debug!(%error, tab = id, ?kind, "a tab's worker or frame runs without all it should record");
        }
        self.cdp.notify(RESUME, json!({}), session);
    }

    /// Forgets the worker or frame of tab `id` whose session `params` names, which went, and
    /// those it started, which went with it.
    fn on_detached(&self, id: &str, params: &Value) {
        let Some(child) = params["sessionId"].as_str() else {
            return;
        };
        let mut gone = vec![child.to_owned()];
        let mut registry = locked(&self.registry);
        if let Some(tab) = registry.tab_mut(id) {
            let mut at = 0;
            while let Some(parent) = gone.get(at).cloned() {
                let started: Vec<String> = tab
                    .children
                    .iter()
                    .filter(|(_, child)| child.parent == parent)
                    .map(|(session, _)| session.clone())
                    .collect();
                gone.extend(started);
                at += 1;
            }
            let left: Vec<String> = tab
                .children
                .extract_if(|session, _| gone.contains(session))
                .map(|(_, child)| child.target)
                .collect();
            if let Some(policy) = tab.policy().cloned() {
                registry.leave(left, &policy);
            }
        }
        drop(registry);
        for session in &gone {
            self.cdp.unsubscribe(session);
        }
    }

    /// What the policies of tab `id` say to request `params`: the tab's own, then the profile's
    /// filters. `None` once the tab is gone. They decide without the registry, which every tab
    /// waits for, since a policy may read the session database.
    fn verdict(&self, id: &str, params: &Value) -> Option<Verdict> {
        let filters = self.filters.borrow().clone();
        let (own, target, page) = self.with_tab(id, |tab| {
            let page = tab.page_of(params).to_owned();
            (tab.policy().cloned(), tab.target.clone(), page)
        })?;
        let policies = own.as_deref().into_iter().chain(
            filters
                .as_deref()
                .map(|engine| engine as &dyn RequestPolicy),
        );
        Some(policy::decide(
            policies,
            &Paused::of(params, &target, &page),
        ))
    }

    /// Fails request `params`, which session `from` of `tab` paused, since a policy blocks it for
    /// `reason`.
    fn block(
        self: &Arc<Self>,
        tab: &mut Tab,
        from: &str,
        params: &Value,
        reason: Cow<'static, str>,
    ) {
        let request = Paused::of(params, &tab.target, tab.page_of(params));
        tracing::debug!(tab = tab.id, url = request.url, %reason, "blocked a request");
        let navigation = request.navigation;
        let blocked = BlockedRequest {
            url: request.url.chars().take(MAX_BLOCKED_URL_CHARS).collect(),
            resource: request.resource.to_owned(),
            reason: reason.into_owned(),
        };
        self.cdp.notify(
            FAIL_REQUEST,
            json!({ "requestId": params["requestId"], "errorReason": BLOCKED_BY_CLIENT }),
            Some(from),
        );
        if navigation {
            tab.stopped = Some(blocked.reason.clone());
        }
        if let Some(network_id) = params["networkId"].as_str() {
            tab.network
                .mark(network_id, Mark::Blocked(blocked.reason.clone()));
        }
        match tab
            .arriving
            .as_mut()
            .filter(|arriving| arriving.asks(params))
        {
            Some(arriving) => arriving.blocked.push(blocked),
            None => tab.blocked.push(blocked),
        }
        self.tell_blocked_soon();
    }

    /// Lets page `id` run, now that its own session holds it to its owner's policy or it is no
    /// tab.
    fn release(&self, id: &str) {
        if let Some(Some(paused_by)) = locked(&self.registry).held.remove(id) {
            self.let_go(None, paused_by);
        }
    }

    /// Closes page `id`, which has no owner or whose owner's policy does not hold it. Then lets it
    /// go, since a page that never runs keeps its opener waiting for good.
    fn turn_away(&self, id: &str) {
        {
            let mut registry = locked(&self.registry);
            if !registry.held.contains_key(id) {
                return;
            }
            registry.closing.insert(id.to_owned());
        }
        tracing::info!(target = id, "closed a page that is no project's tab");
        self.cdp
            .notify("Target.closeTarget", json!({ "targetId": id }), None);
        self.release(id);
    }

    /// Answers request `params` that tab `id` paused on its session or a frame's, `from`, exactly
    /// once: fails it when a policy blocks it; else does what the agent's newest route that
    /// matches it does; else lets it go on. What a tab gone meanwhile still asks for pauses for the
    /// browser next.
    fn on_paused(self: &Arc<Self>, id: &str, from: &str, params: &Value) {
        let verdict = self.verdict(id, params);
        let mut registry = locked(&self.registry);
        let Some(tab) = registry.tab_mut(id) else {
            return;
        };
        if let Some(Verdict::Block(reason)) = verdict {
            return self.block(tab, from, params, reason);
        }
        let request = Paused::of(params, &tab.target, &tab.url);
        if request.navigation {
            tab.arriving = Some(Arriving::at(request.url));
        }
        let network_id = params["networkId"].as_str();
        let request_id = &params["requestId"];
        let request = &params["request"];
        let Some(applied) = tab.routes.apply(
            request["url"].as_str().unwrap_or_default(),
            request["method"].as_str().unwrap_or_default(),
            request_id,
        ) else {
            self.cdp.notify(
                CONTINUE_REQUEST,
                json!({ "requestId": request_id }),
                Some(from),
            );
            return;
        };
        tracing::debug!(tab = id, route = applied.route, "routed a request");
        if let Some(network_id) = network_id {
            tab.network.mark(network_id, applied.mark);
        }
        match applied.answer {
            Answer::Now(method, answer) => self.cdp.notify(method, answer, Some(from)),
            Answer::Later(delay) => {
                let request = request_id.as_str().unwrap_or_default().to_owned();
                self.hold_back(tab, from, request, applied.route, delay);
            }
        }
        drop(registry);
        if applied.spent {
            self.sync_interception_soon(id);
        }
        if applied.counted {
            self.publish_tabs();
        }
    }

    /// Holds request `request` that `tab`'s session `session` paused back for `delay`, as route
    /// `route` asks, then lets it go on unless someone else did: removing the route or closing the
    /// tab lets it go at once, and a tab gone takes its requests with it.
    fn hold_back(
        self: &Arc<Self>,
        tab: &mut Tab,
        session: &str,
        request: String,
        route: String,
        delay: Duration,
    ) {
        let (wake, woken) = oneshot::channel();
        let delayed = Delayed {
            route,
            session: session.to_owned(),
            _wake: wake,
        };
        tab.delays.insert(request.clone(), delayed);
        let browser = Arc::clone(self);
        let id = tab.id.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = time::sleep(delay) => {}
                _ = woken => {}
                () = browser.cdp.closed().cancelled() => return,
            }
            browser.let_delayed_go(&id, &request);
        });
    }

    /// Lets request `request` that a delay route held back on tab `id` go on, unless it went on
    /// already. The tab's interception may narrow once nothing is held back any more.
    fn let_delayed_go(self: &Arc<Self>, id: &str, request: &str) {
        let resync = {
            let mut registry = locked(&self.registry);
            let Some(tab) = registry.tab_mut(id) else {
                return;
            };
            let Some(delayed) = tab.delays.remove(request) else {
                return;
            };
            self.cdp.notify(
                CONTINUE_REQUEST,
                json!({ "requestId": request }),
                Some(&delayed.session),
            );
            tab.delays.is_empty()
        };
        if resync {
            self.sync_interception_soon(id);
        }
    }

    /// [`Self::sync_interception`] on a task of its own, for a caller that cannot wait.
    fn sync_interception_soon(self: &Arc<Self>, id: &str) {
        let browser = Arc::clone(self);
        let id = id.to_owned();
        tokio::spawn(async move { browser.sync_interception(&id).await });
    }

    /// Publishes the tabs [`BLOCKED_TELL_AFTER`] from now, unless that is under way.
    fn tell_blocked_soon(self: &Arc<Self>) {
        if self.blocked_due.swap(true, Ordering::AcqRel) {
            return;
        }
        let browser = Arc::clone(self);
        tokio::spawn(async move {
            time::sleep(BLOCKED_TELL_AFTER).await;
            browser.blocked_due.store(false, Ordering::Release);
            browser.publish_tabs();
        });
    }

    /// Answers the cosmetic script's report `payload` in execution context `context` of the
    /// tab's session `session`.
    fn answer_cosmetic(&self, session: &str, context: &Value, payload: &str) {
        let engine = self.filters.borrow().clone();
        if let Some(expression) = cosmetic_answer(engine.as_deref(), payload) {
            self.cdp.notify(
                "Runtime.evaluate",
                json!({ "expression": expression, "contextId": context }),
                Some(session),
            );
        }
    }

    /// Pauses tab `id`'s requests where its policies and the agent's routes need them: every
    /// request while a policy holds them, the profile's filters or the tab's own, else the URLs
    /// its routes match, and none otherwise. A tab with a policy of its own keeps its interception
    /// while the user controls it, though the policy then blocks nothing. While a delay route
    /// holds requests back the tab keeps pausing, since `Fetch.disable` would let them go at once.
    /// A session that Chromium could not change is changed by the next sync.
    async fn sync_interception(&self, id: &str) {
        let Some(order) = self.with_tab(id, |tab| Arc::clone(&tab.interception_order)) else {
            return;
        };
        let _ordered = order.lock().await;
        let filtering = self.filters.borrow().is_some();
        let change = self
            .with_tab(id, |tab| {
                let wanted = match filtering || tab.policy.is_some() {
                    true => vec![PATTERN.to_owned()],
                    false => tab.routes.patterns(),
                };
                let holding = wanted.is_empty() && !tab.delays.is_empty();
                (!holding).then(|| {
                    let sessions: Vec<String> = tab
                        .sessions()
                        .filter(|(_, kind, enforced)| {
                            *kind == ChildKind::Frame && enforced.interception != wanted
                        })
                        .map(|(session, ..)| session.to_owned())
                        .collect();
                    (sessions, wanted)
                })
            })
            .flatten();
        let Some((sessions, wanted)) = change else {
            return;
        };
        let (method, params) = interception_call(&wanted);
        for session in sessions {
            if let Err(error) = self.cdp.call(method, params.clone(), Some(&session)).await {
                tracing::debug!(%error, tab = id, method, "could not change what a tab intercepts");
                continue;
            }
            self.with_tab(id, |tab| {
                if let Some((.., enforced)) = tab.sessions().find(|(known, ..)| *known == session) {
                    enforced.interception.clone_from(&wanted);
                }
            });
        }
    }

    /// While a policy of its own holds tab `id`, takes [`NO_SOCKETS`] from its documents and
    /// dedicated workers, and sends the documents' requests past their service worker. The
    /// documents it loads once none does have both again. It waits for no page, which may be stuck:
    /// a session runs the script before anything sent to it later.
    fn sync_sockets(&self, id: &str) {
        self.with_tab(id, |tab| {
            let held = tab.policy().is_some();
            for (session, kind, enforced) in tab.sessions() {
                match (enforced.no_sockets.take(), held) {
                    (None, true) => {
                        enforced.no_sockets = Some(self.take_sockets(session, kind));
                    }
                    (Some(taken), false) if kind == ChildKind::Frame => {
                        self.give_sockets_back(session, taken);
                    }
                    (unchanged, _) => enforced.no_sockets = unchanged,
                }
            }
        });
    }

    /// Runs [`NO_SOCKETS`] in the documents of frame session `session` now and as each loads, whose
    /// requests go past the service worker from then on, or in its worker.
    fn take_sockets(&self, session: &str, kind: ChildKind) -> Reply {
        let session = Some(session);
        match kind {
            ChildKind::Frame => {
                self.cdp
                    .notify(BYPASS_SERVICE_WORKER, json!({ "bypass": true }), session);
                self.cdp.notify("Page.enable", json!({}), session);
                self.cdp.ask(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": NO_SOCKETS, "runImmediately": true }),
                    session,
                )
            }
            ChildKind::Worker => self.cdp.ask(
                "Runtime.evaluate",
                json!({ "expression": NO_SOCKETS }),
                session,
            ),
        }
    }

    /// Leaves the documents session `session` loads their service worker, and stops running the
    /// script that `taken` names in them.
    fn give_sockets_back(&self, session: &str, taken: Reply) {
        self.cdp.notify(
            BYPASS_SERVICE_WORKER,
            json!({ "bypass": false }),
            Some(session),
        );
        let cdp = Arc::clone(&self.cdp);
        let session = session.to_owned();
        tokio::spawn(async move {
            if let Ok(Ok(script)) = taken.await {
                cdp.notify(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({ "identifier": script["identifier"] }),
                    Some(&session),
                );
            }
        });
    }

    /// Follows the profile's filters to every tab as they change, until the browser closes.
    async fn intercept_as_filters_change(self: Arc<Self>) {
        let mut filters = self.filters.clone();
        loop {
            tokio::select! {
                changed = filters.changed() => if changed.is_err() { break },
                () = self.cdp.closed().cancelled() => break,
            }
            let tabs: Vec<String> = locked(&self.registry)
                .tabs
                .iter()
                .map(|tab| tab.id.clone())
                .collect();
            for tab in tabs {
                self.sync_interception(&tab).await;
            }
        }
    }

    /// Holds the requests of tab `id` and of the popups it opens to `policy` too, before the
    /// profile's filters, or to the filters alone with `None`.
    pub(crate) async fn hold_to(
        &self,
        id: &str,
        policy: Option<Arc<dyn RequestPolicy>>,
    ) -> Result<(), BrowserError> {
        let limited = policy.is_some();
        if limited {
            // What a page from before asks for pauses for the browser too, but only once the
            // page's own session enables this after it, which `sync_interception` does.
            self.pausing
                .get_or_try_init(|| async {
                    let (method, every_request) = interception_call(&[PATTERN.to_owned()]);
                    self.cdp.call(method, every_request, None).await?;
                    let mut pages = child::auto_attach(true);
                    pages["filter"] = json!([{ "type": PAGE_TYPE }, { "exclude": true }]);
                    self.cdp.call(AUTO_ATTACH, pages, None).await.map(drop)
                })
                .await?;
        }
        let before = self
            .with_tab(id, |tab| mem::replace(&mut tab.policy, policy))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        if limited || before.is_some() {
            self.sync_sockets(id);
            self.sync_interception(id).await;
        }
        Ok(())
    }

    /// Why the policy tab `id` is held to now blocks `url`, `None` when it does not.
    pub(crate) fn refusal(&self, id: &str, url: &str) -> Option<String> {
        let policy = self.with_tab(id, |tab| tab.policy().cloned()).flatten()?;
        policy::refusal(&*policy, url)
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

    /// Opens `url` in a new window of its own, owned by `owner`, as project `project`'s active
    /// tab named as `naming` says, and answers with its name. An `incognito` tab gets a context
    /// of its own, which goes when its last tab closes.
    pub async fn open(
        self: &Arc<Self>,
        url: &str,
        owner: Owner,
        project: &str,
        incognito: bool,
        naming: Naming<'_>,
    ) -> Result<String, BrowserError> {
        let id = self
            .open_blank(url, owner, project, incognito, naming)
            .await?;
        if url != BLANK {
            self.navigate(&id, url).await?;
        }
        Ok(id)
    }

    /// Opens `tab` again, in its project, under the name and the policy it had.
    pub(crate) async fn reopen(self: &Arc<Self>, tab: &Reopen) -> Result<(), BrowserError> {
        let naming = Naming::Kept(tab.name.clone());
        let id = self
            .open_blank(&tab.url, tab.owner, &tab.project, false, naming)
            .await?;
        self.hold_to(&id, tab.policy.clone()).await?;
        if tab.url != BLANK {
            self.navigate(&id, &tab.url).await?;
        }
        Ok(())
    }

    /// [`Self::open`] short of loading `url`, which only names the tab: the blank tab's name.
    pub(crate) async fn open_blank(
        self: &Arc<Self>,
        url: &str,
        owner: Owner,
        project: &str,
        incognito: bool,
        naming: Naming<'_>,
    ) -> Result<String, BrowserError> {
        let name = match naming {
            Naming::Words => self.names.reserve([]),
            Naming::Agent(name) => {
                let page = names::label_of(&normalize_url(url));
                self.names.reserve(name.into_iter().chain(page.as_deref()))
            }
            Naming::Kept(name) => name,
        };
        let context = match incognito {
            true => Some(self.incognito_context().await?),
            false => None,
        };
        let opened = self.new_tab(context.as_deref(), project, owner, name).await;
        if let (Err(_), Some(context)) = (&opened, &context) {
            self.dispose_context(context);
        }
        let id = opened?;
        locked(&self.registry).activate(project, &id);
        self.publish_tabs();
        self.sync_window(&id).await;
        Ok(id)
    }

    /// A blank tab `name` of project `project` owned by `owner` in a new window, in browser
    /// context `context` or the profile's own, once the registry holds it: its name.
    async fn new_tab(
        &self,
        context: Option<&str>,
        project: &str,
        owner: Owner,
        name: String,
    ) -> Result<String, BrowserError> {
        let mut adopted = self.adopted.subscribe();
        let mut params = json!({ "url": BLANK, "newWindow": true });
        if let Some(context) = context {
            params["browserContextId"] = json!(context);
        }
        let never_ready = format!("tab {name} never became ready");
        let target = self
            .create_page(params, |registry, target| {
                let claim = Claim {
                    project: project.to_owned(),
                    owner,
                    name: Some(name),
                    policy: None,
                };
                registry.claims.insert(target.to_owned(), claim);
            })
            .await?;
        let ready = async {
            loop {
                if let Some((true, name)) =
                    self.with_tab(&target, |tab| (tab.ready, tab.id.clone()))
                {
                    return Some(name);
                }
                if adopted.changed().await.is_err() {
                    return self.with_tab(&target, |tab| tab.id.clone());
                }
            }
        };
        time::timeout(READY_WAIT, ready)
            .await
            .ok()
            .flatten()
            .ok_or(BrowserError::Launch(never_ready))
    }

    /// A page in a background window of the profile's own context that is never a tab, such as
    /// the one DevTools files are read through.
    pub(crate) async fn hidden_page(&self, url: &str) -> Result<String, BrowserError> {
        let params = json!({ "url": url, "newWindow": true, "background": true });
        self.create_page(params, |registry, id| {
            registry.hidden.insert(id.to_owned());
        })
        .await
    }

    /// Creates a page with `Target.createTarget` `params`, which [`Self::adopt`] takes for nobody's
    /// only after `place` said what it is.
    async fn create_page(
        &self,
        params: Value,
        place: impl FnOnce(&mut Registry, &str),
    ) -> Result<String, BrowserError> {
        let _creating = self.creating.read().await;
        let created = self.cdp.call("Target.createTarget", params, None).await?;
        let target = target_id(&created);
        place(&mut locked(&self.registry), target);
        Ok(target.to_owned())
    }

    /// Loads `url` in tab `id`. A page that asks before it unloads holds the navigation in a
    /// dialog, which comes back instead of waiting for an answer, as does one open already.
    pub async fn navigate(&self, id: &str, url: &str) -> Result<Option<Dialog>, BrowserError> {
        let session = self.session_of(id)?;
        let url = normalize_url(url);
        let call = async {
            if let Some(on) = self
                .with_tab(id, |tab| {
                    tab.stopped = None;
                    tab.sources.stacks_at(&url)
                })
                .flatten()
            {
                self.record_stacks(id, on).await;
            }
            self.cdp
                .call("Page.navigate", json!({ "url": url }), Some(&session))
                .await
        };
        let reply = match self.settle(id, call).await? {
            Settled::Dialog(dialog) => return Ok(Some(dialog)),
            Settled::Done(reply) => reply,
        };
        match reply["errorText"].as_str() {
            Some(error) if !error.is_empty() => {
                let stopped = self.with_tab(id, |tab| tab.stopped.take()).flatten();
                let reason = stopped.as_deref().unwrap_or(error);
                Err(BrowserError::Refused(format!(
                    "could not open {url}: {reason}"
                )))
            }
            _ => Ok(None),
        }
    }

    /// Goes one step back or forward in tab `id`'s history, or answers with the dialog that holds
    /// it, as [`Browser::navigate`] does.
    pub async fn history_step(
        &self,
        id: &str,
        forward: bool,
    ) -> Result<Option<Dialog>, BrowserError> {
        let session = self.session_of(id)?;
        let step = async {
            let history = self
                .cdp
                .call("Page.getNavigationHistory", json!({}), Some(&session))
                .await?;
            let current = history["currentIndex"].as_u64().unwrap_or_default();
            let target = match forward {
                true => current.checked_add(1),
                false => current.checked_sub(1),
            };
            let Some(entry) = target.and_then(|index| history["entries"].get(index as usize))
            else {
                return Ok(());
            };
            self.cdp
                .call(
                    "Page.navigateToHistoryEntry",
                    json!({ "entryId": entry["id"] }),
                    Some(&session),
                )
                .await
                .map(drop)
        };
        Ok(self.settle(id, step).await?.dialog())
    }

    /// Calls `method` on tab `id`'s page, or answers with the dialog that holds it, as
    /// [`Browser::navigate`] does.
    pub async fn page_call(&self, id: &str, method: &str) -> Result<Option<Dialog>, BrowserError> {
        let session = self.session_of(id)?;
        let call = self.cdp.call(method, json!({}), Some(&session));
        Ok(self.settle(id, call).await?.dialog())
    }

    /// Closes tab `id`, clearing what the agent emulated on it first: CPU throttling outlives the
    /// tab in a renderer process other tabs share.
    pub async fn close_tab(&self, id: &str) -> Result<(), BrowserError> {
        let target = self.target_of(id)?;
        if let Some(emulated) = self.take_emulation(id) {
            emulated.undo(&self.cdp).await;
        }
        self.with_tab(id, |tab| tab.release_delays(&self.cdp, |_| true));
        self.cdp
            .call("Target.closeTarget", json!({ "targetId": target }), None)
            .await?;
        Ok(())
    }

    /// Chromium's id of tab `id`'s page.
    pub(crate) fn target_of(&self, id: &str) -> Result<String, BrowserError> {
        self.with_tab(id, |tab| tab.target.clone())
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))
    }

    /// Closes every tab of project `project`, and waits up to [`CLOSE_WAIT`] for Chromium to
    /// tell they are gone, so what lists the browser's tabs next no longer holds them.
    pub async fn close_project_tabs(&self, project: &str) {
        let mut events = self.events.subscribe();
        let tabs: Vec<String> = locked(&self.registry)
            .project_tabs(project)
            .map(|tab| tab.id.clone())
            .collect();
        for tab in &tabs {
            if let Err(error) = self.close_tab(tab).await {
                tracing::warn!(%error, tab, project, "could not close a tab");
            }
        }
        let gone = async {
            while tabs
                .iter()
                .any(|tab| locked(&self.registry).tab(tab).is_some())
            {
                if let Err(broadcast::error::RecvError::Closed) = events.recv().await {
                    break;
                }
            }
        };
        if time::timeout(CLOSE_WAIT, gone).await.is_err() {
            tracing::warn!(project, "Chromium did not close the project's tabs in time");
        }
    }

    pub fn set_active(&self, id: &str) {
        let changed = {
            let mut registry = locked(&self.registry);
            match registry
                .tab(id)
                .map(|tab| (tab.project.clone(), tab.id.clone()))
            {
                Some((project, name)) => registry.activate(&project, &name),
                None => false,
            }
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
        let paths = self.staged(files)?;
        let chosen = self
            .cdp
            .call(
                "DOM.setFileInputFiles",
                json!({ "files": paths, "backendNodeId": chooser.backend_node_id }),
                Some(&chooser.session),
            )
            .await;
        self.publish_tabs();
        chosen.map(|_| ()).map_err(BrowserError::from)
    }

    /// Writes `files` into a directory of their own under the uploads directory, where Chromium
    /// reads them from.
    pub(crate) fn staged(&self, files: &[UploadFile]) -> Result<Vec<PathBuf>, BrowserError> {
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
        Ok(paths)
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
    /// until the dialog closes, so waiting for its reply alone would hang. Nothing of `call` runs
    /// when a dialog is open already, as Chromium would hold it until the dialog closed.
    pub(crate) async fn settle<T, E>(
        &self,
        id: &str,
        call: impl Future<Output = Result<T, E>>,
    ) -> Result<Settled<T>, BrowserError>
    where
        BrowserError: From<E>,
    {
        tokio::select! {
            biased;
            dialog = self.dialog_opens(id) => Ok(Settled::Dialog(dialog)),
            reply = call => Ok(Settled::Done(reply?)),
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
        self.with_tab(id, |tab| tab.network.loaded(url)).flatten()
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
        let (tab, target) = self
            .with_tab(id, |tab| (tab.id.clone(), tab.target.clone()))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        let attached = self
            .cdp
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
                None,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        *locked(&self.registry)
            .watchers
            .entry(target.clone())
            .or_default() += 1;
        let viewer = ViewerSession {
            events: self.cdp.subscribe(&session),
            browser: Arc::clone(self),
            tab,
            target,
            session,
        };
        self.sync_window(&viewer.target).await;
        viewer.call("Page.bringToFront", json!({})).await?;
        self.set_active(&viewer.tab);
        Ok(viewer)
    }

    /// Keeps tab `id`'s window rendering while the guard lasts, as a viewer's session does, so a
    /// measurement of the page sees what drawing it costs and when it painted.
    pub(crate) async fn rendered(self: &Arc<Self>, id: &str) -> Result<Rendered, BrowserError> {
        let target = self.target_of(id)?;
        *locked(&self.registry)
            .watchers
            .entry(target.clone())
            .or_default() += 1;
        let rendered = Rendered {
            browser: Arc::clone(self),
            target,
        };
        self.sync_window(&rendered.target).await;
        Ok(rendered)
    }

    /// Counts one watcher of page `target` less, and minimizes its window once nobody watches.
    fn unwatch(self: &Arc<Self>, target: &str) {
        if let Some(count) = locked(&self.registry).watchers.get_mut(target) {
            *count = count.saturating_sub(1);
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let browser = Arc::clone(self);
            let target = target.to_owned();
            runtime.spawn(async move { browser.sync_window(&target).await });
        }
    }

    /// Every tab has a window of its own, `normal` while a viewer of any kind watches one of its
    /// tabs and `minimized` otherwise: a visible headless window renders at full rate whether
    /// anyone looks or not, and a minimized one sends no screencast frames. Popups share their
    /// opener's window. `page` is a tab or a page that is none, such as the DevTools reader.
    pub(crate) async fn sync_window(&self, page: &str) {
        let (target, watched) = {
            let registry = locked(&self.registry);
            let target = registry
                .tab(page)
                .map_or_else(|| page.to_owned(), |tab| tab.target.clone());
            let watched: Vec<String> = registry
                .watchers
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(target, _)| target.clone())
                .collect();
            (target, watched)
        };
        let Some(window) = self.window_of(&target).await else {
            return;
        };
        let mut visible = watched.contains(&target);
        for other in watched.iter().filter(|other| **other != target) {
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

    async fn window_of(&self, target: &str) -> Option<i64> {
        self.cdp
            .call(
                "Browser.getWindowForTarget",
                json!({ "targetId": target }),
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

impl<T> Settled<T> {
    fn dialog(self) -> Option<Dialog> {
        match self {
            Self::Done(_) => None,
            Self::Dialog(dialog) => Some(dialog),
        }
    }
}

/// A viewer's own flattened CDP session on one tab. Dropping it detaches the session and stops
/// counting the viewer as watching.
pub struct ViewerSession {
    browser: Arc<Browser>,
    tab: String,
    target: String,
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

    /// Chromium's id of the tab's page, which its main frame shares.
    pub(crate) fn target(&self) -> &str {
        &self.target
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
        browser.cdp.unsubscribe(&self.session);
        browser.cdp.notify(
            "Target.detachFromTarget",
            json!({ "sessionId": self.session }),
            None,
        );
        browser.unwatch(&self.target);
    }
}

/// A tab's window kept rendering by [`Browser::rendered`] until dropped.
pub(crate) struct Rendered {
    browser: Arc<Browser>,
    target: String,
}

impl Drop for Rendered {
    fn drop(&mut self) {
        self.browser.unwatch(&self.target);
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

/// The `Fetch` call that pauses a session's requests at `patterns`, or at none.
fn interception_call(patterns: &[String]) -> (&'static str, Value) {
    if patterns.is_empty() {
        return ("Fetch.disable", json!({}));
    }
    let patterns: Vec<Value> = patterns
        .iter()
        .map(|pattern| json!({ "urlPattern": pattern, "requestStage": REQUEST_STAGE }))
        .collect();
    ("Fetch.enable", json!({ "patterns": patterns }))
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

/// Removes `directory` and everything in it. Nothing there is nothing to do.
pub(crate) fn remove_directory(directory: &Path) -> io::Result<()> {
    match fs::remove_dir_all(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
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
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::pin::pin;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::sync::{OnceCell, RwLock as AsyncRwLock, broadcast, mpsc, watch};
    use tokio::time;

    use super::{
        APPROVAL_ASKED, Approval, BLANK, Browser, Claim, ContextUse, Enforced, Files, LEFT_KEPT,
        MAX_ENDED_HOLDS, NETWORK_ENABLE, Owner, REQUEST_PAUSED, Registry, Reopen, Tab, TabChild,
        TabContext, locked, normalize_url, upload_name,
    };
    use crate::BrowserError;
    use crate::approval::Gate;
    use crate::capture::{Captures, DEFAULT_QUOTA};
    use crate::cdp::Cdp;
    use crate::child::{ATTACHED, ChildKind, RESUME};
    use crate::discover::Flavor;
    use crate::hold::{Held, PageMark, Resolution, USED_MEANWHILE};
    use crate::names::TabNames;
    use crate::observe::Op;
    use crate::perform::Action;
    use crate::policy::{DOCUMENT, Paused, Verdict};
    use crate::routes::{CONTINUE_REQUEST, Effect, FAIL_REQUEST, Route};

    const PROJECT: &str = "p1";
    const TAB: &str = "t1";
    const RUN: &str = "brn_sign-up";
    const OTHER_RUN: &str = "brn_check-prices";
    const WAITER: &str = "s1";
    const OTHER_SESSION: &str = "s2";
    const REASON: &str = "solve the check";
    const PAGE: &str = "https://example.com/";
    const NEXT_PAGE: &str = "https://next.example/news";
    const NEXT_ORIGIN: &str = "https://next.example/";
    const OLD_AD: &str = "https://ads.example/old.js";
    const NEXT_AD: &str = "https://ads.example/next.js";
    const SCRIPT: &str = "Script";
    const BLOCKED: &str = "blocked by a filter";
    const PAUSE_REQUESTS: &str = "Fetch.enable";
    const CLOSE_PAGE: &str = "Target.closeTarget";
    const POPUP: &str = "popup";
    const FRAME: &str = "frame-session";
    const PAUSED_BY: &str = "paused-by-session";
    const A_WHILE: Duration = Duration::from_secs(5);
    const INCOGNITO_CONTEXT: &str = "c1";
    const DEFAULT_CONTEXT: &str = "c0";
    const OTHER_CONTEXT: &str = "c2";

    /// The target of the tab named `id`.
    fn target(id: &str) -> String {
        format!("TARGET-{id}")
    }

    fn tab(id: &str, project: &str, context: TabContext) -> Tab {
        Tab::new(
            id.to_owned(),
            &target(id),
            String::new(),
            project.to_owned(),
            context,
            Owner::Agent,
            &json!({ "url": PAGE }),
        )
    }

    /// [`TAB`], held to a policy.
    fn policed() -> Tab {
        let mut policed = tab(TAB, PROJECT, TabContext::Default);
        policed.policy = Some(Arc::new(|_: &Paused<'_>| Verdict::Allow));
        policed
    }

    fn claim() -> Claim {
        Claim {
            project: PROJECT.to_owned(),
            owner: Owner::Agent,
            name: None,
            policy: None,
        }
    }

    /// A browser that has `tabs` and speaks to no Chromium, and what it sends.
    fn browser(tabs: Vec<Tab>) -> (Arc<Browser>, mpsc::UnboundedReceiver<String>) {
        let (cdp, sent) = Cdp::fake();
        let browser = Browser {
            cdp,
            registry: Mutex::new(Registry {
                tabs,
                default_context: Some(DEFAULT_CONTEXT.to_owned()),
                ..Registry::default()
            }),
            events: broadcast::Sender::new(1),
            adopted: watch::Sender::new(0),
            creating: AsyncRwLock::default(),
            files: Files {
                downloads: PathBuf::new(),
                uploads: PathBuf::new(),
                incognito: PathBuf::new(),
                shown: PathBuf::new(),
                captures: PathBuf::new(),
            },
            flavor: Flavor::Full,
            process: Mutex::default(),
            filters: watch::channel(None).1,
            blocked_due: AtomicBool::new(false),
            pausing: OnceCell::new(),
            holds: watch::Sender::new(0),
            names: TabNames::default(),
            user_agent: Value::Null,
            captures: Arc::new(Captures::new(PathBuf::new(), DEFAULT_QUOTA)),
        };
        (Arc::new(browser), sent)
    }

    async fn next(sent: &mut mpsc::UnboundedReceiver<String>) -> Value {
        serde_json::from_str(&sent.recv().await.unwrap()).unwrap()
    }

    /// Chromium tells of page `id` at `url`, which page `opener` opened.
    fn created(id: &str, url: &str, opener: Option<&str>) -> Value {
        json!({ "method": "Target.targetCreated", "params": { "targetInfo": {
            "targetId": target(id),
            "type": "page",
            "url": url,
            "browserContextId": DEFAULT_CONTEXT,
            "openerId": opener.map(target),
        } } })
    }

    /// Page `id` asks for its document on the browser's own session.
    fn asks_for_its_document(id: &str) -> Value {
        json!({ "method": REQUEST_PAUSED, "params": { "requestId": id, "frameId": target(id) } })
    }

    /// How often a sync of what tab [`TAB`] intercepts asks Chromium to pause its requests, each
    /// time answered with `answer`.
    async fn asked_to_pause(
        browser: &Browser,
        sent: &mut mpsc::UnboundedReceiver<String>,
        answer: Value,
    ) -> usize {
        let mut asked = 0;
        let mut syncing = pin!(browser.sync_interception(TAB));
        loop {
            tokio::select! {
                () = &mut syncing => return asked,
                message = next(sent) => {
                    if message["method"] == PAUSE_REQUESTS {
                        asked += 1;
                        let mut answer = answer.clone();
                        answer["id"] = message["id"].clone();
                        browser.cdp.receive(&answer);
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_tab_whose_requests_chromium_did_not_pause_is_asked_for_again() {
        let (browser, mut sent) = browser(vec![policed()]);
        let refused = json!({ "error": { "message": REASON } });
        let paused = json!({ "result": {} });

        let first = asked_to_pause(&browser, &mut sent, refused).await;
        let second = asked_to_pause(&browser, &mut sent, paused.clone()).await;
        let third = asked_to_pause(&browser, &mut sent, paused).await;

        assert_eq!((first, second, third), (1, 1, 0));
    }

    /// Chromium never says how the requests of tab `changing` pause.
    #[test_case(policed(), POPUP ; "in_another_tab")]
    #[test_case(tab(TAB, PROJECT, TabContext::Default), TAB ; "in_a_tab_without_a_policy")]
    #[tokio::test(start_paused = true)]
    async fn an_action_does_not_wait_while_interception_changes(acted_on: Tab, changing: &str) {
        let other = tab(POPUP, PROJECT, TabContext::Default);
        let (browser, mut sent) = browser(vec![acted_on, other]);
        let route = Route::new(PAGE.to_owned(), None, Effect::Block, None).unwrap();
        browser
            .with_tab(changing, |tab| tab.routes.add(route))
            .unwrap()
            .unwrap();
        let mut syncing = pin!(browser.sync_interception(changing));
        tokio::select! {
            () = &mut syncing => panic!("Chromium said how the requests pause"),
            asked = next(&mut sent) => assert_eq!(asked["method"], PAUSE_REQUESTS),
        }

        let held = time::timeout(A_WHILE, browser.hold_to(TAB, None)).await;

        assert_eq!(held.unwrap(), Ok(()));
    }

    /// The session of tab [`TAB`] tells of `method`.
    fn tells(browser: &Arc<Browser>, method: &str, params: Value) {
        let (children, _) = mpsc::unbounded_channel();
        let event = json!({ "method": method, "params": params });
        browser.on_tab_event(&target(TAB), &event, &children.downgrade());
    }

    fn asks_for(browser: &Arc<Browser>, url: &str, resource: &str, referrer: &str) {
        let params = json!({
            "requestId": url,
            "frameId": target(TAB),
            "resourceType": resource,
            "request": { "url": url, "method": "GET", "headers": { "Referer": referrer } },
        });
        tells(browser, REQUEST_PAUSED, params);
    }

    fn shows(browser: &Arc<Browser>, url: &str) {
        tells(
            browser,
            "Page.frameNavigated",
            json!({ "frame": { "url": url } }),
        );
    }

    /// A browser whose tab [`TAB`] blocks every script, and the pages it asked about them for.
    fn blocking_scripts() -> (Arc<Browser>, Arc<Mutex<Vec<String>>>) {
        let mut blocking = tab(TAB, PROJECT, TabContext::Default);
        let pages = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&pages);
        blocking.policy = Some(Arc::new(move |request: &Paused<'_>| {
            if request.resource != SCRIPT {
                return Verdict::Allow;
            }
            locked(&noted).push(request.page.to_owned());
            Verdict::Block(BLOCKED.into())
        }));
        (browser(vec![blocking]).0, pages)
    }

    fn blocked(browser: &Browser) -> Vec<String> {
        let requests = browser.blocked_requests(TAB);
        requests.into_iter().map(|request| request.url).collect()
    }

    #[test_case(NEXT_PAGE ; "to_its_own_site")]
    #[test_case(NEXT_ORIGIN ; "to_another_site")]
    #[tokio::test]
    async fn what_a_page_asks_for_before_the_tab_shows_it_counts_for_that_page(referrer: &str) {
        let (browser, pages) = blocking_scripts();
        asks_for(&browser, OLD_AD, SCRIPT, PAGE);
        asks_for(&browser, NEXT_PAGE, DOCUMENT, PAGE);
        asks_for(&browser, NEXT_AD, SCRIPT, referrer);
        assert_eq!(blocked(&browser), [OLD_AD]);

        shows(&browser, NEXT_PAGE);

        assert_eq!(blocked(&browser), [NEXT_AD]);
        assert_eq!(*locked(&pages), [PAGE, NEXT_PAGE]);
        assert_eq!(browser.with_tab(TAB, |tab| tab.blocked.count), Some(1));
    }

    #[tokio::test]
    async fn a_navigation_that_shows_no_page_keeps_what_the_tab_blocked() {
        let (browser, _) = blocking_scripts();
        asks_for(&browser, OLD_AD, SCRIPT, PAGE);
        asks_for(&browser, NEXT_PAGE, DOCUMENT, PAGE);
        asks_for(&browser, NEXT_AD, SCRIPT, NEXT_ORIGIN);

        tells(
            &browser,
            "Page.frameStoppedLoading",
            json!({ "frameId": target(TAB) }),
        );

        assert_eq!(blocked(&browser), [OLD_AD, NEXT_AD]);
    }

    /// It may read the session database, which every tab would wait for.
    #[tokio::test]
    async fn a_policy_decides_while_the_other_tabs_go_on() {
        let (browser, _sent) = browser(vec![policed()]);
        let went_on = Arc::new(Mutex::new(Vec::new()));
        let (deciding, noted) = (Arc::downgrade(&browser), Arc::clone(&went_on));
        browser.with_tab(TAB, |tab| {
            tab.policy = Some(Arc::new(move |_: &Paused<'_>| {
                let free = deciding.upgrade().unwrap().registry.try_lock().is_ok();
                locked(&noted).push(free);
                Verdict::Allow
            }));
        });
        let mut asking = asks_for_its_document(TAB);
        asking["params"]["request"] = json!({ "url": PAGE });

        browser.on_paused(TAB, "", &asking["params"]);
        browser.on_browser_event(&asking);
        browser.refusal(TAB, PAGE);

        assert_eq!(*locked(&went_on), [true; 3]);
    }

    #[test]
    fn only_a_projects_own_profile_tabs_open_again_after_a_crash() {
        let registry = Registry {
            tabs: vec![
                tab("kept", PROJECT, TabContext::Default),
                tab(
                    "incognito",
                    PROJECT,
                    TabContext::Incognito(INCOGNITO_CONTEXT.to_owned()),
                ),
            ],
            ..Registry::default()
        };

        let reopened: Vec<(String, String, Owner, String)> = registry
            .reopen_list()
            .into_iter()
            .map(
                |Reopen {
                     url,
                     owner,
                     project,
                     name,
                     ..
                 }| (project, url, owner, name),
            )
            .collect();

        assert_eq!(
            reopened,
            [(
                PROJECT.to_owned(),
                PAGE.to_owned(),
                Owner::Agent,
                "kept".to_owned()
            )]
        );
    }

    #[test_case(None, Some(DEFAULT_CONTEXT), None ; "before_the_default_is_known")]
    #[test_case(Some(DEFAULT_CONTEXT), None, None ; "a_page_without_a_context")]
    #[test_case(Some(DEFAULT_CONTEXT), Some(OTHER_CONTEXT), None ; "a_context_nobody_made")]
    #[test_case(Some(DEFAULT_CONTEXT), Some(DEFAULT_CONTEXT), Some(TabContext::Default) ; "the_profiles_own")]
    fn a_page_is_a_default_tab_only_in_the_known_default_context(
        default: Option<&str>,
        context: Option<&str>,
        expected: Option<TabContext>,
    ) {
        let registry = Registry {
            default_context: default.map(str::to_owned),
            ..Registry::default()
        };
        let mut info = json!({ "targetId": "t1", "type": "page" });
        if let Some(context) = context {
            info["browserContextId"] = json!(context);
        }

        assert_eq!(registry.context_of(&info), expected);
    }

    #[test]
    fn an_emptied_incognito_context_is_forgotten_and_adopts_no_late_page() {
        let mut registry = Registry::default();
        registry.contexts.insert(
            INCOGNITO_CONTEXT.to_owned(),
            ContextUse::Incognito { pages: 0 },
        );
        let info = json!({ "targetId": "t1", "browserContextId": INCOGNITO_CONTEXT });
        registry.join_context(&info);

        let emptied = registry.leave_context("t1");

        assert_eq!(emptied.as_deref(), Some(INCOGNITO_CONTEXT));
        assert!(registry.contexts.is_empty());
        assert_eq!(registry.context_of(&info), None);
    }

    /// Chromium loads a page without an opener at once, whatever holds it.
    #[tokio::test]
    async fn a_page_with_an_address_and_no_owner_closes_at_once_and_loads_no_document() {
        let (browser, mut sent) = browser(Vec::new());
        let _opening = browser.creating.read().await;

        browser.on_browser_event(&created(POPUP, PAGE, None));
        browser.on_browser_event(&asks_for_its_document(POPUP));
        browser.on_browser_event(&asks_for_its_document(TAB));

        for method in [CLOSE_PAGE, FAIL_REQUEST, CONTINUE_REQUEST] {
            assert_eq!(next(&mut sent).await["method"], method);
        }
    }

    #[test_case(Some(claim()), NETWORK_ENABLE ; "a_page_it_created_becomes_a_tab")]
    #[test_case(None, CLOSE_PAGE ; "any_other_closes")]
    #[tokio::test(start_paused = true)]
    async fn a_blank_page_without_an_owner_waits_for_the_open_under_way(
        claimed: Option<Claim>,
        then: &str,
    ) {
        let adopted = claimed.is_some();
        let (browser, mut sent) = browser(Vec::new());
        let opening = browser.creating.read().await;
        browser.on_browser_event(&created(TAB, BLANK, None));
        let attaching = next(&mut sent).await;
        browser
            .cdp
            .receive(&json!({ "id": attaching["id"], "result": {} }));
        let meanwhile = time::timeout(A_WHILE, sent.recv()).await;

        if let Some(claim) = claimed {
            locked(&browser.registry).claims.insert(target(TAB), claim);
        }
        drop(opening);

        assert!(meanwhile.is_err(), "{meanwhile:?}");
        assert_eq!(next(&mut sent).await["method"], then);
        assert_eq!(browser.has_tab(&target(TAB)), adopted);
    }

    #[tokio::test]
    async fn a_popup_keeps_its_openers_policy_when_the_opener_closes_at_once() {
        let (browser, _sent) = browser(vec![policed()]);

        browser.on_browser_event(&created(POPUP, "", Some(TAB)));
        browser.on_browser_event(
            &json!({ "method": "Target.targetDestroyed", "params": { "targetId": target(TAB) } }),
        );

        let registry = locked(&browser.registry);
        let claim = registry.claims.get(&target(POPUP)).unwrap();
        assert_eq!(claim.project, PROJECT);
        assert!(claim.policy.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_that_left_is_forgotten_after_a_while() {
        let mut later = policed();
        later.target = target(POPUP);
        let (browser, _sent) = browser(vec![policed(), later]);

        browser.forget(&target(TAB), false);
        time::advance(LEFT_KEPT + A_WHILE).await;
        browser.forget(&target(POPUP), false);

        let registry = locked(&browser.registry);
        let left: Vec<&str> = registry.left.iter().map(|left| &*left.target).collect();
        assert_eq!(left, [target(POPUP)]);
    }

    /// A popup that never runs keeps its opener waiting, and one that runs first loads its page.
    #[tokio::test]
    async fn a_popup_nothing_could_hold_to_its_policy_closes_before_it_runs() {
        let (browser, mut sent) = browser(vec![policed()]);
        browser.on_browser_event(&created(POPUP, "", Some(TAB)));
        browser.on_browser_event(&json!({ "method": ATTACHED, "params": {
            "sessionId": PAUSED_BY,
            "waitingForDebugger": true,
            "targetInfo": { "targetId": target(POPUP) },
        } }));

        let attaching = next(&mut sent).await;
        browser
            .cdp
            .receive(&json!({ "id": attaching["id"], "error": { "message": REASON } }));

        let (closing, resuming) = (next(&mut sent).await, next(&mut sent).await);
        assert_eq!(closing["method"], CLOSE_PAGE);
        assert_eq!(closing["params"]["targetId"], target(POPUP));
        assert_eq!(resuming["method"], RESUME);
        assert_eq!(resuming["sessionId"], PAUSED_BY);
    }

    /// A busy renderer leaves what the session asks of it unanswered.
    #[tokio::test(start_paused = true)]
    async fn a_frame_whose_renderer_is_busy_is_held_to_the_policy_before_it_runs() {
        let mut held = policed();
        let frame = TabChild {
            kind: ChildKind::Frame,
            target: target(FRAME),
            parent: String::new(),
            enforced: Enforced::default(),
        };
        held.children.insert(FRAME.to_owned(), frame);
        let (browser, mut sent) = browser(vec![held]);
        let answering = async {
            let mut asked = Vec::new();
            loop {
                let message = next(&mut sent).await;
                if message["method"] == PAUSE_REQUESTS {
                    browser
                        .cdp
                        .receive(&json!({ "id": message["id"], "result": {} }));
                }
                if message["sessionId"] != FRAME {
                    continue;
                }
                if message["method"] == RESUME {
                    return asked;
                }
                asked.push(message["method"].clone());
            }
        };

        let (asked, ()) = tokio::join!(
            answering,
            browser.prepare_child(TAB, FRAME, ChildKind::Frame)
        );

        assert!(asked.contains(&json!(PAUSE_REQUESTS)), "{asked:?}");
    }

    #[test]
    fn a_tab_answers_to_its_name_and_its_target_and_goes_with_either() {
        let mut registry = Registry {
            tabs: vec![tab(TAB, PROJECT, TabContext::Default)],
            ..Registry::default()
        };
        registry.activate(PROJECT, TAB);

        let by_target = registry.tab(&target(TAB)).map(|tab| tab.id.clone());
        let removed = registry.remove(&target(TAB));

        assert_eq!(by_target.as_deref(), Some(TAB));
        assert!(removed.is_some());
        assert!(registry.active.is_empty());
    }

    #[test_case("opener", Some(PROJECT) ; "a_projects_tab")]
    #[test_case("adopting", Some(PROJECT) ; "a_page_not_adopted_yet")]
    #[test_case("unknown", None ; "a_page_nobody_owns")]
    fn a_popup_belongs_to_its_openers_project(opener: &str, expected: Option<&str>) {
        let registry = Registry {
            tabs: vec![tab("opener", PROJECT, TabContext::Default)],
            claims: HashMap::from([(target("adopting"), claim())]),
            ..Registry::default()
        };

        let popups = registry.opener_claim(&target(opener));

        assert_eq!(popups.map(|claim| claim.project).as_deref(), expected);
    }

    fn driven(owner: Owner) -> Tab {
        let mut driven = tab(TAB, PROJECT, TabContext::Default);
        driven.owner = owner;
        driven.last_agent_session = Some(WAITER.to_owned());
        driven.codrive.start(RUN.to_owned(), "goal", None).unwrap();
        driven
    }

    #[test_case(Owner::Agent, Some(WAITER) ; "an_agent_tab_waits_for_its_session")]
    #[test_case(Owner::Unclaimed, None ; "an_unclaimed_tab_waits_for_nobody")]
    fn taking_a_tab_over_binds_the_agents_session_to_it(owner: Owner, waiter: Option<&str>) {
        let mut taken = driven(owner);

        taken.take(None);

        assert_eq!(taken.owner, Owner::User);
        let hold = taken.pending_hold();
        assert_eq!(hold.map(|hold| hold.waiter.as_str()), waiter);
        assert!(hold.is_none_or(|hold| hold.run.as_deref() == Some(RUN)));
    }

    #[test]
    fn taking_a_held_tab_again_keeps_its_hold() {
        let mut taken = driven(Owner::Agent);
        taken.take(Some(REASON.to_owned()));

        taken.take(None);

        assert_eq!(
            taken.pending_hold().and_then(|hold| hold.reason.as_deref()),
            Some(REASON)
        );
    }

    #[test_case(Some(WAITER), None, BrowserError::UserHolds ; "the_waiter_is_told_to_wait")]
    #[test_case(Some(OTHER_SESSION), None, |held: Held| BrowserError::UserControls(held.tab) ; "another_session_is_told_to_use_another_tab")]
    #[test_case(None, None, |held: Held| BrowserError::UserUses(held.tab) ; "no_session_is_told_to_ask_the_user")]
    #[test_case(Some(WAITER), Some(Resolution::Stopped), |held: Held| BrowserError::UserControls(held.tab) ; "the_waiter_the_user_stopped")]
    fn a_held_tab_refuses_each_session_as_it_relates_to_the_hold(
        session: Option<&str>,
        resolution: Option<Resolution>,
        refusal: fn(Held) -> BrowserError,
    ) {
        let mut taken = driven(Owner::Agent);
        taken.take(None);
        let hold = taken.holds[0].id.clone();
        if let Some(resolution) = resolution {
            taken.resolve_hold(resolution);
        }

        let held = Held {
            tab: TAB.to_owned(),
            hold,
        };
        assert_eq!(taken.held_refusal(session), refusal(held));
    }

    #[test_case(Some(WAITER), false ; "the_waiter_forgets_it")]
    #[test_case(Some(OTHER_SESSION), true ; "another_session_cannot")]
    fn a_forgotten_wait_leaves_the_tab_the_users_with_nobody_waiting(
        session: Option<&str>,
        still_waits: bool,
    ) {
        let mut taken = driven(Owner::Agent);
        taken.take(None);
        let hold = taken.holds[0].id.clone();

        taken.forget_wait(&hold, session);

        assert_eq!(taken.owner, Owner::User);
        assert_eq!(taken.held_for(Some(WAITER)).is_some(), still_waits);
    }

    #[test]
    fn a_hold_ends_once() {
        let mut taken = driven(Owner::Agent);
        taken.take(None);

        let stopped = taken.resolve_hold(Resolution::Stopped);
        let again = taken.resolve_hold(Resolution::HandedBack {
            note: None,
            after: PageMark::of(PAGE, ""),
        });

        assert!(stopped && !again);
        assert_eq!(
            taken.holds.last().and_then(|hold| hold.resolution.clone()),
            Some(Resolution::Stopped)
        );
    }

    /// The user hands the tab back, which goes to its waiter's agent.
    fn handed_back(tab: &mut Tab) {
        tab.resolve_hold(Resolution::HandedBack {
            note: None,
            after: PageMark::of(PAGE, ""),
        });
        tab.owner = Owner::Agent;
    }

    #[test]
    fn a_takeover_after_a_hand_back_keeps_the_ending_its_waiter_has_not_heard() {
        let mut taken = driven(Owner::Agent);
        taken.take(None);
        handed_back(&mut taken);

        taken.take(None);

        let [first, second] = taken.holds.as_slice() else {
            panic!("{:?}", taken.holds);
        };
        assert_ne!(first.id, second.id);
        assert!(!first.pending() && second.pending());
        assert_eq!(
            taken.held_for(Some(WAITER)).map(|held| held.hold),
            Some(second.id.clone())
        );
    }

    #[test]
    fn a_tab_keeps_few_ended_holds() {
        let mut taken = driven(Owner::Agent);
        for _ in 0..MAX_ENDED_HOLDS + 2 {
            taken.take(None);
            handed_back(&mut taken);
        }

        assert_eq!(taken.holds.len(), MAX_ENDED_HOLDS + 1);
    }

    #[test_case(false, Ok(()) ; "untouched")]
    #[test_case(true, Err(BrowserError::Refused(USED_MEANWHILE.to_owned())) ; "taken_and_handed_back")]
    fn a_read_the_user_overtook_never_reaches_the_agent(
        taken_meanwhile: bool,
        expected: Result<(), BrowserError>,
    ) {
        let mut read = driven(Owner::Agent);
        let takeovers = read.readable(Some(WAITER)).unwrap();

        if taken_meanwhile {
            read.take(None);
            handed_back(&mut read);
        }

        assert_eq!(read.kept(Some(WAITER), takeovers), expected);
    }

    #[test]
    fn a_read_of_a_tab_the_user_still_holds_is_refused_as_held() {
        let mut read = driven(Owner::Agent);
        let takeovers = read.readable(Some(WAITER)).unwrap();

        read.take(None);

        assert!(matches!(
            read.kept(Some(WAITER), takeovers),
            Err(BrowserError::UserHolds(_))
        ));
    }

    #[test]
    fn a_refused_run_start_leaves_the_tab_to_the_run_that_drives_it() {
        let mut driving = driven(Owner::Agent);

        let refused = driving.start_run(OTHER_RUN.to_owned(), REASON, Some(OTHER_SESSION));
        driving.take(None);

        assert!(refused.is_err());
        assert_eq!(driving.codrive.run_id(), Some(RUN));
        assert_eq!(
            driving.pending_hold().map(|hold| hold.waiter.as_str()),
            Some(WAITER)
        );
    }

    fn approval() -> Approval {
        let action = Action {
            op: Op::Press,
            element: None,
            guard: None,
            value: None,
            label: None,
            role: None,
            at: None,
            to: None,
        };
        let gate = Gate::Op {
            action: Box::new(action),
            subject: None,
        };
        Approval::new(WAITER, REASON, gate, 0)
    }

    #[test]
    fn a_tab_asks_for_one_approval_at_a_time_and_keeps_the_agent_off_meanwhile() {
        let mut asking = driven(Owner::Agent);
        asking.ask(approval()).unwrap();

        let second = asking.ask(approval());

        assert!(
            matches!(&second, Err(BrowserError::Refused(refusal)) if refusal.starts_with(APPROVAL_ASKED)),
            "{second:?}"
        );
        assert!(asking.usable().is_err());
        assert!(
            asking
                .start_run(OTHER_RUN.to_owned(), REASON, Some(WAITER))
                .is_err()
        );
    }

    #[test_case(Some(WAITER), true ; "the_waiter_withdraws_it")]
    #[test_case(Some(OTHER_SESSION), false ; "another_session_cannot")]
    fn a_withdrawn_approval_frees_the_tab(session: Option<&str>, freed: bool) {
        let mut asking = driven(Owner::Agent);
        let asked = approval();
        let id = asked.id.clone();
        asking.ask(asked).unwrap();

        asking.forget_wait(&id, session);

        assert_eq!(asking.usable().is_ok(), freed);
    }

    /// Another session that drove the tab last leaves the hold to the approval's waiter, and the
    /// hold goes by the approval's id, so a wait for either is the same wait.
    #[test]
    fn taking_over_an_approval_holds_the_tab_for_its_waiter_under_its_id() {
        let mut asking = driven(Owner::Agent);
        let asked = approval();
        let id = asked.id.clone();
        asking.ask(asked).unwrap();
        asking.last_agent_session = Some(OTHER_SESSION.to_owned());

        asking.take(None);

        let told = asking.approval_answer(&id, Some(WAITER)).unwrap().unwrap();
        assert_eq!(told.hold.as_deref(), Some(id.as_str()));
        assert_eq!(
            asking.held_for(Some(WAITER)).map(|held| held.hold),
            Some(id.clone())
        );
        assert!(asking.approvals.iter().all(|kept| kept.id != id));
        assert_eq!(asking.hold_answer(&id, Some(WAITER)), Ok(None));
    }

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
