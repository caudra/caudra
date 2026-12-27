//! When the server pushes: a session asks for permission or an answer, which
//! a plan choice also is, waits for a model provider that gives it none,
//! finishes its turn, or fails, and something waits in
//! the hub's inbox for the owner's review. It watches what the event streams
//! show of the server's own sessions and of each linked node's, and what the
//! inbox lists, and pushes to subscribed browsers and apps without an open
//! ACP socket.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future;
use std::ops::Not;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use caudra_browser::codrive::Waiting;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionName;
use caudra_terminal_host::status::{BlockKind, PaneState, StallCause};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::Receiver;
use tokio::sync::watch;
use tokio::task;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::answers::MobileRequest;
use super::ledger::{About, Ledger, Raised, Recipient, Stamp, Wait};
use super::live::{LIVE_BUDGET_BYTES, wake_at};
use super::notices::{self, AppNotice};
use super::quiet::{Collected, Digests, Verdict, verdict};
use super::reviews::{self, REVIEW_ID, Reviews};
use super::{Delivery, Live, Message, Registration, Timing, Topic, Urgency, WebPush};
use crate::acp_socket::Sockets;
use crate::auth::Principal;
use crate::browser::Browsers;
use crate::device_sessions::DeviceSessions;
use crate::devices::{DeviceId, Devices};
use crate::events::{StallTold, StatusFeed};
use crate::link::LinkHub;
use crate::node::SELF_NODE;
use crate::notification_policy::Completions;
use caudra_agent::permissions::safe_preview_text;

/// How long the push service keeps a message for a device that is offline.
pub(super) const KEEP_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// Each device gets at most this many asks in [`RATE_WINDOW`]; the rest
/// are dropped, as the app shows every session once opened.
pub(super) const ASK_BURST: usize = 6;
/// Each device gets at most this many finished turns, errors and digests
/// in [`RATE_WINDOW`], counted apart from asks, so they never hold one back.
pub(super) const ROUTINE_BURST: usize = 4;
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// How long a session rests with nothing running before its turn counts as
/// finished, so the run that delivers its last job's result, or a queued
/// prompt's, ends no turn early.
pub(super) const FINISH_GRACE: Duration = Duration::from_secs(2);
/// Tries of one push a throttled or failing push service gets.
const MAX_ATTEMPTS: u32 = 4;
/// The wait before the second try, doubled for each try after, when the
/// push service names none.
const FIRST_BACKOFF: Duration = Duration::from_secs(5);
/// Well inside the push payload limit with the JSON around it.
const MAX_TITLE_CHARS: usize = 200;
const COMPACT_CHARS: usize = 48;
const TITLE_ELLIPSIS: char = '…';
pub(super) const UNTITLED: &str = "Caudra session";
pub(super) const APP_URL_PREFIX: &str = "caudra://n/";
pub(super) const SESSION_SEGMENT: &str = "/s/";
pub(super) const PERMISSION_BODY: &str = "Asks for permission";
const QUESTION_BODY: &str = "Waits for your answer";
/// The phone home's label for a session whose plan waits, in `triage.ts`.
const PLAN_BODY: &str = "Plan ready for review";
const SECRET_BODY: &str = "Asks for a secret";
const PROVIDER_BODY: &str = "The model provider is not answering";
const QUOTA_BODY: &str = "No quota left";
pub(super) const FINISHED_BODY: &str = "Finished its turn";
const FAILED_BODY: &str = "Stopped with an error";
pub(super) const REVIEW_BODY: &str = "Waits for your review";
pub(super) const BROWSER_BODY: &str = "Waits for you in the browser";
const DESKTOP_BODY: &str = "Waits for you on a computer";
const APP_BODY: &str = "From an app";
/// One per device, so a newer digest replaces the one in the shade.
pub(super) const DIGEST_ID: &str = "digest";
pub(super) const DIGEST_URL: &str = "/";
/// What a digest's `alert` field names it.
pub(super) const DIGEST_ALERT: &str = "digest";
/// How many session titles a digest names before it counts the rest.
const DIGEST_TITLES: usize = 3;
const TITLE_SEPARATOR: &str = ", ";

/// What a push tells of a session, named in its `alert` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Alert {
    Permission,
    /// A question or a form.
    Question,
    /// A finished plan waits for the user to build it or change it.
    Plan,
    /// The agent's `request_secret` card waits for a token, key or password.
    Secret,
    /// The model provider keeps failing.
    Provider,
    /// The model provider has no quota left. The apps show it as they show a failing one.
    #[serde(rename(serialize = "provider"))]
    Quota,
    Finished,
    Failed,
    /// Something waits in the hub's inbox for the owner's review.
    Review,
    /// A run in the built-in browser stopped for the user, as for a human check.
    Browser,
    /// A run on a computer's desktop stopped for the user. The apps show it as they show a
    /// browser run's.
    #[serde(rename(serialize = "browser"))]
    Desktop,
    /// An app's trigger handler tells the user something.
    App,
}

impl Alert {
    /// What the move of a session from `before` to `now` tells its user. A
    /// session seen for the first time tells nothing, so a restart or a
    /// node linking again repeats no push. A turn ends from work or a wait:
    /// a session the server hosts goes back to idle, a terminal's pane
    /// tells it is done.
    pub(crate) fn of(before: Option<PaneState>, now: PaneState) -> Option<Self> {
        let before = before.filter(|&before| before != now)?;
        let turn_ended = matches!(before, PaneState::Working | PaneState::Blocked(_));
        match now {
            PaneState::Blocked(Some(BlockKind::Permission)) => Some(Self::Permission),
            PaneState::Blocked(Some(BlockKind::Question) | None) => Some(Self::Question),
            PaneState::Blocked(Some(BlockKind::Plan)) => Some(Self::Plan),
            PaneState::Blocked(Some(BlockKind::Secret)) => Some(Self::Secret),
            PaneState::Blocked(Some(BlockKind::Provider)) => Some(Self::Provider),
            PaneState::Done | PaneState::Idle if turn_ended => Some(Self::Finished),
            PaneState::Error if turn_ended => Some(Self::Failed),
            PaneState::Blocked(Some(BlockKind::Auth))
            | PaneState::Idle
            | PaneState::Working
            | PaneState::Done
            | PaneState::Error => None,
        }
    }

    /// The alert once the session's `stall` is known: which kind it is, and
    /// none for a stall its user was alerted of already. A terminal does not
    /// say what stalls it.
    fn of_stall(self, stall: StallTold) -> Option<Self> {
        match self {
            Self::Provider if stall.told => None,
            Self::Provider if stall.cause == Some(StallCause::Spent) => Some(Self::Quota),
            alert => Some(alert),
        }
    }

    pub(super) fn body(self) -> &'static str {
        match self {
            Self::Permission => PERMISSION_BODY,
            Self::Question => QUESTION_BODY,
            Self::Plan => PLAN_BODY,
            Self::Secret => SECRET_BODY,
            Self::Provider => PROVIDER_BODY,
            Self::Quota => QUOTA_BODY,
            Self::Finished => FINISHED_BODY,
            Self::Failed => FAILED_BODY,
            Self::Review => REVIEW_BODY,
            Self::Browser => BROWSER_BODY,
            Self::Desktop => DESKTOP_BODY,
            Self::App => APP_BODY,
        }
    }
}

/// What the app shows, and opens on a tap. A newer push of the same `id`
/// replaces the one the device shows.
#[derive(Serialize)]
pub(super) struct Payload {
    pub(super) id: String,
    #[serde(flatten)]
    pub(super) detail: Option<Value>,
    pub(super) title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    pub(super) body: Cow<'static, str>,
    pub(super) url: String,
    /// Shown without sound or a heads-up banner.
    #[serde(skip_serializing_if = "Not::not")]
    pub(super) quiet: bool,
    /// Orders the alert among those of the server, which the app fetches
    /// after the last it saw when it missed some.
    pub(super) seq: u64,
    /// When the alert was raised, in Unix seconds.
    pub(super) at: i64,
    pub(super) alert: Alert,
}

/// One alert that sums up the turns a device's digest collected, opening
/// the app's home.
#[derive(Serialize)]
struct DigestPayload {
    id: &'static str,
    title: String,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    names: Option<String>,
    url: &'static str,
    #[serde(skip_serializing_if = "Not::not")]
    quiet: bool,
    seq: u64,
    at: i64,
    alert: &'static str,
}

/// A push to one device, stamped and logged as its first try goes out,
/// whose every later try sends the same bytes.
struct Logged<'a> {
    ledger: &'a Ledger,
    to: Recipient<'a>,
    at: Timestamp,
    about: About,
    topic: Topic,
    sent: OnceLock<(Arc<[u8]>, bool)>,
}

impl Logged<'_> {
    /// The message of a try that goes out `quiet` or loud, or none when
    /// `quiet` is none, the delivery stopped, or a try already went out the
    /// other way.
    fn message(
        &self,
        quiet: Option<bool>,
        encode: impl FnOnce(&Stamp, bool) -> Result<Vec<u8>, serde_json::Error>,
    ) -> Option<Message<'_>> {
        let quiet = quiet?;
        let (payload, sent_quiet) = match self.sent.get() {
            Some(sent) => sent,
            None => {
                let payload =
                    self.ledger
                        .commit(&self.to, self.at, self.about.clone(), |stamp| {
                            encode(stamp, quiet)
                        })?;
                self.sent.get_or_init(|| (payload, quiet))
            }
        };
        (*sent_quiet == quiet).then(|| Message {
            payload: &payload[..],
            ttl: KEEP_FOR,
            topic: Some(self.topic.clone()),
            urgency: if quiet {
                Urgency::Normal
            } else {
                Urgency::High
            },
        })
    }
}

/// Which of a device's two rates a push counts against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Budget {
    Ask,
    Routine,
}

impl Budget {
    fn of(alert: Alert) -> Self {
        match alert {
            Alert::Permission
            | Alert::Question
            | Alert::Plan
            | Alert::Secret
            | Alert::Provider
            | Alert::Quota
            | Alert::Review
            | Alert::Browser
            | Alert::Desktop => Self::Ask,
            Alert::Finished | Alert::Failed | Alert::App => Self::Routine,
        }
    }

    fn burst(self) -> usize {
        match self {
            Self::Ask => ASK_BURST,
            Self::Routine => ROUTINE_BURST,
        }
    }
}

/// Lets each device have [`ASK_BURST`] asks and [`ROUTINE_BURST`] other
/// pushes in any [`RATE_WINDOW`].
#[derive(Default)]
struct RateLimit {
    sent: HashMap<(DeviceId, Budget), VecDeque<Instant>>,
}

impl RateLimit {
    fn admit(&mut self, device: &DeviceId, now: Instant, budget: Budget) -> bool {
        let sent = self.sent.entry((device.clone(), budget)).or_default();
        while sent
            .front()
            .is_some_and(|&at| now.duration_since(at) >= RATE_WINDOW)
        {
            sent.pop_front();
        }
        if sent.len() >= budget.burst() {
            return false;
        }
        sent.push_back(now);
        true
    }

    fn forget_all_but(&mut self, devices: &[DeviceId]) {
        self.sent.retain(|(device, _), _| devices.contains(device));
    }
}

/// What the notifier keeps between wake-ups of the alerts it sent or holds.
#[derive(Default)]
struct Outbox {
    limit: RateLimit,
    digests: Digests,
    pending: Pending,
}

impl Outbox {
    fn forget_all_but(&mut self, devices: &[DeviceId]) {
        self.limit.forget_all_but(devices);
        self.digests.forget_all_but(devices);
    }
}

/// The moment the wall clock reads `at`, or now once it passed.
fn instant_at(at: Timestamp) -> Instant {
    Instant::now()
        + Duration::try_from(at.duration_since(Timestamp::now())).unwrap_or(Duration::ZERO)
}

/// The wait before try `attempt + 1` when the push service named none.
fn backoff(attempt: u32) -> Duration {
    FIRST_BACKOFF * 2u32.pow(attempt)
}

/// The browser tabs and desktops runs left waiting for the user, by run and
/// tab or computer, with the session of each run.
type Told = HashMap<(String, String), Option<SessionId>>;

/// What changed of the tabs and desktops that wait since `told` was last
/// updated.
#[derive(Debug, Default, PartialEq, Eq)]
struct RunWaits {
    /// The sessions whose runs left a tab or a desktop waiting, with the
    /// alert that tells it, each once until it stops waiting.
    began: Vec<(SessionId, Alert)>,
    /// The sessions none of whose tabs or desktops waits any longer.
    ended: Vec<SessionId>,
}

/// `waiting` holds each wait with the alert that tells it.
fn run_waits(told: &mut Told, waiting: Vec<(Waiting, Alert)>) -> RunWaits {
    let keys: HashSet<(String, String)> = waiting
        .iter()
        .map(|(wait, _)| (wait.run.clone(), wait.tab.clone()))
        .collect();
    let mut ended = Vec::new();
    told.retain(|key, session| {
        let kept = keys.contains(key);
        if !kept {
            ended.extend(*session);
        }
        kept
    });
    let began = waiting
        .into_iter()
        .filter_map(|(wait, alert)| {
            let session = wait.session.and_then(|session| session.parse().ok());
            match told.entry((wait.run, wait.tab)) {
                Entry::Occupied(_) => None,
                Entry::Vacant(vacant) => vacant.insert(session).map(|session| (session, alert)),
            }
        })
        .collect();
    ended.retain(|session| !told.values().any(|told| *told == Some(*session)));
    RunWaits { began, ended }
}

/// Pushes to the apps as sessions change, until the server stops.
pub(crate) struct Notifier {
    pub host: Arc<dyn crate::AcpConnector>,
    pub live: Arc<Live>,
    pub push: Arc<WebPush>,
    pub devices: Arc<Devices>,
    pub device_sessions: Arc<DeviceSessions>,
    pub sockets: Arc<Sockets>,
    pub feed: StatusFeed,
    pub links: Option<Arc<LinkHub>>,
    pub browsers: Arc<Browsers>,
    /// The desktops whose runs stopped for the user, as they change. None on a
    /// server that runs no computers.
    pub desktops: Option<watch::Receiver<Vec<Waiting>>>,
}

/// What a linked node's session does.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Linked {
    node: String,
    state: PaneState,
    /// The subagents and shells it runs.
    background: usize,
    stall: StallTold,
}

type Seen = HashMap<SessionId, Linked>;

/// Whether `state` is a session at rest, its turn over.
fn resting(state: PaneState) -> bool {
    matches!(state, PaneState::Idle | PaneState::Done)
}

/// The turn ends whose [`Alert::Finished`] waits for the session to rest
/// with nothing running for [`FINISH_GRACE`], each with the node it runs on.
#[derive(Default)]
struct Deferred(HashMap<(String, SessionId), Finish>);

/// A finish that waits.
#[derive(Default)]
struct Finish {
    /// When it is due, once the session rests with nothing running.
    settles: Option<Instant>,
    /// When it is dropped, while its session is out of sight.
    expires: Option<Instant>,
}

enum Progress {
    Seen(PaneState, usize),
    Closed,
    Unknown,
}

impl Deferred {
    /// What `session` on `node` alerts as it moves from `before` to `state`
    /// at `now` with `background` subagents and shells running. A finish
    /// waits instead. A move out of rest drops a waiting finish, as the
    /// turn goes on or a new one alerts its own end.
    fn moved(
        &mut self,
        session: SessionId,
        node: &str,
        before: Option<PaneState>,
        state: PaneState,
        background: usize,
        now: Instant,
    ) -> Option<Alert> {
        let key = (node.to_owned(), session);
        if !resting(state) {
            self.0.remove(&key);
        }
        let alert = Alert::of(before, state)?;
        if alert == Alert::Finished {
            let settles = (background == 0).then_some(now + FINISH_GRACE);
            self.0.insert(
                key,
                Finish {
                    settles,
                    expires: None,
                },
            );
            return None;
        }
        Some(alert)
    }

    /// The waiting finishes now due, where the session rested with nothing
    /// left running for [`FINISH_GRACE`]. `doing` tells each session's state
    /// and background work. An unknown session has one card lease to report
    /// back.
    fn due(
        &mut self,
        now: Instant,
        doing: impl Fn(&str, SessionId) -> Progress,
    ) -> Vec<(SessionId, String)> {
        let mut due = Vec::new();
        self.0.retain(|(node, session), finish| {
            if finish.expires.is_some_and(|at| now >= at) {
                return false;
            }
            match doing(node, *session) {
                Progress::Seen(state, 0) if resting(state) => {
                    finish.expires = None;
                    let settles = *finish.settles.get_or_insert(now + FINISH_GRACE);
                    if now < settles {
                        return true;
                    }
                    due.push((*session, node.clone()));
                    false
                }
                Progress::Seen(state, _) => {
                    *finish = Finish::default();
                    resting(state)
                }
                Progress::Closed => false,
                Progress::Unknown => {
                    finish.expires.get_or_insert(now + Timing::STANDARD.lease);
                    true
                }
            }
        });
        due
    }

    /// When the loop next looks at a waiting finish: as it settles, or
    /// expires out of sight.
    fn wakes(&self) -> Option<Instant> {
        self.0
            .values()
            .filter_map(|finish| finish.expires.or(finish.settles))
            .min()
    }
}

/// The ask each linked node's session was last seen in, with when, kept
/// while it is out of sight, as its node went offline, so an ask the
/// session left meanwhile settles once it shows again, or its node tells it
/// closed. A node only tells its sessions' state as it is now, so an ask
/// answered and asked again of the same kind between two looks stays one.
#[derive(Default)]
struct Asking(HashMap<(String, SessionId), (PaneState, Instant)>);

impl Asking {
    /// Notes `session` on `node` seen in `state` at `now`, and whether that
    /// left the ask it was last seen in.
    fn seen(&mut self, node: &str, session: SessionId, state: PaneState, now: Instant) -> bool {
        let key = (node.to_owned(), session);
        let before = if matches!(state, PaneState::Blocked(_)) {
            self.0.insert(key, (state, now))
        } else {
            self.0.remove(&key)
        };
        before.is_some_and(|(before, _)| before != state)
    }

    /// The asks of the sessions `closed` tells closed, which they left, and
    /// forgets those out of sight for [`KEEP_FOR`], whose pushes the ledger
    /// dropped.
    fn closed(
        &mut self,
        now: Instant,
        closed: impl Fn(&str, SessionId) -> bool,
    ) -> Vec<(String, SessionId)> {
        let mut left = Vec::new();
        self.0.retain(|(node, session), (_, seen)| {
            if closed(node, *session) {
                left.push((node.clone(), *session));
                return false;
            }
            now.duration_since(*seen) < KEEP_FOR
        });
        left
    }
}

/// What a push tells, so a live update never cancels an alert's retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Channel {
    Alert,
    Live,
}

/// What a push tells of.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Subject {
    Session {
        node: String,
        session: SessionId,
    },
    /// What waits in the hub's inbox.
    Review,
    /// One notification of an app, by its key.
    App(String),
}

impl Subject {
    fn session(node: &str, session: SessionId) -> Self {
        Self::Session {
            node: node.to_owned(),
            session,
        }
    }

    fn verdict(
        &self,
        settings: &DeviceSessions,
        device: &DeviceId,
        alert: Alert,
        now: Timestamp,
    ) -> Verdict {
        match self {
            Self::Session { node, session } => {
                let (policy, setting) = settings.policy(device, node, *session);
                verdict(&policy, setting, alert, now)
            }
            Self::Review => Verdict::Send { quiet: false },
            Self::App(_) => Verdict::Send {
                quiet: settings.device_policy(device).quiet_until(now).is_some(),
            },
        }
    }
}

/// The pushes a newer one of the same key supersedes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PendingKey {
    pub device: DeviceId,
    pub subject: Subject,
    pub channel: Channel,
}

pub(super) type Pending = Arc<Mutex<HashMap<PendingKey, Arc<CancellationToken>>>>;

pub(super) struct PendingDelivery {
    pending: Pending,
    key: PendingKey,
    pub(super) stop: Arc<CancellationToken>,
}

impl PendingDelivery {
    /// Starts the delivery of `key`, which cancels the one it supersedes.
    pub(super) fn start(pending: &Pending, key: PendingKey, stop: &CancellationToken) -> Self {
        let stop = Arc::new(stop.child_token());
        if let Some(previous) = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), Arc::clone(&stop))
        {
            previous.cancel();
        }
        Self {
            pending: Arc::clone(pending),
            key,
            stop,
        }
    }
}

impl Drop for PendingDelivery {
    fn drop(&mut self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending
            .get(&self.key)
            .is_some_and(|stop| Arc::ptr_eq(stop, &self.stop))
        {
            pending.remove(&self.key);
        }
    }
}

impl Notifier {
    pub(crate) fn start(self, notices: Receiver<AppNotice>, stop: CancellationToken) {
        tokio::spawn(Arc::new(self).run(notices, stop));
    }

    /// The server's own sessions alert on every change their host told,
    /// however fast a turn ran. A linked node's only tell their state as
    /// it is now, so they alert on what changed between two wake-ups. A
    /// turn tells it finished once the session rested for [`FINISH_GRACE`]
    /// with no subagent or shell running. The inbox is read once it settles
    /// after a change. Apps' notifications go out as they arrive.
    async fn run(self: Arc<Self>, mut notices: Receiver<AppNotice>, stop: CancellationToken) {
        let mut linked = self.linked(&Seen::default());
        let mut deferred = Deferred::default();
        let mut reviews = Reviews::new(Instant::now());
        let mut inbox = self.links.as_deref().map(LinkHub::inbox_changes);
        let mut outbox = Outbox::default();
        let mut tabs = self.browsers.tabs_changes();
        let mut desktops = self.desktops.clone();
        let mut told = Told::new();
        let mut asking = Asking::default();
        let mut noticed: u64 = 0;
        loop {
            let wake = [
                deferred.wakes(),
                reviews.due(),
                outbox.digests.next_due().map(instant_at),
            ]
            .into_iter()
            .flatten()
            .min();
            tokio::select! {
                () = self.feed.alerted() => {}
                () = linked_alerts(self.links.as_deref()) => {}
                () = inbox_changed(&mut inbox) => reviews.changed(Instant::now()),
                () = wake_at(wake) => {}
                () = self.device_sessions.notifications_changed() => {}
                () = runs_changed(&mut tabs, &mut desktops) => {
                    let hosts = self.linked(&linked);
                    let node = |session: &SessionId| hosts.get(session).map_or(SELF_NODE, |seen| seen.node.as_str());
                    let browser = self.browsers.waiting().into_iter().map(|wait| (wait, Alert::Browser));
                    let desktop = desktops
                        .as_mut()
                        .map(|desktops| desktops.borrow_and_update().clone())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|wait| (wait, Alert::Desktop));
                    let waits = run_waits(&mut told, browser.chain(desktop).collect());
                    for session in waits.ended {
                        self.settle(&Subject::session(node(&session), session), Wait::Browser);
                    }
                    for (session, alert) in waits.began {
                        let raised = self.raise(session, node(&session), alert);
                        self.alert(session, node(&session), alert, raised, &mut outbox, &stop);
                    }
                }
                Some(notice) = notices.recv() => {
                    noticed += 1;
                    self.push_notice(&notice, noticed, &mut outbox, &stop);
                }
                () = stop.cancelled() => break,
            }
            if reviews.due().is_some_and(|due| Instant::now() >= due) {
                self.read_inbox(&mut reviews, &mut outbox, &stop).await;
            }
            let woke = Instant::now();
            let now = self.linked(&linked);
            let mut alerts = Vec::new();
            for transition in self.feed.take_transitions() {
                if now.contains_key(&transition.session) {
                    continue;
                }
                self.left(
                    transition.session,
                    SELF_NODE,
                    Some(transition.before),
                    transition.now,
                );
                let alert = deferred.moved(
                    transition.session,
                    SELF_NODE,
                    Some(transition.before),
                    transition.now,
                    transition.background,
                    woke,
                );
                let alert = alert.and_then(|alert| alert.of_stall(transition.stall));
                alerts.extend(alert.map(|alert| {
                    let raised = self.raise(transition.session, SELF_NODE, alert);
                    (transition.session, SELF_NODE.to_owned(), alert, raised)
                }));
            }
            for (session, seen) in &now {
                let before = linked.get(session).map(|linked| linked.state);
                if asking.seen(&seen.node, *session, seen.state, woke) {
                    self.settle(&Subject::session(&seen.node, *session), Wait::Answer);
                }
                let alert = deferred.moved(
                    *session,
                    &seen.node,
                    before,
                    seen.state,
                    seen.background,
                    woke,
                );
                let alert = alert.and_then(|alert| alert.of_stall(seen.stall));
                alerts.extend(alert.map(|alert| {
                    let raised = self.raise(*session, &seen.node, alert);
                    (*session, seen.node.clone(), alert, raised)
                }));
            }
            let closed = asking.closed(woke, |node, session| {
                !now.contains_key(&session)
                    && self
                        .links
                        .as_ref()
                        .is_some_and(|links| links.session_closed(node, session))
            });
            for (node, session) in closed {
                self.settle(&Subject::session(&node, session), Wait::Answer);
            }
            let finished = deferred.due(woke, |node, session| {
                if let Some(seen) = now.get(&session).filter(|seen| seen.node == node) {
                    Progress::Seen(seen.state, seen.background)
                } else if node == SELF_NODE {
                    self.feed
                        .activity(session)
                        .map_or(Progress::Closed, |activity| {
                            Progress::Seen(activity.state, activity.background())
                        })
                } else if self
                    .links
                    .as_ref()
                    .is_some_and(|links| links.session_closed(node, session))
                {
                    Progress::Closed
                } else {
                    Progress::Unknown
                }
            });
            alerts.extend(finished.into_iter().map(|(session, node)| {
                let raised = self.raise(session, &node, Alert::Finished);
                (session, node, Alert::Finished, raised)
            }));
            for (session, node, alert, raised) in alerts {
                self.alert(session, &node, alert, raised, &mut outbox, &stop);
            }
            self.send_digests(&mut outbox, &stop);
            linked = now;
        }
    }

    /// Each online linked node's sessions, which win over the server's own
    /// as the event streams show them, where they were `before`.
    fn linked(&self, before: &Seen) -> Seen {
        self.links
            .as_deref()
            .map(LinkHub::statuses)
            .unwrap_or_default()
            .into_iter()
            .filter(|status| !status.offline)
            .filter_map(|status| {
                let background = status
                    .subagents
                    .len()
                    .saturating_add(status.more)
                    .saturating_add(status.shells.unwrap_or_default());
                let before = before
                    .get(&status.session)
                    .map(|before| (before.state, before.stall));
                Some((
                    status.session,
                    Linked {
                        state: status.state?,
                        node: status.node,
                        background,
                        stall: StallTold::after(status.stall.as_ref(), before),
                    },
                ))
            })
            .collect()
    }

    /// Notes `alert` of `session` on `node` raised now, in order with the
    /// waits that end.
    fn raise(&self, session: SessionId, node: &str, alert: Alert) -> Raised {
        self.push
            .ledger
            .book()
            .raise(&Subject::session(node, session), alert, Timestamp::now())
    }

    /// Resolves the asks of `subject` about `wait`, which ended.
    fn settle(&self, subject: &Subject, wait: Wait) {
        self.push.ledger.book().settle(subject, wait);
    }

    /// Resolves the asks of `session` on `node` as it leaves the wait it
    /// was in, moving from `before` to `state`.
    fn left(&self, session: SessionId, node: &str, before: Option<PaneState>, state: PaneState) {
        if before.is_some_and(|before| matches!(before, PaneState::Blocked(_)) && before != state) {
            self.settle(&Subject::session(node, session), Wait::Answer);
        }
    }

    /// Pushes what waits in the inbox now, when anything new does.
    async fn read_inbox(
        self: &Arc<Self>,
        reviews: &mut Reviews,
        outbox: &mut Outbox,
        stop: &CancellationToken,
    ) {
        let read = match self.links.as_deref() {
            Some(links) => reviews::waiting(links, self.live.state_dir()).await,
            None => None,
        };
        let Some(waiting) = read else {
            reviews.skip();
            return;
        };
        let Some(notice) = reviews.read(waiting) else {
            if reviews.nothing_waits() {
                self.settle(&Subject::Review, Wait::Answer);
            }
            return;
        };
        let raised =
            self.push
                .ledger
                .book()
                .raise(&Subject::Review, Alert::Review, Timestamp::now());
        let recipients = self.recipients(&Subject::Review, Alert::Review, outbox, stop);
        self.deliver_all(
            recipients,
            Subject::Review,
            Alert::Review,
            &raised,
            move |stamp, _| reviews::payload(&notice, stamp),
            Topic::of(REVIEW_ID),
        );
    }

    /// Pushes the `number`th notification of an app to each device that takes pushes, within
    /// its rate.
    fn push_notice(
        self: &Arc<Self>,
        notice: &AppNotice,
        number: u64,
        outbox: &mut Outbox,
        stop: &CancellationToken,
    ) {
        let key = notice.key(number);
        let subject = Subject::App(key.clone());
        let raised = self
            .push
            .ledger
            .book()
            .raise(&subject, Alert::App, Timestamp::now());
        let recipients = self.recipients(&subject, Alert::App, outbox, stop);
        tracing::info!(app = %notice.app, devices = recipients.len(), "pushing an app's notification");
        let topic = Topic::of(&key);
        let notice = notice.clone();
        self.deliver_all(
            recipients,
            subject,
            Alert::App,
            &raised,
            move |stamp, quiet| notices::payload(&notice, &key, stamp, quiet),
            topic,
        );
    }

    /// Browsers check for a focused tab when they receive the alert.
    fn alert(
        self: &Arc<Self>,
        session: SessionId,
        node: &str,
        alert: Alert,
        raised: Raised,
        outbox: &mut Outbox,
        stop: &CancellationToken,
    ) {
        let subject = Subject::session(node, session);
        let recipients = self.recipients(&subject, alert, outbox, stop);
        if recipients.is_empty() {
            return;
        }
        let notifier = Arc::clone(self);
        let node = node.to_owned();
        tokio::spawn(async move {
            let title = notifier.live.title(&node, session).await;
            let detail = if node == SELF_NODE && alert != Alert::Failed {
                let notifier = Arc::clone(&notifier);
                let live = notifier.host.mobile_session(session).await;
                task::spawn_blocking(move || match live {
                    Some(live) => live.detail(alert, |head| {
                        notifier
                            .host
                            .recorded_edit_counts(&notifier.live.state_dir, session, head)
                    }),
                    None => notifier.host.held_mobile(
                        session,
                        serde_json::to_value(MobileRequest::Detail(alert)).ok()?,
                    ),
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            notifier.deliver_all(
                recipients,
                subject,
                alert,
                &raised,
                move |stamp, quiet| {
                    payload(session, &node, &title, alert, detail.as_ref(), stamp, quiet)
                },
                Topic::of(&session.to_string()),
            );
        });
    }

    /// The subscribed devices that get `alert` of `subject` within their
    /// rate, each with the delivery that
    /// supersedes its older one. Each device's notification policy sends a
    /// session's alert, quiet or not, keeps it for a digest, or holds it
    /// back, before it counts against the device's rate. An inbox review
    /// comes through as an ask does.
    fn recipients(
        &self,
        subject: &Subject,
        alert: Alert,
        outbox: &mut Outbox,
        stop: &CancellationToken,
    ) -> Vec<(Registration, PendingDelivery)> {
        let wall = Timestamp::now();
        let subscribed = self.devices.push_registrations(wall);
        outbox.forget_all_but(
            &subscribed
                .iter()
                .map(|(device, _)| device.clone())
                .collect::<Vec<_>>(),
        );
        self.push.ledger.keep(&self.devices, wall);
        let now = Instant::now();
        let Outbox {
            limit,
            digests,
            pending,
        } = outbox;
        let follows = |device: &DeviceId| match subject {
            Subject::Session { node, session } => {
                self.live.receives_end(device, node, *session, now)
            }
            Subject::Review | Subject::App(_) => false,
        };
        subscribed
            .into_iter()
            .filter(|(device, registration)| registration.receives_alert(self.sockets.device_open(device), alert, || follows(device)))
            .filter_map(|(device, registration)| {
                let Subject::Session { node, session } = subject else {
                    return Some((device, registration));
                };
                match subject.verdict(&self.device_sessions, &device, alert, wall) {
                    Verdict::Send { .. } => Some((device, registration)),
                    Verdict::Collect { until } => {
                        tracing::debug!(%device, %session, ?alert, %until, "kept an alert for the device's digest");
                        digests.collect(device, Collected { node: node.clone(), session: *session, alert }, wall, until);
                        None
                    }
                    Verdict::Withhold => {
                        tracing::debug!(%device, %session, ?alert, "held back an alert of a session the device muted or snoozed");
                        None
                    }
                }
            })
            .filter(|(device, _)| {
                let admitted = limit.admit(device, now, Budget::of(alert));
                if !admitted {
                    tracing::debug!(%device, ?subject, ?alert, "dropped a push past the device's rate");
                }
                admitted
            })
            .map(|(device, registration)| {
                let key = PendingKey {
                    device,
                    subject: subject.clone(),
                    channel: Channel::Alert,
                };
                (registration, PendingDelivery::start(pending, key, stop))
            })
            .collect()
    }

    /// Sends `alert` of `subject`, raised as `raised`, under `topic` to each
    /// of `recipients`: what `encode` makes of its stamp, loud, or quiet at
    /// normal urgency to one its policy sends without sound. Each push is
    /// stamped and logged for its device as its first try goes out, so the
    /// app can fetch it when it missed it.
    fn deliver_all(
        self: &Arc<Self>,
        recipients: Vec<(Registration, PendingDelivery)>,
        subject: Subject,
        alert: Alert,
        raised: &Raised,
        encode: impl Fn(&Stamp, bool) -> Result<Vec<u8>, serde_json::Error> + Send + Sync + 'static,
        topic: Topic,
    ) {
        let about = About::alert(subject, alert, raised);
        let encode = Arc::new(encode);
        for (registration, delivery) in recipients {
            let notifier = Arc::clone(self);
            let encode = Arc::clone(&encode);
            let (at, about, topic) = (raised.at, about.clone(), topic.clone());
            tokio::spawn(async move {
                let device = &delivery.key.device;
                let logged = Logged {
                    ledger: &notifier.push.ledger,
                    to: Recipient {
                        devices: &notifier.devices,
                        device,
                        registration: &registration,
                        stop: &delivery.stop,
                    },
                    at,
                    about,
                    topic,
                    sent: OnceLock::new(),
                };
                let message = |now| {
                    let verdict =
                        delivery
                            .key
                            .subject
                            .verdict(&notifier.device_sessions, device, alert, now);
                    logged.message(verdict.sent_quiet(), |stamp, quiet| encode(stamp, quiet))
                };
                deliver(
                    &notifier.push,
                    &notifier.devices,
                    device,
                    &registration,
                    message,
                    None,
                    &delivery.stop,
                )
                .await;
            });
        }
    }

    /// Sends each digest now due to its device, unless the app is open
    /// there or every session in it was muted or snoozed since. A digest
    /// counts against the device's rate as a finished turn does. Runs at
    /// each wake-up, a change of a device's settings among them.
    fn send_digests(self: &Arc<Self>, outbox: &mut Outbox, stop: &CancellationToken) {
        let wall = Timestamp::now();
        let due = outbox.digests.take_due(wall, |device| {
            self.device_sessions.device_policy(device).quiet_until(wall)
        });
        if due.is_empty() {
            return;
        }
        let subscribed = self.devices.push_registrations(wall);
        let now = Instant::now();
        for (device, collected) in due {
            let Some((_, registration)) = subscribed.iter().find(|(id, _)| *id == device) else {
                continue;
            };
            if !registration.receives_alert(
                self.sockets.device_open(&device),
                Alert::Finished,
                || false,
            ) {
                continue;
            }
            let collected: Vec<Collected> = collected
                .into_iter()
                .filter(|collected| {
                    !self
                        .device_sessions
                        .policy(&device, &collected.node, collected.session)
                        .1
                        .holds(wall)
                })
                .collect();
            if collected.is_empty() {
                continue;
            }
            if !outbox.limit.admit(&device, now, Budget::Routine) {
                tracing::debug!(%device, turns = collected.len(), "dropped a digest past the device's rate");
                continue;
            }
            let quiet =
                self.device_sessions.device_policy(&device).completions == Completions::Silent;
            let notifier = Arc::clone(self);
            let registration = registration.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                let mut titles = Vec::with_capacity(DIGEST_TITLES);
                for collected in collected.iter().take(DIGEST_TITLES) {
                    titles.push(
                        notifier
                            .live
                            .title(&collected.node, collected.session)
                            .await,
                    );
                }
                let logged = Logged {
                    ledger: &notifier.push.ledger,
                    to: Recipient {
                        devices: &notifier.devices,
                        device: &device,
                        registration: &registration,
                        stop: &stop,
                    },
                    at: wall,
                    about: About::Digest,
                    topic: Topic::of(DIGEST_ID),
                    sent: OnceLock::new(),
                };
                let message = |now| {
                    let policy = notifier.device_sessions.device_policy(&device);
                    let held = policy.quiet_until(now).is_some()
                        || (policy.completions == Completions::Silent) != quiet
                        || collected.iter().any(|c| {
                            notifier
                                .device_sessions
                                .policy(&device, &c.node, c.session)
                                .1
                                .holds(now)
                        });
                    logged.message((!held).then_some(quiet), |stamp, quiet| {
                        digest_payload(&collected, &titles, quiet, stamp)
                    })
                };
                deliver(
                    &notifier.push,
                    &notifier.devices,
                    &device,
                    &registration,
                    message,
                    None,
                    &stop,
                )
                .await;
            });
        }
    }
}

/// How many sessions `count` is, in words.
fn sessions(count: usize) -> String {
    match count {
        1 => "1 session".to_owned(),
        count => format!("{count} sessions"),
    }
}

/// The digest of `collected`, naming the sessions of the first `titles`
/// and counting the rest.
fn digest_payload(
    collected: &[Collected],
    titles: &[SessionName],
    quiet: bool,
    stamp: &Stamp,
) -> Result<Vec<u8>, serde_json::Error> {
    let failed = collected
        .iter()
        .filter(|collected| collected.alert == Alert::Failed)
        .count();
    let finished = collected.len() - failed;
    let title = match (finished, failed) {
        (finished, 0) => format!("{} finished", sessions(finished)),
        (0, failed) => format!("{} stopped with an error", sessions(failed)),
        (finished, failed) => {
            format!(
                "{} finished, {failed} stopped with an error",
                sessions(finished)
            )
        }
    };
    let list = |private| {
        let mut body = titles
            .iter()
            .map(|name| {
                let (title, name) = push_names(name);
                if private {
                    name.unwrap_or(title)
                } else {
                    title
                }
            })
            .collect::<Vec<_>>()
            .join(TITLE_SEPARATOR);
        if let Some(more) = collected
            .len()
            .checked_sub(titles.len())
            .filter(|more| *more > 0)
        {
            body.push_str(&format!(" and {more} more"));
        }
        shortened(&body, MAX_TITLE_CHARS)
    };
    let body = list(false);
    let names = list(true);
    serde_json::to_vec(&DigestPayload {
        id: DIGEST_ID,
        title,
        names: (names != body).then_some(names),
        body,
        url: DIGEST_URL,
        quiet,
        seq: stamp.seq,
        at: stamp.at,
        alert: DIGEST_ALERT,
    })
}

/// Sends one push, trying again while the push service throttles or fails,
/// at most [`MAX_ATTEMPTS`] times and never past `until`. A subscription the
/// service says is gone is forgotten.
pub(super) async fn deliver<'a>(
    push: &WebPush,
    devices: &Arc<Devices>,
    device: &DeviceId,
    registration: &Registration,
    message: impl Fn(Timestamp) -> Option<Message<'a>>,
    until: Option<Instant>,
    stop: &CancellationToken,
) {
    let Some(signed_out) = devices.closer(&Principal::Device(device.clone()), Timestamp::now())
    else {
        return;
    };
    let service = registration.service();
    let subscription = match registration.subscription() {
        Ok(subscription) => subscription,
        Err(error) => {
            tracing::warn!(%device, service, %error, "a kept push subscription no longer reads");
            return;
        }
    };
    for attempt in 0..MAX_ATTEMPTS {
        let now = Timestamp::now();
        if !devices.has_push(device, registration, now) {
            tracing::debug!(%device, service, attempt, "dropped a push whose subscription was removed or replaced");
            return;
        }
        let Some(message) = message(now) else { return };
        let urgency = message.urgency;
        let result = tokio::select! {
            biased;
            () = signed_out.cancelled() => return,
            () = stop.cancelled() => return,
            result = push.send(&subscription, &message) => result,
        };
        let wait = match result {
            Ok(Delivery::Delivered) => {
                tracing::debug!(%device, service, ?urgency, attempt, "pushed to a device");
                return;
            }
            Ok(Delivery::Gone) => {
                tracing::info!(%device, service, "a device's push subscription is gone, so it is forgotten");
                devices.forget_push(device, &registration.endpoint);
                return;
            }
            Ok(Delivery::TooLarge) => {
                tracing::error!(%device, service, bytes = message.payload.len(), "a push service refused a push as too large");
                return;
            }
            Ok(Delivery::Rejected { status }) => {
                tracing::warn!(%device, service, %status, "a push service refused a push");
                return;
            }
            Ok(Delivery::Retry { after }) => after.unwrap_or_else(|| backoff(attempt)),
            Err(error) => {
                tracing::warn!(%device, service, %error, "could not push to a device");
                return;
            }
        };
        if attempt + 1 == MAX_ATTEMPTS {
            break;
        }
        if until.is_some_and(|until| Instant::now() + wait >= until) {
            tracing::debug!(%device, service, attempt, ?wait, "dropped a push whose next try would come after it lapsed");
            return;
        }
        tracing::debug!(%device, service, attempt, ?wait, "a push service asked for a later try");
        tokio::select! {
            () = time::sleep(wait) => {}
            () = signed_out.cancelled() => return,
            () = stop.cancelled() => return,
        }
    }
    tracing::warn!(%device, service, attempts = MAX_ATTEMPTS, "gave up a push the push service kept refusing");
}

/// Returns once a browser's tabs or a desktop's run changed, and never once
/// both are gone.
async fn runs_changed(
    tabs: &mut watch::Receiver<u64>,
    desktops: &mut Option<watch::Receiver<Vec<Waiting>>>,
) {
    let tabs = async {
        if tabs.changed().await.is_err() {
            future::pending::<()>().await;
        }
    };
    let desktops = async {
        if let Some(desktops) = desktops
            && desktops.changed().await.is_ok()
        {
            return;
        }
        future::pending::<()>().await
    };
    tokio::select! {
        () = tabs => {}
        () = desktops => {}
    }
}

/// Wakes as the hub's inbox may have changed; never without links.
async fn inbox_changed(inbox: &mut Option<watch::Receiver<u64>>) {
    if let Some(changes) = inbox
        && changes.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

/// Wakes as a linked node's sessions change; never without links.
async fn linked_alerts(links: Option<&LinkHub>) {
    match links {
        Some(links) => links.alerted().await,
        None => std::future::pending().await,
    }
}

/// `title`, cut to its first characters and an ellipsis when longer than
/// `max_chars`.
pub(super) fn shortened(title: &str, max_chars: usize) -> String {
    if title.chars().nth(max_chars).is_none() {
        return title.to_owned();
    }
    title
        .chars()
        .take(max_chars - 1)
        .chain([TITLE_ELLIPSIS])
        .collect()
}

pub(super) fn push_names(name: &SessionName) -> (&str, Option<&str>) {
    match name {
        SessionName::Title(title) if safe_preview_text(title) => (title, None),
        SessionName::Prompt(prompt) if safe_preview_text(prompt) => (UNTITLED, Some(prompt)),
        _ => (UNTITLED, None),
    }
}

/// The JSON a push carries, `title` cut short enough that it fits, shown
/// without sound when `quiet`.
pub(super) fn payload(
    session: SessionId,
    node: &str,
    title: &SessionName,
    alert: Alert,
    detail: Option<&Value>,
    stamp: &Stamp,
    quiet: bool,
) -> Result<Vec<u8>, serde_json::Error> {
    let (title, name) = push_names(title);
    let mut message = Payload {
        detail: detail.cloned(),
        id: session.to_string(),
        title: shortened(title, MAX_TITLE_CHARS),
        name: name.map(|name| shortened(name, MAX_TITLE_CHARS)),
        body: alert.body().into(),
        url: format!("{APP_URL_PREFIX}{node}{SESSION_SEGMENT}{session}"),
        quiet,
        seq: stamp.seq,
        at: stamp.at,
        alert,
    };
    for step in [
        Shrink::Descriptions,
        Shrink::Scope,
        Shrink::Preview,
        Shrink::Detail,
    ] {
        let bytes = serde_json::to_vec(&message)?;
        if bytes.len() <= LIVE_BUDGET_BYTES {
            return Ok(bytes);
        }
        message.shrink(step);
    }
    serde_json::to_vec(&message)
}

enum Shrink {
    Descriptions,
    Scope,
    Preview,
    Detail,
}

impl Payload {
    fn shrink(&mut self, step: Shrink) {
        match step {
            Shrink::Descriptions => {
                if let Some(q) = self.detail.as_mut().and_then(|d| d.get_mut("question"))
                    && let Some(options) = q["options"].as_array_mut()
                {
                    for option in options {
                        if let Some(o) = option.as_object_mut() {
                            o.remove("description");
                        }
                    }
                    q["select"] = false.into();
                }
            }
            Shrink::Scope => {
                if let Some(p) = self.detail.as_mut().and_then(|d| d.get_mut("permission")) {
                    p["scope"] = "".into();
                    p["allow"] = false.into();
                }
            }
            Shrink::Preview => {
                self.title = shortened(&self.title, COMPACT_CHARS);
                self.name = self
                    .name
                    .as_ref()
                    .map(|name| shortened(name, COMPACT_CHARS));
                if let Some(p) = self.detail.as_mut().and_then(|d| d.get_mut("permission"))
                    && let Some(command) = p["command"].as_str()
                {
                    p["command"] = shortened(command, COMPACT_CHARS).into();
                }
            }
            Shrink::Detail => self.detail = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_browser::codrive::Waiting;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::SessionName;
    use caudra_terminal_host::status::{BlockKind, PaneState, SessionStall, StallCause};
    use http::StatusCode;
    use jiff::Timestamp;
    use serde_json::Value;
    use test_case::test_case;
    use tokio::runtime::Builder;
    use tokio::time;
    use tokio_util::sync::CancellationToken;

    use super::{
        APP_URL_PREFIX, ASK_BURST, Alert, Asking, BROWSER_BODY, Budget, Channel, Collected,
        DESKTOP_BODY, DIGEST_ALERT, DIGEST_ID, DIGEST_URL, Deferred, FAILED_BODY, FINISH_GRACE,
        FINISHED_BODY, FIRST_BACKOFF, KEEP_FOR, Logged, MAX_ATTEMPTS, MAX_TITLE_CHARS,
        PERMISSION_BODY, PLAN_BODY, Pending, PendingDelivery, PendingKey, Progress, RATE_WINDOW,
        ROUTINE_BURST, RateLimit, RunWaits, SECRET_BODY, SESSION_SEGMENT, Subject, TITLE_SEPARATOR,
        Timing, Told, UNTITLED, backoff, deliver, digest_payload, payload, run_waits,
    };
    use crate::device_sessions::DeviceSessions;
    use crate::devices::{DEVICE_LIFETIME, DeviceId};
    use crate::events::StallTold;
    use crate::node::SELF_NODE;
    use crate::notification_policy::SessionPolicy;
    use crate::push::ledger::wire::{ALERT_FIELD, AT, AT_FIELD, SEQ, SEQ_FIELD};
    use crate::push::ledger::{About, Ledger, Recipient, Stamp};
    use crate::push::quiet::Verdict;
    use crate::push::service_tests::{PushService, Subscriber, WAIT};
    use crate::push::{Registration, Topic, WebPush};
    use crate::test_server::TestServer;

    const PERMISSION: PaneState = PaneState::Blocked(Some(BlockKind::Permission));
    const QUESTION: PaneState = PaneState::Blocked(Some(BlockKind::Question));
    const WAITING: PaneState = PaneState::Blocked(None);
    const SIGN_IN: PaneState = PaneState::Blocked(Some(BlockKind::Auth));
    const PLAN: PaneState = PaneState::Blocked(Some(BlockKind::Plan));
    const SECRET: PaneState = PaneState::Blocked(Some(BlockKind::Secret));
    const PROVIDER: PaneState = PaneState::Blocked(Some(BlockKind::Provider));
    const NODE: &str = "self";
    const LINKED_NODE: &str = "laptop";
    const TITLE: &str = "Fix the flaky test";
    const LONG_TITLE_CHARS: usize = 5000;
    const LONG_TITLE_CHAR: char = '\u{1F600}';
    /// What the mobile apps take in one push.
    const MAX_APP_PAYLOAD_BYTES: usize = 3 * 1024;
    const DEVICE_BYTES: usize = 16;
    const ONE_DEVICE: u8 = 1;
    const OTHER_DEVICE: u8 = 2;
    const ID_FIELD: &str = "id";
    const TITLE_FIELD: &str = "title";
    const BODY_FIELD: &str = "body";
    const URL_FIELD: &str = "url";
    const QUIET_FIELD: &str = "quiet";
    const NAMES_FIELD: &str = "names";
    const OTHER_TITLE: &str = "Ship the retry fix";
    const REPLACEMENT_ENDPOINT: &str = "https://push.example.test/replaced";
    const NO_ATTEMPT: &str = "the first push attempt never arrived";

    fn stamp() -> Stamp {
        Stamp { seq: SEQ, at: AT }
    }

    #[derive(Clone, Copy)]
    enum DuringAttempt {
        Unchanged,
        SignedOutBeforeSend,
        Mute,
        SignOut,
        Unsubscribe,
        Replace,
        Supersede,
        Lapse,
    }

    #[test_case(DuringAttempt::SignOut ; "signed_out")]
    #[test_case(DuringAttempt::SignedOutBeforeSend ; "signed_out_between_pick_and_send")]
    #[test_case(DuringAttempt::Mute ; "muted_between_pick_and_retry")]
    #[test_case(DuringAttempt::Unsubscribe ; "unsubscribed")]
    #[test_case(DuringAttempt::Replace ; "replaced")]
    #[test_case(DuringAttempt::Supersede ; "superseded")]
    #[test_case(DuringAttempt::Unchanged ; "still_subscribed")]
    #[test_case(DuringAttempt::Lapse ; "lapsed")]
    fn push_checks_before_retry(change: DuringAttempt) {
        let service = PushService::start_held(vec![StatusCode::SERVICE_UNAVAILABLE]);
        let server = TestServer::start();
        let token = server.device_token();
        let device = DeviceId::try_from(server.device_id(&token)).unwrap();
        let devices = Arc::clone(server.server.auth.devices());
        let subscribed: Registration =
            serde_json::from_value(Subscriber::new().registration(&service.endpoint)).unwrap();
        let now = Timestamp::now();
        assert!(devices.set_push(&device, Some(subscribed), now).unwrap());
        let registration = devices.push_registration(&device, now).unwrap();
        assert!(devices.has_push(&device, &registration, now));
        assert!(!devices.has_push(&device, &registration, now + DEVICE_LIFETIME));
        let push =
            WebPush::local(server.state_dir.persistent_path(), service.roots.clone()).unwrap();
        let pending = Pending::default();
        let stop = CancellationToken::new();
        let session = SessionId::generate();
        let key = pending_key(device.clone(), session, Channel::Alert);
        let delivery = PendingDelivery::start(&pending, key.clone(), &stop);
        let task_device = device.clone();
        let task_devices = Arc::clone(&devices);
        let mut replacement = registration.clone();
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let until = matches!(change, DuringAttempt::Lapse).then(Instant::now);
        let settings = Arc::new(DeviceSessions::load(server.state_dir.persistent_path()));
        let task_settings = Arc::clone(&settings);
        let wall = Timestamp::UNIX_EPOCH;
        assert!(matches!(
            key.subject
                .verdict(&settings, &device, Alert::Finished, wall),
            Verdict::Send { .. }
        ));
        if matches!(change, DuringAttempt::SignedOutBeforeSend) {
            assert!(devices.sign_out(&device).unwrap());
        }
        let task = runtime.spawn(async move {
            let logged = Logged {
                ledger: &push.ledger,
                to: Recipient {
                    devices: &task_devices,
                    device: &task_device,
                    registration: &registration,
                    stop: &delivery.stop,
                },
                at: wall,
                about: About::Digest,
                topic: Topic::of(&session.to_string()),
                sent: OnceLock::new(),
            };
            let message = |_| {
                let verdict = delivery.key.subject.verdict(
                    &task_settings,
                    &task_device,
                    Alert::Finished,
                    wall,
                );
                logged.message(verdict.sent_quiet(), |_, _| Ok(Vec::new()))
            };
            deliver(
                &push,
                &task_devices,
                &task_device,
                &registration,
                message,
                until,
                &delivery.stop,
            )
            .await;
        });
        let attempted = (!matches!(change, DuringAttempt::SignedOutBeforeSend))
            .then(|| service.received.recv_timeout(WAIT).expect(NO_ATTEMPT));
        let newer = match change {
            DuringAttempt::Unchanged
            | DuringAttempt::Lapse
            | DuringAttempt::SignedOutBeforeSend => None,
            DuringAttempt::Mute => {
                settings
                    .set_session(
                        device.clone(),
                        NODE.to_owned(),
                        session,
                        SessionPolicy {
                            muted: true,
                            snoozed_until: None,
                        },
                        wall,
                        |_| true,
                    )
                    .unwrap();
                None
            }
            DuringAttempt::SignOut => {
                assert!(devices.sign_out(&device).unwrap());
                None
            }
            DuringAttempt::Unsubscribe => {
                assert!(devices.set_push(&device, None, Timestamp::now()).unwrap());
                None
            }
            DuringAttempt::Replace => {
                replacement.endpoint = REPLACEMENT_ENDPOINT.to_owned();
                assert!(
                    devices
                        .set_push(&device, Some(replacement), Timestamp::now())
                        .unwrap()
                );
                None
            }
            DuringAttempt::Supersede => Some(PendingDelivery::start(&pending, key, &stop)),
        };
        drop(attempted);
        if matches!(change, DuringAttempt::Unchanged) {
            drop(service.received.recv_timeout(WAIT).expect(NO_ATTEMPT));
        }
        runtime.block_on(async { time::timeout(WAIT, task).await.unwrap().unwrap() });
        assert!(service.received.try_recv().is_err());
        drop(newer);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[derive(Clone, Copy)]
    enum BeforeTheTry {
        Nothing,
        Superseded,
        Resubscribed,
        SignedOut,
    }

    /// A push is logged only as its first try goes out, for the
    /// subscription the device holds then, and every later try sends the
    /// same bytes, or none once its policy would send it the other way.
    #[test_case(BeforeTheTry::Nothing, true ; "still_subscribed")]
    #[test_case(BeforeTheTry::Superseded, false ; "superseded")]
    #[test_case(BeforeTheTry::Resubscribed, false ; "subscribed_again_at_the_same_endpoint")]
    #[test_case(BeforeTheTry::SignedOut, false ; "signed_out")]
    fn a_push_is_logged_as_it_goes_out_to_the_subscription_held(
        before: BeforeTheTry,
        logged: bool,
    ) {
        let server = TestServer::start();
        let token = server.device_token();
        let device = DeviceId::try_from(server.device_id(&token)).unwrap();
        let devices = server.server.auth.devices();
        let subscribed: Registration =
            serde_json::from_value(Subscriber::new().registration(REPLACEMENT_ENDPOINT)).unwrap();
        let now = Timestamp::now();
        assert!(
            devices
                .set_push(&device, Some(subscribed.clone()), now)
                .unwrap()
        );
        let registration = devices.push_registration(&device, now).unwrap();
        let ledger = Ledger::open(server.state_dir.persistent_path()).unwrap();
        let (pending, stop) = (Pending::default(), CancellationToken::new());
        let key = pending_key(device.clone(), SessionId::generate(), Channel::Alert);
        let delivery = PendingDelivery::start(&pending, key.clone(), &stop);
        let _newer = match before {
            BeforeTheTry::Nothing => None,
            BeforeTheTry::Superseded => Some(PendingDelivery::start(&pending, key, &stop)),
            BeforeTheTry::Resubscribed => {
                assert!(devices.set_push(&device, None, now).unwrap());
                assert!(devices.set_push(&device, Some(subscribed), now).unwrap());
                None
            }
            BeforeTheTry::SignedOut => {
                assert!(devices.sign_out(&device).unwrap());
                None
            }
        };
        let logged_push = Logged {
            ledger: &ledger,
            to: Recipient {
                devices,
                device: &device,
                registration: &registration,
                stop: &delivery.stop,
            },
            at: now,
            about: About::Digest,
            topic: Topic::of(DIGEST_ID),
            sent: OnceLock::new(),
        };
        let encode = |stamp: &Stamp, quiet: bool| -> Result<Vec<u8>, serde_json::Error> {
            Ok(format!("{}{quiet}", stamp.seq).into_bytes())
        };

        let first = logged_push
            .message(Some(false), encode)
            .map(|message| message.payload.to_vec());
        let other_way = logged_push.message(Some(true), encode).is_some();
        let again = logged_push
            .message(Some(false), encode)
            .map(|message| message.payload.to_vec());

        let missed = ledger.missed(devices, &device, Some(0), Timestamp::now());
        assert_eq!(first.is_some(), logged);
        assert!(!other_way);
        assert_eq!(again, first);
        let listed: Vec<Vec<u8>> = missed
            .alerts
            .iter()
            .map(|alert| alert.payload.to_vec())
            .collect();
        assert_eq!(listed, Vec::from_iter(first));
    }

    #[derive(Clone, Copy)]
    enum Meanwhile {
        BackWorking,
        BackInTheSameAsk,
        BackInAnotherAsk,
        Closed,
        StillOffline,
        OfflinePastKeeping,
    }

    /// A linked node going offline settles none of its sessions' asks. An
    /// ask settles once its session shows again out of it, or its node
    /// tells it closed.
    #[test_case(Meanwhile::BackWorking, true ; "back_working")]
    #[test_case(Meanwhile::BackInTheSameAsk, false ; "back_in_the_same_ask")]
    #[test_case(Meanwhile::BackInAnotherAsk, true ; "back_in_another_ask")]
    #[test_case(Meanwhile::Closed, true ; "closed_while_away")]
    #[test_case(Meanwhile::StillOffline, false ; "still_offline")]
    #[test_case(Meanwhile::OfflinePastKeeping, false ; "offline_past_its_pushes")]
    fn a_linked_ask_settles_once_its_session_shows_out_of_it(meanwhile: Meanwhile, settled: bool) {
        let mut asking = Asking::default();
        let session = SessionId::generate();
        let start = Instant::now();
        assert!(!asking.seen(LINKED_NODE, session, PERMISSION, start));
        let back = start + FINISH_GRACE;

        let left = match meanwhile {
            Meanwhile::BackWorking => asking.seen(LINKED_NODE, session, PaneState::Working, back),
            Meanwhile::BackInTheSameAsk => asking.seen(LINKED_NODE, session, PERMISSION, back),
            Meanwhile::BackInAnotherAsk => asking.seen(LINKED_NODE, session, QUESTION, back),
            Meanwhile::Closed => {
                asking.closed(back, |_, _| true) == [(LINKED_NODE.to_owned(), session)]
            }
            Meanwhile::StillOffline => !asking.closed(back, |_, _| false).is_empty(),
            Meanwhile::OfflinePastKeeping => {
                assert!(asking.closed(start + KEEP_FOR, |_, _| false).is_empty());
                asking.seen(LINKED_NODE, session, PaneState::Working, start + KEEP_FOR)
            }
        };

        assert_eq!(left, settled);
    }

    #[test_case(true ; "older_finishes_first")]
    #[test_case(false ; "newer_finishes_first")]
    fn push_supersession_is_per_device_session_and_channel(older_finishes_first: bool) {
        let pending = Pending::default();
        let stop = CancellationToken::new();
        let session = SessionId::generate();
        let start = |fill, session, channel| {
            PendingDelivery::start(&pending, pending_key(device(fill), session, channel), &stop)
        };
        let older = start(ONE_DEVICE, session, Channel::Alert);
        let other_device = start(OTHER_DEVICE, session, Channel::Alert);
        let other_session = start(ONE_DEVICE, SessionId::generate(), Channel::Alert);
        let live = start(ONE_DEVICE, session, Channel::Live);
        let newer = start(ONE_DEVICE, session, Channel::Alert);
        assert!(older.stop.is_cancelled());
        assert!(!newer.stop.is_cancelled());
        assert!(!other_device.stop.is_cancelled());
        assert!(!other_session.stop.is_cancelled());
        assert!(!live.stop.is_cancelled());
        if older_finishes_first {
            drop(older);
            let latest = start(ONE_DEVICE, session, Channel::Alert);
            assert!(newer.stop.is_cancelled());
            drop(latest);
            drop(newer);
        } else {
            drop(newer);
            assert!(older.stop.is_cancelled());
            drop(older);
        }
        drop(other_device);
        drop(other_session);
        drop(live);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[test]
    fn a_review_push_supersedes_the_one_before_on_its_device_only() {
        let pending = Pending::default();
        let stop = CancellationToken::new();
        let start = |fill| {
            let key = PendingKey {
                device: device(fill),
                subject: Subject::Review,
                channel: Channel::Alert,
            };
            PendingDelivery::start(&pending, key, &stop)
        };
        let older = start(ONE_DEVICE);
        let other_device = start(OTHER_DEVICE);
        let session = PendingDelivery::start(
            &pending,
            pending_key(device(ONE_DEVICE), SessionId::generate(), Channel::Alert),
            &stop,
        );

        let newer = start(ONE_DEVICE);

        assert!(older.stop.is_cancelled());
        assert!(!newer.stop.is_cancelled());
        assert!(!other_device.stop.is_cancelled());
        assert!(!session.stop.is_cancelled());
    }

    fn pending_key(device: DeviceId, session: SessionId, channel: Channel) -> PendingKey {
        PendingKey {
            device,
            subject: Subject::Session {
                node: NODE.to_owned(),
                session,
            },
            channel,
        }
    }

    fn device(fill: u8) -> DeviceId {
        DeviceId::try_from(URL_SAFE_NO_PAD.encode([fill; DEVICE_BYTES])).unwrap()
    }

    #[test_case(Some(PaneState::Working), PERMISSION, Some(Alert::Permission) ; "permission_asked")]
    #[test_case(Some(PaneState::Working), QUESTION, Some(Alert::Question) ; "question_asked")]
    #[test_case(Some(PaneState::Working), WAITING, Some(Alert::Question) ; "input_awaited")]
    #[test_case(Some(PaneState::Working), SECRET, Some(Alert::Secret) ; "secret_asked")]
    #[test_case(Some(QUESTION), SECRET, Some(Alert::Secret) ; "secret_after_question")]
    #[test_case(Some(PaneState::Working), PROVIDER, Some(Alert::Provider) ; "provider_stalled")]
    #[test_case(Some(PROVIDER), PaneState::Working, None ; "provider_recovered")]
    #[test_case(Some(PaneState::Working), PLAN, Some(Alert::Plan) ; "plan_ready")]
    #[test_case(Some(PERMISSION), QUESTION, Some(Alert::Question) ; "question_after_permission")]
    #[test_case(Some(PaneState::Working), PaneState::Done, Some(Alert::Finished) ; "turn_finished")]
    #[test_case(Some(QUESTION), PaneState::Done, Some(Alert::Finished) ; "turn_finished_from_a_wait")]
    #[test_case(Some(PaneState::Working), PaneState::Error, Some(Alert::Failed) ; "run_failed")]
    #[test_case(Some(PERMISSION), PERMISSION, None ; "still_asking")]
    #[test_case(None, PERMISSION, None ; "first_seen_asking")]
    #[test_case(None, PaneState::Done, None ; "first_seen_done")]
    #[test_case(Some(PaneState::Idle), PaneState::Done, None ; "done_without_a_turn")]
    #[test_case(Some(PaneState::Done), PaneState::Error, None ; "failed_without_a_turn")]
    #[test_case(Some(PaneState::Done), PaneState::Working, None ; "work_started")]
    #[test_case(Some(PaneState::Working), PaneState::Idle, Some(Alert::Finished) ; "hosted_turn_finished")]
    #[test_case(Some(PERMISSION), PaneState::Idle, Some(Alert::Finished) ; "hosted_turn_finished_from_a_wait")]
    #[test_case(Some(PaneState::Working), SIGN_IN, None ; "sign_in_needed")]
    fn alert_follows_the_session(
        before: Option<PaneState>,
        now: PaneState,
        expected: Option<Alert>,
    ) {
        assert_eq!(Alert::of(before, now), expected);
    }

    fn stall(cause: StallCause) -> SessionStall {
        SessionStall {
            provider: String::new(),
            cause,
            until_ms: None,
            subagent: None,
            more: 0,
        }
    }

    /// Follows a session that worked through each state and stall, and gives its alerts.
    #[test_case(&[(PROVIDER, true), (PaneState::Working, true), (PROVIDER, true)] => vec![Alert::Quota] ; "work_beside_it")]
    #[test_case(&[(PROVIDER, true), (PERMISSION, true), (PROVIDER, true)] => vec![Alert::Quota, Alert::Permission] ; "an_ask_meanwhile")]
    #[test_case(&[(PERMISSION, true), (PROVIDER, true)] => vec![Alert::Permission, Alert::Quota] ; "a_stall_behind_an_ask")]
    #[test_case(&[(PROVIDER, true), (PERMISSION, true), (PERMISSION, false), (PROVIDER, true)] => vec![Alert::Quota, Alert::Permission, Alert::Quota] ; "another_stall")]
    #[test_case(&[(PROVIDER, false)] => vec![Alert::Provider] ; "a_terminal_tells_no_stall")]
    fn a_stall_alerts_once(steps: &[(PaneState, bool)]) -> Vec<Alert> {
        let spent = stall(StallCause::Spent);
        let mut before = (PaneState::Working, StallTold::default());
        steps
            .iter()
            .filter_map(|&(state, stalled)| {
                let told = StallTold::after(stalled.then_some(&spent), Some(before));
                let alert = Alert::of(Some(before.0), state);
                before = (state, told);
                alert?.of_stall(told)
            })
            .collect()
    }

    fn rests(_: &str, _: SessionId) -> Progress {
        Progress::Seen(PaneState::Idle, 0)
    }

    #[test_case(SELF_NODE ; "hosted")]
    #[test_case(LINKED_NODE ; "linked")]
    fn finished_with_no_background_work_alerts_once_settled(node: &str) {
        let mut deferred = Deferred::default();
        let session = SessionId::generate();
        let start = Instant::now();

        let alert = deferred.moved(
            session,
            node,
            Some(PaneState::Working),
            PaneState::Idle,
            0,
            start,
        );
        let in_grace = deferred.due(start, rests);
        let wakes = deferred.wakes();
        let settled = deferred.due(start + FINISH_GRACE, rests);

        assert_eq!(alert, None);
        assert!(in_grace.is_empty());
        assert_eq!(wakes, Some(start + FINISH_GRACE));
        assert_eq!(settled, [(session, node.to_owned())]);
        assert!(deferred.wakes().is_none());
    }

    /// The run that delivers a background job's result, or a queued prompt,
    /// starts just after the turn rests, which ends no turn yet.
    #[test_case(true ; "told")]
    #[test_case(false ; "seen_working")]
    fn a_run_that_follows_at_once_drops_the_finish(told: bool) {
        let mut deferred = Deferred::default();
        let session = SessionId::generate();
        let start = Instant::now();
        deferred.moved(
            session,
            SELF_NODE,
            Some(PaneState::Working),
            PaneState::Idle,
            0,
            start,
        );

        if told {
            let resumed = deferred.moved(
                session,
                SELF_NODE,
                Some(PaneState::Idle),
                PaneState::Working,
                0,
                start,
            );
            assert_eq!(resumed, None);
        } else {
            assert!(
                deferred
                    .due(start, |_, _| Progress::Seen(PaneState::Working, 0))
                    .is_empty()
            );
        }
        let after_grace = deferred.due(start + FINISH_GRACE, rests);
        let ended = start + FINISH_GRACE;
        deferred.moved(
            session,
            SELF_NODE,
            Some(PaneState::Working),
            PaneState::Idle,
            0,
            ended,
        );
        let finished = deferred.due(ended + FINISH_GRACE, rests);

        assert!(after_grace.is_empty());
        assert_eq!(finished, [(session, SELF_NODE.to_owned())]);
    }

    #[test_case(SELF_NODE ; "hosted")]
    #[test_case(LINKED_NODE ; "linked")]
    fn finished_waits_for_the_last_background_run_to_settle(node: &str) {
        let mut deferred = Deferred::default();
        let session = SessionId::generate();
        let start = Instant::now();
        let later = start + FINISH_GRACE;

        let alert = deferred.moved(
            session,
            node,
            Some(PaneState::Working),
            PaneState::Idle,
            2,
            start,
        );
        let while_one_runs = deferred.due(later, |_, _| Progress::Seen(PaneState::Idle, 1));
        let wakes_while_one_runs = deferred.wakes();
        let once_none_runs = deferred.due(later, rests);
        let settled = deferred.due(later + FINISH_GRACE, rests);

        assert_eq!(alert, None);
        assert!(while_one_runs.is_empty());
        assert!(wakes_while_one_runs.is_none());
        assert!(once_none_runs.is_empty());
        assert_eq!(settled, [(session, node.to_owned())]);
        assert!(deferred.due(later + FINISH_GRACE, rests).is_empty());
    }

    #[test_case(true ; "reconnect_before_expiry")]
    #[test_case(false ; "lease_expires")]
    fn deferred_finish_survives_a_short_disconnect(reconnects: bool) {
        let mut deferred = Deferred::default();
        let session = SessionId::generate();
        let start = Instant::now();
        deferred.moved(
            session,
            LINKED_NODE,
            Some(PaneState::Working),
            PaneState::Idle,
            1,
            start,
        );
        assert!(deferred.due(start, |_, _| Progress::Unknown).is_empty());
        let expires = start + Timing::STANDARD.lease;
        assert_eq!(deferred.wakes(), Some(expires));
        let back = if reconnects { start } else { expires };
        deferred.due(back, rests);
        let alerted = deferred.due(back + FINISH_GRACE, rests);
        assert_eq!(alerted.len(), usize::from(reconnects));
        assert!(deferred.wakes().is_none());
    }

    #[test_case(true ; "new_turn_told")]
    #[test_case(false ; "new_turn_seen_working")]
    fn a_new_turn_drops_the_waiting_finish(told: bool) {
        let mut deferred = Deferred::default();
        let session = SessionId::generate();
        let start = Instant::now();
        deferred.moved(
            session,
            SELF_NODE,
            Some(PaneState::Working),
            PaneState::Idle,
            1,
            start,
        );

        if told {
            let started = deferred.moved(
                session,
                SELF_NODE,
                Some(PaneState::Idle),
                PaneState::Working,
                1,
                start,
            );
            assert_eq!(started, None);
        } else {
            assert!(
                deferred
                    .due(start, |_, _| Progress::Seen(PaneState::Working, 1))
                    .is_empty()
            );
        }

        deferred.due(start, rests);
        assert!(deferred.due(start + FINISH_GRACE, rests).is_empty());
    }

    #[test]
    fn a_closed_session_drops_the_waiting_finish() {
        let mut deferred = Deferred::default();
        let session = SessionId::generate();
        let start = Instant::now();
        deferred.moved(
            session,
            SELF_NODE,
            Some(PaneState::Working),
            PaneState::Idle,
            1,
            start,
        );

        assert!(deferred.due(start, |_, _| Progress::Closed).is_empty());
        deferred.due(start, rests);
        assert!(deferred.due(start + FINISH_GRACE, rests).is_empty());
    }

    #[test_case(PaneState::Error, Alert::Failed ; "failed")]
    #[test_case(PERMISSION, Alert::Permission ; "permission")]
    #[test_case(QUESTION, Alert::Question ; "question")]
    #[test_case(PLAN, Alert::Plan ; "plan")]
    #[test_case(SECRET, Alert::Secret ; "secret")]
    fn alerts_other_than_finished_never_wait(now: PaneState, expected: Alert) {
        let mut deferred = Deferred::default();

        let alert = deferred.moved(
            SessionId::generate(),
            SELF_NODE,
            Some(PaneState::Working),
            now,
            1,
            Instant::now(),
        );

        assert_eq!(alert, Some(expected));
    }

    #[test_case(Budget::Ask, ASK_BURST, Duration::ZERO, false ; "asks_spent")]
    #[test_case(Budget::Ask, ASK_BURST - 1, Duration::ZERO, true ; "within_the_asks")]
    #[test_case(Budget::Routine, ROUTINE_BURST, Duration::ZERO, false ; "routine_spent")]
    #[test_case(Budget::Ask, ASK_BURST, RATE_WINDOW, true ; "window_passed")]
    fn rate_limit_admits(budget: Budget, sent: usize, later: Duration, admitted: bool) {
        let mut limit = RateLimit::default();
        let start = Instant::now();
        for _ in 0..sent {
            assert!(limit.admit(&device(ONE_DEVICE), start, budget));
        }

        assert_eq!(
            limit.admit(&device(ONE_DEVICE), start + later, budget),
            admitted
        );
        assert!(limit.admit(&device(OTHER_DEVICE), start + later, budget));
    }

    #[test]
    fn completions_never_hold_back_an_ask() {
        let mut limit = RateLimit::default();
        let now = Instant::now();
        let device = device(ONE_DEVICE);
        let mut asks = 0;
        for _ in 0..ASK_BURST {
            for _ in 0..ROUTINE_BURST {
                limit.admit(&device, now, Budget::Routine);
            }
            asks += usize::from(limit.admit(&device, now, Budget::of(Alert::Permission)));
        }

        assert_eq!(asks, ASK_BURST);
        assert!(!limit.admit(&device, now, Budget::Routine));
    }

    #[test_case(32; "four_byte_text_fits")]
    #[test_case(1000; "oversize_detail_omitted")]
    fn encrypted_alert_detail_stays_in_budget(chars: usize) {
        let text = LONG_TITLE_CHAR.to_string().repeat(chars);
        let detail = serde_json::json!({"question": {"text": text, "options": [&text, &text, &text, &text]}});
        let sent = payload(
            SessionId::generate(),
            NODE,
            &SessionName::Prompt(text),
            Alert::Question,
            Some(&detail),
            &stamp(),
            false,
        )
        .unwrap();
        assert!(sent.len() <= crate::push::live::LIVE_BUDGET_BYTES);
        let parsed: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(parsed["title"], UNTITLED);
        assert!(
            parsed["name"]
                .as_str()
                .unwrap()
                .starts_with(LONG_TITLE_CHAR)
        );
        assert!(parsed.get("kind").is_none());
        assert_eq!(parsed.get("question").is_some(), chars == 32);
    }

    #[test_case(0, FIRST_BACKOFF ; "first")]
    #[test_case(1, FIRST_BACKOFF * 2 ; "doubled")]
    #[test_case(MAX_ATTEMPTS - 2, FIRST_BACKOFF * 4 ; "before_the_last_try")]
    fn backoff_doubles(attempt: u32, expected: Duration) {
        assert_eq!(backoff(attempt), expected);
    }

    #[test_case(Alert::Permission, PERMISSION_BODY, false, "permission" ; "permission")]
    #[test_case(Alert::Plan, PLAN_BODY, false, "plan" ; "plan")]
    #[test_case(Alert::Secret, SECRET_BODY, false, "secret" ; "secret")]
    #[test_case(Alert::Failed, FAILED_BODY, false, "failed" ; "failure")]
    #[test_case(Alert::Finished, FINISHED_BODY, true, "finished" ; "quiet_finish")]
    #[test_case(Alert::Browser, BROWSER_BODY, false, "browser" ; "browser")]
    #[test_case(Alert::Desktop, DESKTOP_BODY, false, "browser" ; "desktop_named_as_a_browser_wait")]
    fn payload_names_the_session(alert: Alert, body: &str, quiet: bool, named: &str) {
        let session = SessionId::generate();

        let sent: Value = serde_json::from_slice(
            &payload(
                session,
                NODE,
                &SessionName::Title(TITLE.into()),
                alert,
                None,
                &stamp(),
                quiet,
            )
            .unwrap(),
        )
        .unwrap();

        assert_eq!(sent[ID_FIELD], session.to_string());
        assert_eq!(sent[TITLE_FIELD], TITLE);
        assert_eq!(sent[BODY_FIELD], body);
        assert_eq!(
            sent[URL_FIELD],
            format!("{APP_URL_PREFIX}{NODE}{SESSION_SEGMENT}{session}")
        );
        assert_eq!(sent.get(QUIET_FIELD).is_some(), quiet);
        assert_eq!(sent[SEQ_FIELD], SEQ);
        assert_eq!(sent[AT_FIELD], AT);
        assert_eq!(sent[ALERT_FIELD], named);
    }

    #[test_case(&[Alert::Finished], 1, "1 session finished", "t0" ; "one_finished")]
    #[test_case(&[Alert::Finished, Alert::Failed, Alert::Finished, Alert::Finished], 3, "3 sessions finished, 1 stopped with an error", "t0, t1, t2 and 1 more" ; "four_with_a_failure")]
    #[test_case(&[Alert::Failed, Alert::Failed], 2, "2 sessions stopped with an error", "t0, t1" ; "only_failures")]
    fn digest_sums_up_the_collected_turns(alerts: &[Alert], named: usize, title: &str, body: &str) {
        let collected: Vec<Collected> = alerts
            .iter()
            .map(|&alert| Collected {
                node: NODE.to_owned(),
                session: SessionId::generate(),
                alert,
            })
            .collect();
        let titles: Vec<SessionName> = (0..named)
            .map(|index| SessionName::Title(format!("t{index}")))
            .collect();

        let sent: Value =
            serde_json::from_slice(&digest_payload(&collected, &titles, true, &stamp()).unwrap())
                .unwrap();

        assert_eq!(sent[ID_FIELD], DIGEST_ID);
        assert_eq!(sent[SEQ_FIELD], SEQ);
        assert_eq!(sent[AT_FIELD], AT);
        assert_eq!(sent[ALERT_FIELD], DIGEST_ALERT);
        assert_eq!(sent[TITLE_FIELD], title);
        assert_eq!(sent[BODY_FIELD], body);
        assert_eq!(sent[URL_FIELD], DIGEST_URL);
        assert_eq!(sent[QUIET_FIELD], true);
    }

    #[test_case(Alert::Finished, None, &[UNTITLED], &[TITLE] ; "finished")]
    #[test_case(Alert::Failed, None, &[UNTITLED], &[TITLE] ; "failed")]
    #[test_case(Alert::Finished, Some(OTHER_TITLE), &[OTHER_TITLE, UNTITLED], &[OTHER_TITLE, TITLE] ; "beside_a_session_with_a_title")]
    fn digest_keeps_prompt_names_out_of_legacy_text(
        alert: Alert,
        titled: Option<&str>,
        body: &[&str],
        names: &[&str],
    ) {
        let named: Vec<SessionName> = titled
            .map(|title| SessionName::Title(title.into()))
            .into_iter()
            .chain([SessionName::Prompt(TITLE.into())])
            .collect();
        let collected: Vec<Collected> = named
            .iter()
            .map(|_| Collected {
                node: LINKED_NODE.into(),
                session: SessionId::generate(),
                alert,
            })
            .collect();

        let sent: Value =
            serde_json::from_slice(&digest_payload(&collected, &named, false, &stamp()).unwrap())
                .unwrap();

        assert_eq!(sent[BODY_FIELD], body.join(TITLE_SEPARATOR));
        assert_eq!(sent[NAMES_FIELD], names.join(TITLE_SEPARATOR));
        assert!(!sent[TITLE_FIELD].as_str().unwrap().contains(TITLE));
    }

    #[test]
    fn payload_cuts_a_long_title_to_fit_the_app() {
        let title: String = iter::repeat_n(LONG_TITLE_CHAR, LONG_TITLE_CHARS).collect();

        let sent = payload(
            SessionId::generate(),
            NODE,
            &SessionName::Title(title),
            Alert::Finished,
            None,
            &stamp(),
            false,
        )
        .unwrap();

        let read: Value = serde_json::from_slice(&sent).unwrap();
        assert!(sent.len() <= MAX_APP_PAYLOAD_BYTES, "{}", sent.len());
        assert_eq!(
            read[TITLE_FIELD].as_str().unwrap().chars().count(),
            MAX_TITLE_CHARS
        );
    }

    fn waiting(run: &str, session: Option<SessionId>) -> (Waiting, Alert) {
        waiting_in(run, session, Alert::Browser)
    }

    fn waiting_in(run: &str, session: Option<SessionId>, alert: Alert) -> (Waiting, Alert) {
        let wait = Waiting {
            project: "p1".to_owned(),
            tab: "t1".to_owned(),
            run: run.to_owned(),
            session: session.map(|session| session.to_string()),
            reason: "the page shows a human check".to_owned(),
        };
        (wait, alert)
    }

    #[test]
    fn a_waiting_browser_tab_alerts_its_session_once_per_wait() {
        let session = SessionId::generate();
        let mut told = Told::new();
        let began = |sessions: &[SessionId]| RunWaits {
            began: sessions
                .iter()
                .map(|&session| (session, Alert::Browser))
                .collect(),
            ended: Vec::new(),
        };

        let first = run_waits(&mut told, vec![waiting("brn_sign-up", Some(session))]);
        let again = run_waits(&mut told, vec![waiting("brn_sign-up", Some(session))]);
        let resumed = run_waits(&mut told, Vec::new());
        let waits_again = run_waits(&mut told, vec![waiting("brn_sign-up", Some(session))]);
        let sessionless = run_waits(&mut told, vec![waiting("brn_check-prices", None)]);

        assert_eq!(first, began(&[session]));
        assert_eq!(again, RunWaits::default());
        assert_eq!(
            resumed,
            RunWaits {
                began: Vec::new(),
                ended: vec![session],
            }
        );
        assert_eq!(waits_again, began(&[session]));
        assert_eq!(
            sessionless,
            RunWaits {
                began: Vec::new(),
                ended: vec![session],
            }
        );
    }

    #[test]
    fn a_session_waits_in_the_browser_while_any_of_its_runs_does() {
        let session = SessionId::generate();
        let mut told = Told::new();
        run_waits(
            &mut told,
            vec![
                waiting("brn_sign-up", Some(session)),
                waiting("brn_check-prices", Some(session)),
            ],
        );

        let one_left = run_waits(&mut told, vec![waiting("brn_check-prices", Some(session))]);
        let none_left = run_waits(&mut told, Vec::new());

        assert_eq!(one_left, RunWaits::default());
        assert_eq!(none_left.ended, [session]);
    }

    #[test]
    fn a_desktop_run_alerts_as_a_desktop_and_ends_the_wait_only_with_the_browsers() {
        let session = SessionId::generate();
        let mut told = Told::new();
        let desktop = || waiting_in("crn_save-hello", Some(session), Alert::Desktop);

        let began = run_waits(
            &mut told,
            vec![waiting("brn_sign-up", Some(session)), desktop()],
        );
        let browser_resumed = run_waits(&mut told, vec![desktop()]);
        let none_left = run_waits(&mut told, Vec::new());

        assert_eq!(
            began.began,
            [(session, Alert::Browser), (session, Alert::Desktop)]
        );
        assert_eq!(browser_resumed, RunWaits::default());
        assert_eq!(none_left.ended, [session]);
    }
}
