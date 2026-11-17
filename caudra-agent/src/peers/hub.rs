//! The hub's mail router: it attests senders, keeps the directory of every
//! linked instance's sessions, pins aliases to machines, and keeps durable
//! mail for `@alias` sends until the alias is reachable. It never applies
//! inbound policy; the receiving node does. Storage sits behind
//! [`MailStore`], and transports drive a [`MailConnection`] per channel.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
#[cfg(debug_assertions)]
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(debug_assertions)]
use std::sync::{OnceLock, Weak};
use std::time::Duration;

use async_io::Timer;
use caudra_storage::id::AgentId;
use futures_lite::future;
use tracing::warn;

pub use super::hub_store::SqliteMailStore;

use super::mail::{
    MAIL_BACKLOG, MailClient, MailError, MailFrame, MailFuture, SenderNode, fit_peers,
};
use super::{
    Delivery, HANDLE_PREFIX, INVALID_HANDLE, INVALID_TARGET, MAX_SESSIONS, PeerHost, PeerInfo,
    Route, STALE_TARGET, STATUS_HELD, STATUS_QUEUED, STATUS_RATE_LIMITED, STATUS_REFUSED,
    STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt, UNKNOWN_HANDLE, generated_handles, lock,
    parse_handle, valid_handle, valid_token, wall_ms,
};

pub const FORWARD_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAIL_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const PIN_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const MAX_AGENT_MAIL: usize = 1_000;
pub const MAX_HUB_MAIL: usize = 10_000;
pub const MAX_SENDS_PER_MINUTE: usize = 64;
/// The sessions the directory lists.
pub const MAX_DIRECTORY: usize = 128;
const SEND_WINDOW: Duration = Duration::from_secs(60);
pub const QUEUED_AT_HUB: &str =
    "Accepted by the hub, which delivers it when the recipient is reachable";
pub const HUB_FULL: &str =
    "The hub holds as much undelivered mail as it may; send again once the recipient reads some";
pub const HUB_RATE_LIMITED: &str =
    "This instance sent 64 messages in the last minute; send again shortly";
pub const NOT_ATTESTED: &str =
    "The hub accepts messages only from sessions the sending instance lists";
pub const INVALID_MAIL: &str = "The hub refused a message with invalid metadata or text bounds";
pub const NO_ANSWER: &str =
    "The recipient's machine did not answer in time; it may have taken the message";
pub const RECIPIENT_BACKLOG: &str = "The recipient's machine is not reading its mail";
pub const HUB_STORE: &str = "The hub could not store the message";
const HELLO_FIRST: &str = "A node says hello before anything else";
const HELLO_TWICE: &str = "A node says hello once";
const INVALID_HOST: &str = "A node's hello names an invalid host token";
const HOST_LINKED: &str = "Another mail channel already speaks for this host";
const HUB_FRAME: &str = "A node sent a frame only the hub sends";
const NODE_BACKLOG: &str = "The node is not reading its mail channel";
#[cfg(debug_assertions)]
pub(super) const LOOPBACK_NODE: &str = "loopback";
#[cfg(debug_assertions)]
const LOOPBACK_LABEL: &str = "this machine";
#[cfg(debug_assertions)]
static LOOPBACKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Router<MemoryMailStore>>>>> =
    OnceLock::new();

pub type MailTask = MailFuture<'static, ()>;
/// The wall clock in milliseconds.
pub type MailClock = Arc<dyn Fn() -> u64 + Send + Sync>;
/// Resolves once a forward waited as long as it may.
pub type MailTimer = Arc<dyn Fn() -> MailTask + Send + Sync>;
/// The current roster of an instance in this process, read whenever the
/// directory is, so it is never stale; `None` once the instance is gone.
pub type RosterSource = Arc<dyn Fn() -> Option<Vec<PeerInfo>> + Send + Sync>;

/// An alias pinned to the machine whose roster showed it first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPin {
    pub agent: AgentId,
    pub alias: String,
    pub node: String,
    /// The hub that pinned it; unread until hubs federate.
    pub origin_hub: String,
    /// Derived from its session id rather than chosen, so it may be pruned.
    pub generated: bool,
    pub created_ms: u64,
    pub seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMail {
    pub agent: AgentId,
    pub sender_route: String,
    pub message_id: String,
    /// The attested [`Delivery`] as JSON.
    pub delivery: String,
    pub created_ms: u64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedMail {
    pub id: i64,
    pub mail: NewMail,
    pub attempts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailCounts {
    pub agent: usize,
    pub total: usize,
}

/// Alias pins and the durable `@alias` queue. The router serializes every
/// call, so an implementation needs no locking of its own.
pub trait MailStore: Send + 'static {
    fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String>;
    fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String>;
    fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String>;
    /// Drops pins of generated names last seen before `seen_before_ms` that
    /// hold no mail, answering how many.
    fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String>;
    fn queued_id(&mut self, sender_route: &str, message_id: &str) -> Result<Option<i64>, String>;
    /// Queues `mail` unless its sender route and message id are queued
    /// already, answering the row either way.
    fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String>;
    /// `agent`'s mail, oldest row first.
    fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String>;
    fn attempted(&mut self, id: i64) -> Result<(), String>;
    fn delete(&mut self, id: i64) -> Result<(), String>;
    /// Drops mail that expired by `now_ms`, answering how much.
    fn expire(&mut self, now_ms: u64) -> Result<usize, String>;
    fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String>;
}

#[derive(Default)]
pub struct MemoryMailStore {
    pins: HashMap<String, AgentPin>,
    queue: BTreeMap<i64, QueuedMail>,
    next_id: i64,
}

impl MailStore for MemoryMailStore {
    fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String> {
        Ok(self.pins.get(alias).cloned())
    }

    fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String> {
        self.pins
            .entry(pin.alias.clone())
            .or_insert_with(|| pin.clone());
        Ok(())
    }

    fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String> {
        for pin in self.pins.values_mut().filter(|pin| pin.agent == *agent) {
            pin.seen_ms = seen_ms;
        }
        Ok(())
    }

    fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String> {
        let before = self.pins.len();
        let queue = &self.queue;
        self.pins.retain(|_, pin| {
            !pin.generated
                || pin.seen_ms >= seen_before_ms
                || queue.values().any(|queued| queued.mail.agent == pin.agent)
        });
        Ok(before - self.pins.len())
    }

    fn queued_id(&mut self, sender_route: &str, message_id: &str) -> Result<Option<i64>, String> {
        Ok(self.queue.values().find_map(|queued| {
            (queued.mail.sender_route == sender_route && queued.mail.message_id == message_id)
                .then_some(queued.id)
        }))
    }

    fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String> {
        if let Some(id) = self.queued_id(&mail.sender_route, &mail.message_id)? {
            return Ok(id);
        }
        self.next_id += 1;
        self.queue.insert(
            self.next_id,
            QueuedMail {
                id: self.next_id,
                mail: mail.clone(),
                attempts: 0,
            },
        );
        Ok(self.next_id)
    }

    fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String> {
        Ok(self
            .queue
            .values()
            .filter(|queued| queued.mail.agent == *agent)
            .cloned()
            .collect())
    }

    fn attempted(&mut self, id: i64) -> Result<(), String> {
        if let Some(queued) = self.queue.get_mut(&id) {
            queued.attempts += 1;
        }
        Ok(())
    }

    fn delete(&mut self, id: i64) -> Result<(), String> {
        self.queue.remove(&id);
        Ok(())
    }

    fn expire(&mut self, now_ms: u64) -> Result<usize, String> {
        let before = self.queue.len();
        self.queue
            .retain(|_, queued| queued.mail.expires_ms > now_ms);
        Ok(before - self.queue.len())
    }

    fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String> {
        Ok(MailCounts {
            agent: self
                .queue
                .values()
                .filter(|queued| queued.mail.agent == *agent)
                .count(),
            total: self.queue.len(),
        })
    }
}

#[derive(Clone)]
pub struct RouterOptions {
    pub clock: MailClock,
    pub forward_timeout: MailTimer,
    pub max_sends_per_minute: usize,
}

impl Default for RouterOptions {
    fn default() -> Self {
        Self {
            clock: Arc::new(wall_ms),
            forward_timeout: Arc::new(|| {
                Box::pin(async {
                    Timer::after(FORWARD_TIMEOUT).await;
                })
            }),
            max_sends_per_minute: MAX_SENDS_PER_MINUTE,
        }
    }
}

pub struct MailRouter<S: MailStore>(Arc<Router<S>>);

impl<S: MailStore> Clone for MailRouter<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

struct Router<S> {
    hub: SenderNode,
    options: RouterOptions,
    state: Mutex<RouterState<S>>,
}

struct RouterState<S> {
    store: S,
    endpoints: BTreeMap<u64, Endpoint>,
    next_endpoint: u64,
    /// Agents whose queue a task forwards.
    draining: HashSet<AgentId>,
    /// Senders waiting on a queued row, by row.
    waiters: HashMap<i64, (AgentId, flume::Sender<SendReceipt>)>,
}

struct Endpoint {
    node: SenderNode,
    host: Option<String>,
    roster: Vec<PeerInfo>,
    /// Handles in the roster pinned to another machine.
    conflicts: HashSet<String>,
    source: Option<RosterSource>,
    outbound: flume::Sender<MailFrame>,
    forwards: HashMap<u64, flume::Sender<SendReceipt>>,
    next_forward: u64,
    sends: VecDeque<u64>,
}

/// One instance's mail channel at the hub. Dropping it unlinks the instance.
pub struct MailConnection<S: MailStore> {
    router: MailRouter<S>,
    endpoint: u64,
}

/// A delivery handed to an endpoint, awaiting its receipt.
struct Forward {
    endpoint: u64,
    id: u64,
    message_id: String,
    answer: flume::Receiver<SendReceipt>,
}

enum QueueRefusal {
    Full,
    Store(String),
}

enum Admission {
    Answer(SendReceipt),
    Forward(Forward),
    Queued {
        pin: AgentPin,
        row: i64,
        message_id: String,
        waiter: flume::Receiver<SendReceipt>,
        drain: bool,
    },
}

fn receipt(status: &str, message_id: &str, reason: &str) -> SendReceipt {
    SendReceipt::new(status, message_id, Some(reason))
}

fn final_receipt(receipt: &SendReceipt, message_id: &str) -> bool {
    receipt.message_id == message_id
        && matches!(
            receipt.status.as_str(),
            STATUS_QUEUED | STATUS_HELD | STATUS_REFUSED | STATUS_RATE_LIMITED
        )
}

/// Whether `peer` is one of `host`'s messaging sessions, as a roster may list it.
fn rosterable(host: &str, peer: &PeerInfo) -> bool {
    !peer.status_only
        && Route::parse(&peer.target)
            .is_ok_and(|route| route.host == host && route.session == peer.session_id)
        && peer.handle.as_deref().is_none_or(valid_handle)
}

fn join(tasks: Vec<MailTask>) -> Option<MailTask> {
    tasks.into_iter().reduce(|left, right| {
        Box::pin(async move {
            future::zip(left, right).await;
        })
    })
}

impl<S: MailStore> MailRouter<S> {
    /// A router for the hub `hub`, which pins aliases as their origin.
    pub fn new(store: S, hub: SenderNode, options: RouterOptions) -> Self {
        Self(Arc::new(Router {
            hub,
            options,
            state: Mutex::new(RouterState {
                store,
                endpoints: BTreeMap::new(),
                next_endpoint: 0,
                draining: HashSet::new(),
                waiters: HashMap::new(),
            }),
        }))
    }

    pub fn hub(&self) -> &SenderNode {
        &self.0.hub
    }

    /// Links an instance on the machine `node`, which says hello first. The
    /// hub's frames for it arrive on the receiver.
    pub fn connect(&self, node: SenderNode) -> (MailConnection<S>, flume::Receiver<MailFrame>) {
        self.connect_with(node, None)
    }

    fn connect_with(
        &self,
        node: SenderNode,
        source: Option<RosterSource>,
    ) -> (MailConnection<S>, flume::Receiver<MailFrame>) {
        let (outbound, frames) = flume::bounded(MAIL_BACKLOG);
        let mut state = lock(&self.0.state);
        let endpoint = state.next_endpoint;
        state.next_endpoint += 1;
        state.endpoints.insert(
            endpoint,
            Endpoint {
                node,
                host: None,
                roster: Vec::new(),
                conflicts: HashSet::new(),
                source,
                outbound,
                forwards: HashMap::new(),
                next_forward: 0,
                sends: VecDeque::new(),
            },
        );
        (
            MailConnection {
                router: self.clone(),
                endpoint,
            },
            frames,
        )
    }
}

impl<S: MailStore> MailConnection<S> {
    /// Handles one frame from the node. A returned task finishes the work,
    /// forwards and answers included, and must run concurrently with later
    /// frames, since a forward may wait on this very channel. An error is a
    /// protocol violation that closes the channel.
    pub fn receive(&self, frame: MailFrame) -> Result<Option<MailTask>, MailError> {
        let router = &self.router.0;
        match frame {
            MailFrame::Hello { host } => router.hello(self.endpoint, host).map(|()| None),
            MailFrame::Roster { peers } => {
                let drains = {
                    let mut state = lock(&router.state);
                    let now = (router.options.clock)();
                    state.helloed(self.endpoint)?;
                    if state.endpoints[&self.endpoint].source.is_some() {
                        return Ok(None);
                    }
                    state.apply_roster(self.endpoint, peers, now, &router.hub)
                };
                Ok(self.router.drains(drains))
            }
            MailFrame::List { id } => {
                let tasks = self.router.refresh();
                let state = lock(&router.state);
                state.helloed(self.endpoint)?;
                let peers = state.directory(id);
                state.endpoints[&self.endpoint]
                    .outbound
                    .try_send(MailFrame::Peers { id, peers })
                    .map_err(|_| MailError::Protocol(NODE_BACKLOG))?;
                drop(state);
                Ok(join(tasks))
            }
            MailFrame::Send {
                id,
                target,
                delivery,
            } => {
                let mut tasks = self.router.refresh();
                let (admission, outbound) = {
                    let mut state = lock(&router.state);
                    state.helloed(self.endpoint)?;
                    let now = (router.options.clock)();
                    let admission =
                        state.admit(self.endpoint, &target, *delivery, now, &router.options);
                    (admission, state.endpoints[&self.endpoint].outbound.clone())
                };
                tasks.push(Arc::clone(router).answer(id, admission, outbound));
                Ok(join(tasks))
            }
            MailFrame::Receipt { id, receipt } => {
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                if let Some(answer) = state
                    .endpoints
                    .get_mut(&self.endpoint)
                    .and_then(|endpoint| endpoint.forwards.remove(&id))
                {
                    let _ = answer.try_send(receipt);
                }
                Ok(None)
            }
            MailFrame::Welcome { .. }
            | MailFrame::Conflict { .. }
            | MailFrame::Peers { .. }
            | MailFrame::Sent { .. }
            | MailFrame::Deliver { .. } => Err(MailError::Protocol(HUB_FRAME)),
        }
    }
}

impl<S: MailStore> Drop for MailConnection<S> {
    fn drop(&mut self) {
        lock(&self.router.0.state).endpoints.remove(&self.endpoint);
    }
}

impl<S: MailStore> MailRouter<S> {
    /// Reads the roster of every instance in this process, outside the lock,
    /// since a host dropped meanwhile unlinks itself.
    fn refresh(&self) -> Vec<MailTask> {
        let router = &self.0;
        let sources: Vec<(u64, RosterSource)> = lock(&router.state)
            .endpoints
            .iter()
            .filter(|(_, endpoint)| endpoint.host.is_some())
            .filter_map(|(&id, endpoint)| Some((id, endpoint.source.clone()?)))
            .collect();
        let rosters: Vec<(u64, Vec<PeerInfo>)> = sources
            .into_iter()
            .map(|(id, source)| (id, source().unwrap_or_default()))
            .collect();
        let now = (router.options.clock)();
        let mut state = lock(&router.state);
        let mut drains = Vec::new();
        for (id, peers) in rosters {
            drains.extend(state.apply_roster(id, peers, now, &router.hub));
        }
        drop(state);
        self.drains(drains).into_iter().collect()
    }

    fn drains(&self, pins: Vec<AgentPin>) -> Option<MailTask> {
        join(
            pins.into_iter()
                .map(|pin| Arc::clone(&self.0).drain(pin))
                .collect(),
        )
    }
}

impl<S: MailStore> Router<S> {
    fn hello(&self, endpoint: u64, host: String) -> Result<(), MailError> {
        let mut state = lock(&self.state);
        if state.endpoints[&endpoint].host.is_some() {
            return Err(MailError::Protocol(HELLO_TWICE));
        }
        if !valid_token(&host) {
            return Err(MailError::Protocol(INVALID_HOST));
        }
        if state
            .endpoints
            .values()
            .any(|linked| linked.host.as_deref() == Some(&host))
        {
            return Err(MailError::Protocol(HOST_LINKED));
        }
        let now = (self.options.clock)();
        let cutoff = now.saturating_sub(PIN_RETENTION.as_millis() as u64);
        match state.store.prune(cutoff) {
            Ok(0) => {}
            Ok(pruned) => tracing::debug!(pruned, "pruned messaging names unseen for 30 days"),
            Err(error) => warn!(%error, "messaging names not pruned"),
        }
        let linked = state
            .endpoints
            .get_mut(&endpoint)
            .ok_or(MailError::Protocol(HELLO_FIRST))?;
        linked.host = Some(host);
        linked
            .outbound
            .try_send(MailFrame::Welcome {
                node: linked.node.id.clone(),
                label: linked.node.label.clone(),
            })
            .map_err(|_| MailError::Protocol(NODE_BACKLOG))
    }

    /// Answers the send `id` once `admission` settles.
    fn answer(
        self: Arc<Self>,
        id: u64,
        admission: Admission,
        outbound: flume::Sender<MailFrame>,
    ) -> MailTask {
        Box::pin(async move {
            let receipt = match admission {
                Admission::Answer(receipt) => receipt,
                Admission::Forward(forward) => {
                    let message_id = forward.message_id.clone();
                    self.forwarded(forward)
                        .await
                        .unwrap_or_else(|| receipt(STATUS_UNKNOWN, &message_id, NO_ANSWER))
                }
                Admission::Queued {
                    pin,
                    row,
                    message_id,
                    waiter,
                    drain,
                } => {
                    let waited = async {
                        let answer = self.within(async { waiter.recv_async().await.ok() }).await;
                        lock(&self.state).waiters.remove(&row);
                        answer.unwrap_or_else(|| receipt(STATUS_QUEUED, &message_id, QUEUED_AT_HUB))
                    };
                    if drain {
                        future::zip(waited, Arc::clone(&self).drain(pin)).await.0
                    } else {
                        waited.await
                    }
                }
            };
            let _ = outbound.send_async(MailFrame::Sent { id, receipt }).await;
        })
    }

    async fn within<T>(&self, answer: impl Future<Output = Option<T>>) -> Option<T> {
        let timeout = (self.options.forward_timeout)();
        future::or(answer, async {
            timeout.await;
            None
        })
        .await
    }

    /// The recipient's final receipt for `forward`, or `None` when its link
    /// went or it did not answer in time.
    async fn forwarded(&self, forward: Forward) -> Option<SendReceipt> {
        let answer = self
            .within(async { forward.answer.recv_async().await.ok() })
            .await;
        if let Some(endpoint) = lock(&self.state).endpoints.get_mut(&forward.endpoint) {
            endpoint.forwards.remove(&forward.id);
        }
        answer.filter(|receipt| final_receipt(receipt, &forward.message_id))
    }

    /// Hands `pin`'s queued mail to its holder in row order, one at a time,
    /// until none is left or a forward settles nothing.
    fn drain(self: Arc<Self>, pin: AgentPin) -> MailTask {
        Box::pin(async move {
            loop {
                let now = (self.options.clock)();
                let Some((row, forward)) = lock(&self.state).next_forward(&pin, now) else {
                    return;
                };
                let settled = self.forwarded(forward).await;
                let mut state = lock(&self.state);
                let Some(settled) = settled else {
                    state.stop_drain(&pin.agent);
                    return;
                };
                if let Err(error) = state.store.delete(row) {
                    warn!(%error, row, "delivered mail stays queued");
                    state.stop_drain(&pin.agent);
                    return;
                }
                if let Some((_, waiter)) = state.waiters.remove(&row) {
                    let _ = waiter.try_send(settled);
                }
            }
        })
    }
}

impl<S: MailStore> RouterState<S> {
    fn helloed(&self, endpoint: u64) -> Result<(), MailError> {
        match self.endpoints.get(&endpoint) {
            Some(linked) if linked.host.is_some() => Ok(()),
            _ => Err(MailError::Protocol(HELLO_FIRST)),
        }
    }

    fn label_of(&self, node: &str) -> String {
        self.endpoints
            .values()
            .find(|endpoint| endpoint.node.id == node)
            .map_or_else(|| node.to_owned(), |endpoint| endpoint.node.label.clone())
    }

    /// Replaces `endpoint`'s roster with `peers`: pins the aliases nobody
    /// holds, notes those pinned elsewhere, and answers the pins that came
    /// back with mail waiting, which the caller drains.
    fn apply_roster(
        &mut self,
        endpoint: u64,
        mut peers: Vec<PeerInfo>,
        now: u64,
        hub: &SenderNode,
    ) -> Vec<AgentPin> {
        let Some(linked) = self.endpoints.get(&endpoint) else {
            return Vec::new();
        };
        let Some(host) = linked.host.clone() else {
            return Vec::new();
        };
        peers.retain(|peer| rosterable(&host, peer));
        peers.truncate(MAX_SESSIONS);
        if peers == linked.roster {
            return Vec::new();
        }
        let node = linked.node.id.clone();
        let shown: HashSet<String> = linked
            .roster
            .iter()
            .filter_map(|peer| peer.handle.clone())
            .filter(|handle| !linked.conflicts.contains(handle))
            .collect();
        let known_conflicts = linked.conflicts.clone();
        let mut conflicts = HashSet::new();
        let mut notices = Vec::new();
        let mut returned = Vec::new();
        for peer in &peers {
            let Some(alias) = &peer.handle else {
                continue;
            };
            match self.store.pin(alias) {
                Ok(None) => {
                    let pin = AgentPin {
                        agent: AgentId::generate(),
                        alias: alias.clone(),
                        node: node.clone(),
                        origin_hub: hub.id.clone(),
                        generated: generated_handles(peer.session_id).any(|name| name == *alias),
                        created_ms: now,
                        seen_ms: now,
                    };
                    if let Err(error) = self.store.insert_pin(&pin) {
                        warn!(%error, alias, "messaging name not pinned");
                    }
                }
                Ok(Some(pin)) if pin.node == node => {
                    if let Err(error) = self.store.touch(&pin.agent, now) {
                        warn!(%error, alias, "messaging name not touched");
                    }
                    if !shown.contains(alias) {
                        returned.push(pin);
                    }
                }
                Ok(Some(pin)) => {
                    conflicts.insert(alias.clone());
                    if !known_conflicts.contains(alias) {
                        notices.push(MailFrame::Conflict {
                            session: peer.session_id,
                            handle: alias.clone(),
                            holder: self.label_of(&pin.node),
                        });
                    }
                }
                Err(error) => warn!(%error, alias, "messaging name not read"),
            }
        }
        let Some(linked) = self.endpoints.get_mut(&endpoint) else {
            return Vec::new();
        };
        linked.roster = peers;
        linked.conflicts = conflicts;
        for notice in notices {
            let _ = linked.outbound.try_send(notice);
        }
        returned
            .into_iter()
            .filter(|pin| {
                self.store
                    .counts(&pin.agent)
                    .is_ok_and(|counts| counts.agent > 0)
                    && self.draining.insert(pin.agent)
            })
            .collect()
    }

    fn directory(&self, id: u64) -> Vec<PeerInfo> {
        let mut peers: Vec<PeerInfo> = self
            .endpoints
            .values()
            .flat_map(|endpoint| {
                endpoint.roster.iter().cloned().map(|mut peer| {
                    peer.handle
                        .take_if(|handle| endpoint.conflicts.contains(handle.as_str()));
                    peer
                })
            })
            .take(MAX_DIRECTORY)
            .collect();
        fit_peers(&mut peers, |peers| MailFrame::Peers { id, peers });
        peers
    }

    /// The live session holding `pin`'s alias, by endpoint and route.
    fn holder(&self, pin: &AgentPin) -> Option<(u64, String)> {
        self.endpoints
            .iter()
            .filter(|(_, endpoint)| {
                endpoint.node.id == pin.node && !endpoint.conflicts.contains(&pin.alias)
            })
            .find_map(|(&id, endpoint)| {
                endpoint
                    .roster
                    .iter()
                    .find(|peer| peer.handle.as_deref() == Some(&pin.alias))
                    .map(|peer| (id, peer.target.clone()))
            })
    }

    fn forward(&mut self, endpoint: u64, delivery: Delivery) -> Option<Forward> {
        let linked = self.endpoints.get_mut(&endpoint)?;
        let id = linked.next_forward;
        linked.next_forward += 1;
        let message_id = delivery.message_id.clone();
        linked
            .outbound
            .try_send(MailFrame::Deliver {
                id,
                delivery: Box::new(delivery),
            })
            .ok()?;
        let (answer, answered) = flume::bounded(1);
        linked.forwards.insert(id, answer);
        Some(Forward {
            endpoint,
            id,
            message_id,
            answer: answered,
        })
    }

    fn expire(&mut self, now: u64) {
        match self.store.expire(now) {
            Ok(0) => {}
            Ok(expired) => warn!(expired, "undelivered mail expired after 7 days"),
            Err(error) => warn!(%error, "expired mail not dropped"),
        }
    }

    /// The next row of `pin`'s queue handed to its holder, or `None` once
    /// there is none or no holder, which ends the drain.
    fn next_forward(&mut self, pin: &AgentPin, now: u64) -> Option<(i64, Forward)> {
        self.expire(now);
        loop {
            let next = match self.store.queued(&pin.agent) {
                Ok(queued) => queued.into_iter().next(),
                Err(error) => {
                    warn!(%error, alias = pin.alias, "queued mail not read");
                    None
                }
            };
            let Some((queued, (endpoint, route))) = next.zip(self.holder(pin)) else {
                self.stop_drain(&pin.agent);
                return None;
            };
            let Ok(mut delivery) = serde_json::from_str::<Delivery>(&queued.mail.delivery) else {
                warn!(row = queued.id, "unreadable queued mail dropped");
                let _ = self.store.delete(queued.id);
                self.waiters.remove(&queued.id);
                continue;
            };
            delivery.target = route;
            if let Err(error) = self.store.attempted(queued.id) {
                warn!(%error, row = queued.id, "mail attempt not counted");
            }
            let Some(forward) = self.forward(endpoint, delivery) else {
                self.stop_drain(&pin.agent);
                return None;
            };
            return Some((queued.id, forward));
        }
    }

    /// Ends `agent`'s drain; its waiting senders hear the mail is queued.
    fn stop_drain(&mut self, agent: &AgentId) {
        self.draining.remove(agent);
        self.waiters.retain(|_, (waiting, _)| waiting != agent);
    }

    fn admit(
        &mut self,
        endpoint: u64,
        target: &str,
        mut delivery: Delivery,
        now: u64,
        options: &RouterOptions,
    ) -> Admission {
        let message_id = delivery.message_id.clone();
        let answer =
            |status: &str, reason: &str| Admission::Answer(receipt(status, &message_id, reason));
        let Some(linked) = self.endpoints.get_mut(&endpoint) else {
            return answer(STATUS_UNAVAILABLE, HELLO_FIRST);
        };
        let window = now.saturating_sub(SEND_WINDOW.as_millis() as u64);
        while linked.sends.front().is_some_and(|&sent| sent <= window) {
            linked.sends.pop_front();
        }
        if linked.sends.len() >= options.max_sends_per_minute {
            return answer(STATUS_RATE_LIMITED, HUB_RATE_LIMITED);
        }
        linked.sends.push_back(now);
        let sender = delivery.sender.route.target();
        if delivery.sender.external
            || linked.host.as_deref() != Some(delivery.sender.route.host.as_str())
            || !linked.roster.iter().any(|peer| peer.target == sender)
        {
            return answer(STATUS_REFUSED, NOT_ATTESTED);
        }
        delivery.sender.node = Some(linked.node.clone());
        if !delivery.has_valid_metadata() {
            return answer(STATUS_REFUSED, INVALID_MAIL);
        }
        delivery.target = target.to_owned();
        let Some(alias) = target.strip_prefix(HANDLE_PREFIX) else {
            let Ok(route) = Route::parse(target) else {
                return answer(STATUS_REFUSED, INVALID_TARGET);
            };
            let Some(recipient) = self.endpoints.iter().find_map(|(&id, linked)| {
                (linked.host.as_deref() == Some(route.host.as_str())
                    && linked.roster.iter().any(|peer| peer.target == target))
                .then_some(id)
            }) else {
                return answer(STATUS_REFUSED, STALE_TARGET);
            };
            return match self.forward(recipient, delivery) {
                Some(forward) => Admission::Forward(forward),
                None => answer(STATUS_UNAVAILABLE, RECIPIENT_BACKLOG),
            };
        };
        if parse_handle(alias).is_err() {
            return answer(STATUS_REFUSED, INVALID_HANDLE);
        }
        self.expire(now);
        match self.queue(alias, sender, delivery, now) {
            Ok(Some((pin, row))) => {
                let (waiting, waiter) = flume::bounded(1);
                self.waiters.insert(row, (pin.agent, waiting));
                let drain = self.draining.insert(pin.agent);
                Admission::Queued {
                    pin,
                    row,
                    message_id: message_id.clone(),
                    waiter,
                    drain,
                }
            }
            Ok(None) => answer(STATUS_REFUSED, UNKNOWN_HANDLE),
            Err(QueueRefusal::Full) => answer(STATUS_REFUSED, HUB_FULL),
            Err(QueueRefusal::Store(error)) => {
                warn!(%error, alias, "mail not queued");
                answer(STATUS_UNAVAILABLE, HUB_STORE)
            }
        }
    }

    /// Queues `delivery` for `alias`'s agent, or finds it queued by an
    /// earlier attempt. `None` when no machine ever showed the alias.
    fn queue(
        &mut self,
        alias: &str,
        sender_route: String,
        delivery: Delivery,
        now: u64,
    ) -> Result<Option<(AgentPin, i64)>, QueueRefusal> {
        let Some(pin) = self.store.pin(alias).map_err(QueueRefusal::Store)? else {
            return Ok(None);
        };
        if let Some(row) = self
            .store
            .queued_id(&sender_route, &delivery.message_id)
            .map_err(QueueRefusal::Store)?
        {
            return Ok(Some((pin, row)));
        }
        let counts = self.store.counts(&pin.agent).map_err(QueueRefusal::Store)?;
        if counts.agent >= MAX_AGENT_MAIL || counts.total >= MAX_HUB_MAIL {
            return Err(QueueRefusal::Full);
        }
        let mail = NewMail {
            agent: pin.agent,
            sender_route,
            message_id: delivery.message_id.clone(),
            delivery: serde_json::to_string(&delivery)
                .map_err(|error| QueueRefusal::Store(error.to_string()))?,
            created_ms: now,
            expires_ms: now.saturating_add(MAIL_RETENTION.as_millis() as u64),
        };
        let row = self.store.enqueue(&mail).map_err(QueueRefusal::Store)?;
        Ok(Some((pin, row)))
    }
}

/// Links `host` to `router` in this process, as the hub's own machine.
pub fn attach_local<S: MailStore>(router: &MailRouter<S>, host: &PeerHost) -> Result<(), String> {
    let weak = host.downgrade();
    let source: RosterSource = Arc::new(move || weak.upgrade().map(|host| host.mail_roster()));
    let (connection, inbound) = router.connect_with(router.hub().clone(), Some(source));
    connection
        .receive(host.mail_hello())
        .map_err(|error| error.to_string())?;
    let Ok(MailFrame::Welcome { node, label }) = inbound.try_recv() else {
        return Err("The messaging hub did not welcome this instance".into());
    };
    let (outbound, frames) = flume::bounded(MAIL_BACKLOG);
    let pump = smol::spawn(async move {
        while let Ok(frame) = frames.recv_async().await {
            match connection.receive(frame) {
                Ok(Some(task)) => smol::spawn(task).detach(),
                Ok(None) => {}
                Err(error) => {
                    warn!(%error, "mail channel closed");
                    break;
                }
            }
        }
    });
    MailClient::link(
        host,
        SenderNode { id: node, label },
        (outbound, inbound),
        Some(pump),
        true,
    );
    Ok(())
}

/// The in-memory hub every host started in `directory` links to, as if one
/// `caudra serve` ran on this machine.
#[cfg(debug_assertions)]
pub(super) fn loopback(directory: &Path) -> MailRouter<MemoryMailStore> {
    let mut loopbacks = lock(LOOPBACKS.get_or_init(Mutex::default));
    loopbacks.retain(|_, router| router.strong_count() > 0);
    if let Some(router) = loopbacks.get(directory).and_then(Weak::upgrade) {
        return MailRouter(router);
    }
    let router = MailRouter::new(
        MemoryMailStore::default(),
        SenderNode {
            id: LOOPBACK_NODE.into(),
            label: LOOPBACK_LABEL.into(),
        },
        RouterOptions::default(),
    );
    loopbacks.insert(directory.to_owned(), Arc::downgrade(&router.0));
    router
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use caudra_config::InboundPolicy;
    use caudra_providers::PeerAudience;
    use caudra_storage::id::{AgentId, SessionId};
    use caudra_storage::sessions::PermissionMode;
    use futures_lite::future;
    use test_case::test_case;

    use super::{
        HELLO_FIRST, HUB_FULL, HUB_RATE_LIMITED, MAIL_RETENTION, MAX_AGENT_MAIL, MAX_HUB_MAIL,
        MailConnection, MailRouter, MailTask, MemoryMailStore, NO_ANSWER, NOT_ATTESTED, NewMail,
        QUEUED_AT_HUB, QueuedMail, RouterOptions,
    };
    use crate::peers::mail::{MailError, MailFrame, SenderNode};
    use crate::peers::{
        Delivery, PeerInfo, Route, STALE_TARGET, STATUS_QUEUED, STATUS_RATE_LIMITED,
        STATUS_REFUSED, STATUS_UNKNOWN, SendReceipt, Sender, UNKNOWN_HANDLE, WireMode,
        handle_address, lock, token, wall_ms,
    };

    const HUB: &str = "hub";
    const NODE: &str = "laptop";
    const OTHER_NODE: &str = "desktop";
    const ALIAS: &str = "ci-watcher";
    const MISSING_ALIAS: &str = "nobody-here";
    const TEXT: &str = "The nightly build failed";
    const NAME: &str = "peer";
    const FORGED_NODE: &str = "forged";
    const ROUNDS: usize = 3;

    enum Timeout {
        Never,
        Immediate,
    }

    struct Hub {
        router: MailRouter<MemoryMailStore>,
        clock: Arc<AtomicU64>,
    }

    impl Hub {
        fn new(timeout: Timeout, max_sends_per_minute: usize) -> Self {
            let clock = Arc::new(AtomicU64::new(wall_ms()));
            let now = Arc::clone(&clock);
            let options = RouterOptions {
                clock: Arc::new(move || now.load(Ordering::Relaxed)),
                forward_timeout: Arc::new(move || -> MailTask {
                    match timeout {
                        Timeout::Never => Box::pin(future::pending()),
                        Timeout::Immediate => Box::pin(future::ready(())),
                    }
                }),
                max_sends_per_minute,
            };
            Self {
                router: MailRouter::new(MemoryMailStore::default(), node(HUB), options),
                clock,
            }
        }

        fn default() -> Self {
            Self::new(Timeout::Never, super::MAX_SENDS_PER_MINUTE)
        }

        fn advance(&self, by: u64) {
            self.clock.fetch_add(by, Ordering::Relaxed);
        }
    }

    fn node(id: &str) -> SenderNode {
        SenderNode {
            id: id.into(),
            label: format!("{id} machine"),
        }
    }

    fn route(host: &str) -> Route {
        Route {
            host: host.into(),
            session: SessionId::generate(),
            generation: token().unwrap(),
        }
    }

    fn peer(route: &Route, handle: Option<&str>) -> PeerInfo {
        PeerInfo {
            target: route.target(),
            session_id: route.session,
            name: NAME.into(),
            handle: handle.map(str::to_owned),
            cwd: PathBuf::from("/"),
            busy: false,
            blocked: false,
            inbound: InboundPolicy::Auto,
            topics: Vec::new(),
            broadcasts: false,
            groups: Vec::new(),
            status: None,
            status_only: false,
        }
    }

    fn delivery(from: &Route) -> Delivery {
        Delivery {
            message_id: token().unwrap(),
            issued_ms: wall_ms(),
            target: String::new(),
            sender: Sender {
                route: from.clone(),
                name: NAME.into(),
                handle: None,
                canonical_cwd: None,
                mode: WireMode::Build,
                permission_mode: PermissionMode::Ask,
                external: false,
                automation: None,
                node: Some(node(FORGED_NODE)),
            },
            text: TEXT.into(),
            reply_to: None,
            reply_sender: None,
            audience: PeerAudience::Direct,
        }
    }

    fn run(task: Option<MailTask>) {
        if let Some(task) = task {
            smol::spawn(task).detach();
        }
    }

    /// A linked instance with one session, which answers to `handle`.
    struct Node {
        connection: MailConnection<MemoryMailStore>,
        frames: flume::Receiver<MailFrame>,
        route: Route,
        next_send: u64,
    }

    impl Node {
        fn link(hub: &Hub, id: &str, handle: Option<&str>) -> Self {
            let (connection, frames) = hub.router.connect(node(id));
            let host = token().unwrap();
            let route = route(&host);
            let mut linked = Self {
                connection,
                frames,
                route,
                next_send: 0,
            };
            linked.receive(MailFrame::Hello { host });
            assert!(matches!(linked.next(), MailFrame::Welcome { node, .. } if node == id));
            linked.roster(handle);
            linked
        }

        fn roster(&mut self, handle: Option<&str>) {
            let peers = vec![peer(&self.route, handle)];
            self.receive(MailFrame::Roster { peers });
        }

        fn receive(&self, frame: MailFrame) {
            run(self.connection.receive(frame).unwrap());
        }

        fn next(&self) -> MailFrame {
            smol::block_on(self.frames.recv_async()).unwrap()
        }

        /// Sends `delivery` to `target` without waiting for the answer.
        fn send(&mut self, target: &str, delivery: Delivery) -> u64 {
            self.next_send += 1;
            self.receive(MailFrame::Send {
                id: self.next_send,
                target: target.into(),
                delivery: Box::new(delivery),
            });
            self.next_send
        }

        fn sent(&self) -> SendReceipt {
            match self.next() {
                MailFrame::Sent { receipt, .. } => receipt,
                frame => panic!("expected an answer, got {frame:?}"),
            }
        }

        fn delivered(&self) -> (u64, Delivery) {
            match self.next() {
                MailFrame::Deliver { id, delivery } => (id, *delivery),
                frame => panic!("expected a delivery, got {frame:?}"),
            }
        }

        fn answer(&self, id: u64, delivery: &Delivery) {
            self.receive(MailFrame::Receipt {
                id,
                receipt: SendReceipt::new(STATUS_QUEUED, &delivery.message_id, None),
            });
        }
    }

    fn reason(receipt: &SendReceipt) -> (&str, Option<&str>) {
        (receipt.status.as_str(), receipt.reason.as_deref())
    }

    #[test]
    fn a_node_says_hello_before_anything_else() {
        let hub = Hub::default();
        let (connection, _frames) = hub.router.connect(node(NODE));
        let refused = connection.receive(MailFrame::List { id: 1 });
        assert!(matches!(refused, Err(MailError::Protocol(reason)) if reason == HELLO_FIRST));
    }

    #[test_case(true; "another_host")]
    #[test_case(false; "unlisted_session")]
    fn a_sender_the_link_does_not_list_is_refused(forged_host: bool) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let from = if forged_host {
            route(&token().unwrap())
        } else {
            route(&sender.route.host)
        };
        sender.send(&recipient.route.target(), delivery(&from));
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(NOT_ATTESTED)));
    }

    #[test]
    fn the_hub_attests_the_machine_a_message_came_from() {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        sender.send(&recipient.route.target(), sent.clone());
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        assert_eq!(received.sender.node, Some(node(NODE)));
        assert_eq!(received.target, recipient.route.target());
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
    }

    #[test]
    fn an_alias_pinned_to_another_machine_conflicts_and_leaves_the_directory() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let claimant = Node::link(&hub, OTHER_NODE, Some(ALIAS));
        assert!(matches!(
            claimant.next(),
            MailFrame::Conflict { handle, holder: label, .. }
                if handle == ALIAS && label == node(NODE).label
        ));
        claimant.receive(MailFrame::List { id: 1 });
        let MailFrame::Peers { peers, .. } = claimant.next() else {
            panic!("expected the directory");
        };
        let handles: Vec<_> = peers
            .iter()
            .map(|peer| (peer.target.clone(), peer.handle.clone()))
            .collect();
        assert_eq!(
            handles,
            [
                (holder.route.target(), Some(ALIAS.to_owned())),
                (claimant.route.target(), None),
            ]
        );
    }

    #[test]
    fn mail_for_an_alias_gone_offline_waits_and_drains_in_order() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        drop(holder);
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent: Vec<Delivery> = (0..ROUNDS).map(|_| delivery(&sender.route)).collect();
        for delivery in &sent {
            sender.send(&handle_address(ALIAS), delivery.clone());
            assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        }
        let back = Node::link(&hub, NODE, Some(ALIAS));
        for delivery in &sent {
            let (id, received) = back.delivered();
            assert_eq!(received.message_id, delivery.message_id);
            assert_eq!(received.target, back.route.target());
            back.answer(id, &received);
        }
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received) = back.delivered();
        back.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
    }

    #[test]
    fn mail_past_its_retention_is_dropped() {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        hub.advance(MAIL_RETENTION.as_millis() as u64);
        let fresh = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), fresh.clone());
        sender.sent();
        let back = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received) = back.delivered();
        assert_eq!(received.message_id, fresh.message_id);
        back.answer(id, &received);
    }

    #[test]
    fn the_queue_refuses_mail_past_an_agents_cap() {
        let hub = Hub::new(Timeout::Never, usize::MAX);
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        for _ in 0..MAX_AGENT_MAIL {
            sender.send(&handle_address(ALIAS), delivery(&sender.route));
            sender.sent();
        }
        let first = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), first);
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(HUB_FULL)));
    }

    #[test]
    fn the_queue_refuses_mail_past_the_hubs_cap() {
        let hub = Hub::new(Timeout::Never, usize::MAX);
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let others = AgentId::generate();
        let mut state = lock(&hub.router.0.state);
        let store = &mut state.store;
        for id in 1..MAX_HUB_MAIL as i64 {
            let mail = NewMail {
                agent: others,
                sender_route: sender.route.target(),
                message_id: token().unwrap(),
                delivery: String::new(),
                created_ms: wall_ms(),
                expires_ms: u64::MAX,
            };
            store.queue.insert(
                id,
                QueuedMail {
                    id,
                    mail,
                    attempts: 0,
                },
            );
        }
        store.next_id = store.queue.len() as i64;
        drop(state);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(HUB_FULL)));
    }

    #[test]
    fn a_retry_finds_its_queued_mail_rather_than_queueing_it_again() {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        for _ in 0..ROUNDS {
            sender.send(&handle_address(ALIAS), sent.clone());
            sender.sent();
        }
        assert_eq!(lock(&hub.router.0.state).store.queue.len(), 1);
    }

    #[test]
    fn an_instance_past_its_send_rate_is_limited() {
        let hub = Hub::new(Timeout::Never, 1);
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, Some(ALIAS));
        sender.send(&recipient.route.target(), delivery(&sender.route));
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        sender.sent();
        sender.send(&recipient.route.target(), delivery(&sender.route));
        assert_eq!(
            reason(&sender.sent()),
            (STATUS_RATE_LIMITED, Some(HUB_RATE_LIMITED))
        );
    }

    #[test_case(true, STATUS_QUEUED, QUEUED_AT_HUB; "alias_mail_stays_queued")]
    #[test_case(false, STATUS_UNKNOWN, NO_ANSWER; "route_mail_is_unknown")]
    fn a_recipient_that_does_not_answer_in_time(alias: bool, status: &str, why: &str) {
        let hub = Hub::new(Timeout::Immediate, super::MAX_SENDS_PER_MINUTE);
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, Some(ALIAS));
        let target = if alias {
            handle_address(ALIAS)
        } else {
            recipient.route.target()
        };
        sender.send(&target, delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (status, Some(why)));
        recipient.delivered();
    }

    #[test_case(true; "alias_nobody_showed")]
    #[test_case(false; "gone_instance")]
    fn mail_without_a_recipient_is_refused(alias: bool) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let (target, why) = if alias {
            (handle_address(MISSING_ALIAS), UNKNOWN_HANDLE)
        } else {
            (route(&token().unwrap()).target(), STALE_TARGET)
        };
        sender.send(&target, delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(why)));
    }
}
