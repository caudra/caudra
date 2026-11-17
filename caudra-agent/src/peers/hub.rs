//! The hub's mail router: it attests senders, keeps the directory of every
//! linked instance's sessions, pins aliases to machines, grants each live
//! alias to one session, and keeps durable mail for `@alias` sends until the
//! alias is reachable. It never applies inbound policy; the receiving node
//! does. Storage sits behind [`MailStore`], and transports drive a
//! [`MailConnection`] per channel. Senders outside every session reach it
//! through [`MailRouter::admit_external`] and [`MailCommand`]s.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
#[cfg(debug_assertions)]
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(debug_assertions)]
use std::sync::{OnceLock, Weak};
use std::time::Duration;

use async_io::Timer;
use caudra_storage::id::{AgentId, SessionId};
use futures_lite::future;
use tracing::warn;

pub use super::hub_store::SqliteMailStore;
pub use command::{ExternalSender, HubHistory};

use super::mail::{
    MAIL_BACKLOG, MailClient, MailError, MailFrame, MailFuture, SenderNode, fit_peers,
};

mod command;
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
pub const ALIAS_HELD: &str = "The hub granted this messaging name to a live session on";
pub const TOO_MANY_CLAIMS: &str =
    "This instance claimed as many messaging names as it may before its sessions list them";
const HELLO_FIRST: &str = "A node says hello before anything else";
const HELLO_TWICE: &str = "A node says hello once";
const INVALID_HOST: &str = "A node's hello names an invalid host token";
const HOST_LINKED: &str = "Another mail channel already speaks for this host";
const HUB_FRAME: &str = "A node sent a frame only the hub sends";
const NODE_BACKLOG: &str = "The node is not reading its mail channel";
#[cfg(debug_assertions)]
pub(super) const LOOPBACK_NODE: &str = "loopback";
#[cfg(debug_assertions)]
pub(super) const LOOPBACK_LABEL: &str = "this machine";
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

/// The one live session the hub grants an alias to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    endpoint: u64,
    session: SessionId,
    /// The endpoint's roster shows it; until then a claim reserved it.
    listed: bool,
}

/// Why the hub did not grant an alias.
enum Refusal {
    /// Pinned to another machine or held by another live session there,
    /// whose label it names.
    Held(String),
    Store(String),
}

impl Refusal {
    fn reason(self) -> String {
        match self {
            Self::Held(holder) => format!("{ALIAS_HELD} {holder}"),
            Self::Store(error) => {
                warn!(%error, "messaging name not claimed");
                HUB_STORE.into()
            }
        }
    }
}

impl<S: MailStore> Clone for MailRouter<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

struct Router<S> {
    hub: SenderNode,
    options: RouterOptions,
    history: Option<HubHistory>,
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
    /// The session each live alias is granted to.
    owners: HashMap<String, Owner>,
}

struct Endpoint {
    node: SenderNode,
    host: Option<String>,
    roster: Vec<PeerInfo>,
    /// Handles in the roster the hub granted to another session, as last told.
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
    Route::parse(&peer.target)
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
    /// A router for the hub `hub`, which pins aliases as their origin. It
    /// refuses senders outside every session, having no history to record
    /// their mail in.
    pub fn new(store: S, hub: SenderNode, options: RouterOptions) -> Self {
        Self::build(store, hub, options, None)
    }

    /// A router that also takes mail from outside every session and answers
    /// [`MailCommand`]s, recording into and reading from `history`.
    pub fn with_history(
        store: S,
        hub: SenderNode,
        options: RouterOptions,
        history: HubHistory,
    ) -> Self {
        Self::build(store, hub, options, Some(history))
    }

    fn build(
        store: S,
        hub: SenderNode,
        options: RouterOptions,
        history: Option<HubHistory>,
    ) -> Self {
        Self(Arc::new(Router {
            hub,
            options,
            history,
            state: Mutex::new(RouterState {
                store,
                endpoints: BTreeMap::new(),
                next_endpoint: 0,
                draining: HashSet::new(),
                waiters: HashMap::new(),
                owners: HashMap::new(),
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
            MailFrame::Claim {
                id,
                session,
                handle,
            } => {
                let tasks = self.router.refresh();
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                let refusal = parse_handle(&handle).err().or_else(|| {
                    let now = (router.options.clock)();
                    state
                        .claim(self.endpoint, session, &handle, now, &router.hub)
                        .err()
                });
                state.endpoints[&self.endpoint]
                    .outbound
                    .try_send(MailFrame::Claimed { id, refusal })
                    .map_err(|_| MailError::Protocol(NODE_BACKLOG))?;
                drop(state);
                Ok(join(tasks))
            }
            MailFrame::Command { id, command } => {
                let (node, outbound) = {
                    let state = lock(&router.state);
                    state.helloed(self.endpoint)?;
                    let endpoint = &state.endpoints[&self.endpoint];
                    (endpoint.node.clone(), endpoint.outbound.clone())
                };
                let router = self.router.clone();
                Ok(Some(Box::pin(async move {
                    let mut answer = router.command(node, *command).await;
                    answer.fit(id);
                    let answer = Box::new(answer);
                    let _ = outbound.send_async(MailFrame::Answer { id, answer }).await;
                })))
            }
            MailFrame::Welcome { .. }
            | MailFrame::Conflict { .. }
            | MailFrame::Peers { .. }
            | MailFrame::Sent { .. }
            | MailFrame::Deliver { .. }
            | MailFrame::Claimed { .. }
            | MailFrame::Answer { .. } => Err(MailError::Protocol(HUB_FRAME)),
        }
    }
}

impl<S: MailStore> Drop for MailConnection<S> {
    /// Unlinks the instance and passes each alias it held to a session
    /// waiting for it, whose mail drains on the next send to it.
    fn drop(&mut self) {
        let mut state = lock(&self.router.0.state);
        state.endpoints.remove(&self.endpoint);
        let released: Vec<String> = state
            .owners
            .iter()
            .filter(|(_, owner)| owner.endpoint == self.endpoint)
            .map(|(alias, _)| alias.clone())
            .collect();
        for alias in released {
            state.owners.remove(&alias);
            state.promote(&alias);
        }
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
            let receipt = self.settle(admission).await;
            let _ = outbound.send_async(MailFrame::Sent { id, receipt }).await;
        })
    }

    /// The receipt `admission` comes to.
    async fn settle(self: Arc<Self>, admission: Admission) -> SendReceipt {
        match admission {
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
        }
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

    /// Grants `alias` to `session` of `endpoint`, pinning it to the
    /// endpoint's machine when no machine holds it yet. `listed` says the
    /// endpoint's roster shows it.
    fn grant(
        &mut self,
        endpoint: u64,
        session: SessionId,
        alias: &str,
        listed: bool,
        now: u64,
        hub: &SenderNode,
    ) -> Result<AgentPin, Refusal> {
        let node = self.endpoints[&endpoint].node.id.clone();
        let pin = match self.store.pin(alias).map_err(Refusal::Store)? {
            Some(pin) if pin.node != node => return Err(Refusal::Held(self.label_of(&pin.node))),
            Some(pin) => pin,
            None => {
                let pin = AgentPin {
                    agent: AgentId::generate(),
                    alias: alias.to_owned(),
                    node,
                    origin_hub: hub.id.clone(),
                    generated: generated_handles(session).any(|name| name == alias),
                    created_ms: now,
                    seen_ms: now,
                };
                self.store.insert_pin(&pin).map_err(Refusal::Store)?;
                pin
            }
        };
        match self.owners.get(alias).copied() {
            Some(owner) if (owner.endpoint, owner.session) != (endpoint, session) => {
                let holder = self
                    .endpoints
                    .get(&owner.endpoint)
                    .map_or_else(|| pin.node.clone(), |holder| holder.node.label.clone());
                Err(Refusal::Held(holder))
            }
            owner => {
                self.owners.insert(
                    alias.to_owned(),
                    Owner {
                        endpoint,
                        session,
                        listed: listed || owner.is_some_and(|owner| owner.listed),
                    },
                );
                Ok(pin)
            }
        }
    }

    /// Reserves `alias` for `session` of `endpoint` before its roster shows
    /// it, answering why not.
    fn claim(
        &mut self,
        endpoint: u64,
        session: SessionId,
        alias: &str,
        now: u64,
        hub: &SenderNode,
    ) -> Result<(), String> {
        let reserved = self
            .owners
            .iter()
            .filter(|(held, owner)| {
                owner.endpoint == endpoint && !owner.listed && held.as_str() != alias
            })
            .count();
        if reserved >= MAX_SESSIONS {
            return Err(TOO_MANY_CLAIMS.into());
        }
        self.grant(endpoint, session, alias, false, now, hub)
            .map(drop)
            .map_err(Refusal::reason)
    }

    /// Grants a released `alias` to a session whose roster shows it on the
    /// machine it is pinned to, answering its pin.
    fn promote(&mut self, alias: &str) -> Option<AgentPin> {
        let pin = self.store.pin(alias).ok().flatten()?;
        let (endpoint, session) = self.endpoints.iter().find_map(|(&id, endpoint)| {
            let session = endpoint
                .roster
                .iter()
                .find(|peer| peer.handle.as_deref() == Some(alias))?
                .session_id;
            (endpoint.node.id == pin.node).then_some((id, session))
        })?;
        self.owners.insert(
            alias.to_owned(),
            Owner {
                endpoint,
                session,
                listed: true,
            },
        );
        if let Some(endpoint) = self.endpoints.get_mut(&endpoint) {
            endpoint.conflicts.remove(alias);
        }
        Some(pin)
    }

    /// Replaces `endpoint`'s roster with `peers`: releases the aliases it no
    /// longer shows, grants those nobody else holds, notes those held
    /// elsewhere, and answers the pins that came back with mail waiting,
    /// which the caller drains.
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
        let known_conflicts = linked.conflicts.clone();
        let shows = |session: SessionId, alias: &str| {
            peers
                .iter()
                .any(|peer| peer.session_id == session && peer.handle.as_deref() == Some(alias))
        };
        let renamed = |session: SessionId| {
            peers
                .iter()
                .any(|peer| peer.session_id == session && peer.handle.is_some())
        };
        let shown: HashSet<String> = self
            .owners
            .iter()
            .filter(|(_, owner)| owner.endpoint == endpoint && owner.listed)
            .map(|(alias, _)| alias.clone())
            .collect();
        let released: Vec<String> = self
            .owners
            .iter()
            .filter(|(alias, owner)| {
                owner.endpoint == endpoint
                    && !shows(owner.session, alias)
                    && (owner.listed || renamed(owner.session))
            })
            .map(|(alias, _)| alias.clone())
            .collect();
        for alias in &released {
            self.owners.remove(alias);
        }
        let mut conflicts = HashSet::new();
        let mut notices = Vec::new();
        let mut returned = Vec::new();
        for peer in &peers {
            let Some(alias) = &peer.handle else {
                continue;
            };
            match self.grant(endpoint, peer.session_id, alias, true, now, hub) {
                Ok(pin) => {
                    if pin.seen_ms < now
                        && let Err(error) = self.store.touch(&pin.agent, now)
                    {
                        warn!(%error, alias, "messaging name not touched");
                    }
                    if !shown.contains(alias) {
                        returned.push(pin);
                    }
                }
                Err(Refusal::Held(holder)) => {
                    conflicts.insert(alias.clone());
                    if !known_conflicts.contains(alias) {
                        notices.push(MailFrame::Conflict {
                            session: peer.session_id,
                            handle: alias.clone(),
                            holder,
                        });
                    }
                }
                Err(Refusal::Store(error)) => warn!(%error, alias, "messaging name not read"),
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
        returned.extend(released.iter().filter_map(|alias| self.promote(alias)));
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

    /// Whether `peer`, listed by `endpoint`, holds its handle.
    fn owns(&self, endpoint: u64, peer: &PeerInfo) -> bool {
        peer.handle.as_ref().is_some_and(|handle| {
            self.owners
                .get(handle)
                .is_some_and(|owner| owner.endpoint == endpoint && owner.session == peer.session_id)
        })
    }

    /// Every listed session, a handle shown only for the session holding it.
    fn listed(&self) -> Vec<PeerInfo> {
        self.endpoints
            .iter()
            .flat_map(|(&id, endpoint)| {
                endpoint.roster.iter().map(move |peer| {
                    let mut peer = peer.clone();
                    if !self.owns(id, &peer) {
                        peer.handle = None;
                    }
                    peer
                })
            })
            .collect()
    }

    fn directory(&self, id: u64) -> Vec<PeerInfo> {
        let mut peers = self.listed();
        peers.truncate(MAX_DIRECTORY);
        fit_peers(&mut peers, |peers| MailFrame::Peers { id, peers });
        peers
    }

    /// The live session holding `pin`'s alias, by endpoint and route.
    fn holder(&self, pin: &AgentPin) -> Option<(u64, String)> {
        let owner = self.owners.get(&pin.alias)?;
        let endpoint = self.endpoints.get(&owner.endpoint)?;
        if endpoint.node.id != pin.node {
            return None;
        }
        endpoint
            .roster
            .iter()
            .find(|peer| peer.session_id == owner.session && self.owns(owner.endpoint, peer))
            .map(|peer| (owner.endpoint, peer.target.clone()))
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
            || delivery.sender.ingress_token.is_some()
            || delivery.sender.external_hold
            || linked.host.as_deref() != Some(delivery.sender.route.host.as_str())
            || !linked.roster.iter().any(|peer| peer.target == sender)
        {
            return answer(STATUS_REFUSED, NOT_ATTESTED);
        }
        delivery.sender.node = Some(linked.node.clone());
        self.route(target, delivery, now)
    }

    /// Routes an attested `delivery` to `target`, an `@alias` or a route.
    fn route(&mut self, target: &str, mut delivery: Delivery, now: u64) -> Admission {
        let message_id = delivery.message_id.clone();
        let answer =
            |status: &str, reason: &str| Admission::Answer(receipt(status, &message_id, reason));
        if !delivery.has_valid_metadata() {
            return answer(STATUS_REFUSED, INVALID_MAIL);
        }
        let sender = delivery.sender.route.target();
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
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_providers::PeerAudience;
    use caudra_storage::StateDir;
    use caudra_storage::id::{AgentId, MailTokenId, SessionId};
    use caudra_storage::messages::{GroupPolicy, WorkFilter};
    use caudra_storage::sessions::PermissionMode;
    use futures_lite::future;
    use tempfile::tempdir;
    use test_case::test_case;

    use super::command::NO_HUB_HISTORY;
    use super::{
        ALIAS_HELD, AgentPin, ExternalSender, HELLO_FIRST, HUB_FULL, HUB_RATE_LIMITED, HUB_STORE,
        HubHistory, MAIL_RETENTION, MAX_AGENT_MAIL, MAX_HUB_MAIL, MailConnection, MailCounts,
        MailRouter, MailStore, MailTask, MemoryMailStore, NO_ANSWER, NOT_ATTESTED, NewMail,
        QUEUED_AT_HUB, QueuedMail, RECIPIENT_BACKLOG, RouterOptions,
    };
    use crate::peers::mail::{
        CommandAnswer, LogChannel, MAIL_BACKLOG, MailCommand, MailError, MailFrame, SenderNode,
    };
    use crate::peers::{
        Delivery, PeerInfo, PublishReceipt, Route, STALE_TARGET, STATUS_QUEUED,
        STATUS_RATE_LIMITED, STATUS_REFUSED, STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt,
        Sender, UNKNOWN_HANDLE, WireMode, handle_address, lock, token, wall_ms,
    };

    const HUB: &str = "hub";
    const NODE: &str = "laptop";
    const OTHER_NODE: &str = "desktop";
    const THIRD_NODE: &str = "server";
    const LABEL: &str = "nightly-ci";
    const TOKEN: &str = "mtk_brisk-calm-otter";
    const GROUP: &str = "builders";
    const TOPIC: &str = "ci.builds";
    const CALL: u64 = 1;
    const ALIAS: &str = "ci-watcher";
    const MISSING_ALIAS: &str = "nobody-here";
    const TEXT: &str = "The nightly build failed";
    const NAME: &str = "peer";
    const FORGED_NODE: &str = "forged";
    const ROUNDS: usize = 3;
    const DISK_FULL: &str = "database or disk is full";

    enum Timeout {
        Never,
        Immediate,
    }

    struct Hub<S: MailStore = MemoryMailStore> {
        router: MailRouter<S>,
        clock: Arc<AtomicU64>,
    }

    impl Hub {
        fn new(timeout: Timeout, max_sends_per_minute: usize) -> Self {
            Self::build(timeout, max_sends_per_minute, None)
        }

        /// A hub keeping its message history in `directory`.
        fn recorded(directory: &Path) -> Self {
            let state = StateDir::from_path(directory.to_owned());
            let history = HubHistory::open(&state, &MessagingConfig::default()).unwrap();
            Self::build(Timeout::Never, super::MAX_SENDS_PER_MINUTE, Some(history))
        }

        fn build(
            timeout: Timeout,
            max_sends_per_minute: usize,
            history: Option<HubHistory>,
        ) -> Self {
            Hub::with_store(
                MemoryMailStore::default(),
                timeout,
                max_sends_per_minute,
                history,
            )
        }

        fn default() -> Self {
            Self::new(Timeout::Never, super::MAX_SENDS_PER_MINUTE)
        }
    }

    impl<S: MailStore> Hub<S> {
        fn with_store(
            store: S,
            timeout: Timeout,
            max_sends_per_minute: usize,
            history: Option<HubHistory>,
        ) -> Self {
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
                router: MailRouter::build(store, node(HUB), options, history),
                clock,
            }
        }

        fn advance(&self, by: u64) {
            self.clock.fetch_add(by, Ordering::Relaxed);
        }
    }

    /// A store whose disk is full: it reads, and refuses every new row.
    #[derive(Default)]
    struct FullDisk(MemoryMailStore);

    impl MailStore for FullDisk {
        fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String> {
            self.0.pin(alias)
        }
        fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String> {
            self.0.insert_pin(pin)
        }
        fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String> {
            self.0.touch(agent, seen_ms)
        }
        fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String> {
            self.0.prune(seen_before_ms)
        }
        fn queued_id(
            &mut self,
            sender_route: &str,
            message_id: &str,
        ) -> Result<Option<i64>, String> {
            self.0.queued_id(sender_route, message_id)
        }
        fn enqueue(&mut self, _: &NewMail) -> Result<i64, String> {
            Err(DISK_FULL.into())
        }
        fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String> {
            self.0.queued(agent)
        }
        fn attempted(&mut self, id: i64) -> Result<(), String> {
            self.0.attempted(id)
        }
        fn delete(&mut self, id: i64) -> Result<(), String> {
            self.0.delete(id)
        }
        fn expire(&mut self, now_ms: u64) -> Result<usize, String> {
            self.0.expire(now_ms)
        }
        fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String> {
            self.0.counts(agent)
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
                ingress_token: None,
                external_hold: false,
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
    struct Node<S: MailStore = MemoryMailStore> {
        connection: MailConnection<S>,
        frames: flume::Receiver<MailFrame>,
        route: Route,
        next_send: u64,
    }

    impl<S: MailStore> Node<S> {
        fn link(hub: &Hub<S>, id: &str, handle: Option<&str>) -> Self {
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

        fn claim(&self, handle: &str) -> Option<String> {
            self.receive(MailFrame::Claim {
                id: CALL,
                session: self.route.session,
                handle: handle.into(),
            });
            match self.next() {
                MailFrame::Claimed { id, refusal } if id == CALL => refusal,
                frame => panic!("expected a claim answer, got {frame:?}"),
            }
        }

        fn command(&self, command: MailCommand) -> CommandAnswer {
            self.receive(MailFrame::Command {
                id: CALL,
                command: Box::new(command),
            });
            match self.next() {
                MailFrame::Answer { id, answer } if id == CALL => *answer,
                frame => panic!("expected a command answer, got {frame:?}"),
            }
        }

        fn handles(&self) -> Vec<(String, Option<String>)> {
            self.receive(MailFrame::List { id: CALL });
            let MailFrame::Peers { peers, .. } = self.next() else {
                panic!("expected the directory");
            };
            peers
                .into_iter()
                .map(|peer| (peer.target, peer.handle))
                .collect()
        }
    }

    fn receipt_of(answer: CommandAnswer) -> PublishReceipt {
        match answer {
            CommandAnswer::Receipt { receipt } => receipt,
            answer => panic!("expected a receipt, got {answer:?}"),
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

    #[test_case(NODE; "same_machine")]
    #[test_case(OTHER_NODE; "another_machine")]
    fn a_second_claimant_of_a_live_alias_conflicts_and_is_listed_without_it(claimant: &str) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let claimant = Node::link(&hub, claimant, Some(ALIAS));
        assert!(matches!(
            claimant.next(),
            MailFrame::Conflict { handle, holder: label, .. }
                if handle == ALIAS && label == node(NODE).label
        ));
        assert_eq!(
            claimant.handles(),
            [
                (holder.route.target(), Some(ALIAS.to_owned())),
                (claimant.route.target(), None),
            ]
        );
    }

    #[test_case(NODE, true; "same_machine_takes_it_over")]
    #[test_case(OTHER_NODE, false; "another_machine_leaves_it_pinned")]
    fn a_released_alias_passes_to_a_claimant_on_its_machine(claimant: &str, passes: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let claimant = Node::link(&hub, claimant, Some(ALIAS));
        claimant.next();
        drop(holder);
        let alias = passes.then(|| ALIAS.to_owned());
        assert_eq!(claimant.handles(), [(claimant.route.target(), alias)]);
        let mut sender = Node::link(&hub, THIRD_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        if !passes {
            assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
            return;
        }
        let (id, received) = claimant.delivered();
        claimant.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
    }

    #[test]
    fn a_claimed_alias_is_free_again_once_its_instance_goes() {
        let hub = Hub::default();
        let first = Node::link(&hub, NODE, None);
        let second = Node::link(&hub, NODE, None);
        assert_eq!(first.claim(ALIAS), None);
        assert_eq!(
            second.claim(ALIAS),
            Some(format!("{ALIAS_HELD} {}", node(NODE).label))
        );
        drop(first);
        assert_eq!(second.claim(ALIAS), None);
    }

    #[test_case(true, None, false; "external")]
    #[test_case(false, Some(TOKEN), false; "token")]
    #[test_case(false, None, true; "ingress_hold")]
    fn a_node_cannot_send_with_provenance_only_the_hub_attests(
        external: bool,
        token: Option<&str>,
        external_hold: bool,
    ) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let mut forged = delivery(&sender.route);
        forged.sender.external = external;
        forged.sender.ingress_token = token.map(str::to_owned);
        forged.sender.external_hold = external_hold;
        sender.send(&recipient.route.target(), forged);
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(NOT_ATTESTED)));
    }

    #[test_case(true; "held")]
    #[test_case(false; "accepted")]
    fn the_hub_attests_the_ingress_it_admits(hold: bool) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let recipient = Node::link(&hub, NODE, Some(ALIAS));
        let token = MailTokenId::generate();
        let sender = ExternalSender {
            label: LABEL.into(),
            token: Some(token),
            node: node(HUB),
            hold,
        };
        let router = hub.router.clone();
        let admitted = smol::spawn(async move {
            router
                .admit_external(&sender, &handle_address(ALIAS), TEXT)
                .await
        });
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        let receipt = smol::block_on(admitted).unwrap();
        let attested = received.sender;
        assert!(attested.external);
        assert_eq!(
            (
                attested.name.as_str(),
                attested.ingress_token,
                attested.external_hold,
                attested.node,
                attested.handle,
                received.reply_to,
            ),
            (
                LABEL,
                Some(token.to_string()),
                hold,
                Some(node(HUB)),
                None,
                None
            )
        );
        assert_eq!(
            receipt
                .recipients
                .iter()
                .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
                .collect::<Vec<_>>(),
            [(STATUS_QUEUED, None)]
        );
    }

    #[test]
    fn a_hub_without_history_takes_no_external_mail() {
        let hub = Hub::default();
        let client = Node::link(&hub, NODE, None);
        let answer = client.command(MailCommand::Send {
            from: LABEL.into(),
            to: handle_address(ALIAS),
            text: TEXT.into(),
        });
        assert_eq!(answer, CommandAnswer::refused(NO_HUB_HISTORY));
    }

    #[test]
    fn a_command_sends_as_a_script_on_the_clients_machine_and_the_log_shows_it() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let client = Node::link(&hub, OTHER_NODE, None);
        let receipt = receipt_of(client.command(MailCommand::Send {
            from: LABEL.into(),
            to: handle_address(ALIAS),
            text: TEXT.into(),
        }));
        assert_eq!(
            receipt
                .recipients
                .iter()
                .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
                .collect::<Vec<_>>(),
            [(STATUS_QUEUED, Some(QUEUED_AT_HUB))]
        );
        let CommandAnswer::Log { entries } = client.command(MailCommand::Log {
            channel: LogChannel::All,
            limit: u32::MAX,
        }) else {
            panic!("expected the log");
        };
        let [entry] = entries.as_slice() else {
            panic!("expected one message, got {entries:?}");
        };
        let sender = &entry.message.message.sender;
        assert_eq!(entry.message.message.message_id, receipt.message_id);
        assert_eq!(
            (
                sender.name.as_str(),
                sender.external,
                sender.node.as_deref()
            ),
            (LABEL, true, Some(OTHER_NODE))
        );
        assert_eq!(entry.deliveries.len(), 1);
    }

    #[test]
    fn a_command_publication_queues_work_for_a_group_and_lists_it() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let client = Node::link(&hub, NODE, None);
        let created = client.command(MailCommand::CreateGroup {
            name: GROUP.into(),
            patterns: vec![TOPIC.into()],
            policy: GroupPolicy::default(),
        });
        assert!(matches!(created, CommandAnswer::Group { group } if group.name == GROUP));
        let receipt = receipt_of(client.command(MailCommand::Publish {
            from: LABEL.into(),
            topic: TOPIC.into(),
            text: TEXT.into(),
        }));
        assert_eq!(receipt.queued.len(), 1);
        let CommandAnswer::Work { items } = client.command(MailCommand::Work {
            filter: WorkFilter::default(),
            before: None,
            limit: u32::MAX,
        }) else {
            panic!("expected work items");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].group, GROUP);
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

    #[test]
    fn mail_whose_holder_unlinks_mid_forward_stays_queued_for_its_return() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), sent.clone());
        let (_, forwarded) = holder.delivered();
        assert_eq!(forwarded.message_id, sent.message_id);

        drop(holder);

        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        let back = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received) = back.delivered();
        assert_eq!(received.message_id, sent.message_id);
        back.answer(id, &received);
    }

    /// A store that cannot write says so to the sender, which can try
    /// again, rather than answering `queued` for mail it never kept.
    #[test]
    fn a_store_that_cannot_write_refuses_mail_rather_than_losing_it() {
        let hub = Hub::with_store(
            FullDisk::default(),
            Timeout::Never,
            super::MAX_SENDS_PER_MINUTE,
            None,
        );
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);

        sender.send(&handle_address(ALIAS), delivery(&sender.route));

        assert_eq!(
            reason(&sender.sent()),
            (STATUS_UNAVAILABLE, Some(HUB_STORE))
        );
    }

    /// A machine that stops reading its mail fills only its own bounded
    /// backlog: mail past it is refused, and mail to others still flows.
    #[test]
    fn a_recipient_that_stops_reading_holds_up_no_other_recipient() {
        let hub = Hub::new(Timeout::Never, usize::MAX);
        let mut sender = Node::link(&hub, NODE, None);
        let stalled = Node::link(&hub, OTHER_NODE, None);
        let reading = Node::link(&hub, THIRD_NODE, None);
        for _ in 0..=MAIL_BACKLOG {
            sender.send(&stalled.route.target(), delivery(&sender.route));
        }

        assert_eq!(
            reason(&sender.sent()),
            (STATUS_UNAVAILABLE, Some(RECIPIENT_BACKLOG))
        );
        sender.send(&reading.route.target(), delivery(&sender.route));
        let (id, received) = reading.delivered();
        reading.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
        assert_eq!(stalled.frames.len(), MAIL_BACKLOG);
    }
}
