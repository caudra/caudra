use bytes::Bytes;
use futures::{
    future::poll_fn,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    lock::Mutex as AsyncMutex,
    task::AtomicWaker,
};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeOwned, Error},
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, VecDeque},
    str::FromStr,
    sync::{Arc, Mutex},
    task::Poll,
    time::{Duration, Instant},
};
use thiserror::Error;

use crate::{
    CloseCode, HubAddress, LinkError, PublicIdentity, PublicKey, Result, WIRE_VERSION,
    identity::{Locator, random_id},
    todos::TodoSummary,
};

pub const MAX_CONTROL_MESSAGE: usize = 16 * 1024;
pub const ADDRESSES_FEATURE: &str = "addresses";
pub const CONTROL_LANE_BYTES: usize = 64 * 1024;
pub const MAX_INVENTORY_ENTRIES: usize = 10_000;
pub const MAX_INVENTORY_BYTES: usize = 4 * 1024 * 1024;
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
pub const LIVENESS_TIMEOUT: Duration = Duration::from_secs(45);
pub const MAX_LABEL_CHARS: usize = 64;
const DEFAULT_PERMISSION_MODE: &str = "ask";
/// The comma between two entries of a JSON list.
const SEPARATOR_BYTES: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Counter(pub u64);

impl Serialize for Counter {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Counter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.is_empty()
            || !text.bytes().all(|byte| byte.is_ascii_digit())
            || (text.len() > 1 && text.starts_with('0'))
        {
            return Err(D::Error::custom("expected a canonical decimal counter"));
        }
        text.parse().map(Self).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    Tui,
    Headless,
    Server,
}

/// The name a node gives itself in its hello: at most [`MAX_LABEL_CHARS`]
/// characters, not all spaces, and no control characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NodeLabel(String);

#[derive(Debug, Error)]
#[error(
    "a node name must be 1 to {} characters, not all spaces, with no control characters",
    MAX_LABEL_CHARS
)]
pub struct InvalidLabel;

impl NodeLabel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for NodeLabel {
    type Error = InvalidLabel;

    fn try_from(label: String) -> std::result::Result<Self, InvalidLabel> {
        if label.trim().is_empty()
            || label.chars().count() > MAX_LABEL_CHARS
            || label.chars().any(char::is_control)
        {
            return Err(InvalidLabel);
        }
        Ok(Self(label))
    }
}

impl FromStr for NodeLabel {
    type Err = InvalidLabel;

    fn from_str(label: &str) -> std::result::Result<Self, InvalidLabel> {
        label.to_owned().try_into()
    }
}

impl From<NodeLabel> for String {
    fn from(label: NodeLabel) -> Self {
        label.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub node_key: PublicKey,
    pub noise_key: PublicKey,
    pub instance: Locator,
    pub process_kind: ProcessKind,
    /// Display information only. The instance ID identifies the process.
    pub pid: u32,
    pub app_version: String,
    pub link_versions: BTreeSet<u16>,
    pub native_version: Option<u32>,
    pub features: BTreeSet<String>,
    pub required_features: BTreeSet<String>,
    pub policy: Policy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<NodeLabel>,
}

/// The initial policy travels in Hello, before a process becomes routable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub revision: Counter,
    pub allow_new_sessions: bool,
    pub roots: Vec<String>,
    pub max_permission_mode: String,
    pub services: BTreeSet<String>,
    pub scopes: BTreeSet<String>,
    pub paused: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            revision: Counter(0),
            allow_new_sessions: false,
            roots: Vec::new(),
            max_permission_mode: DEFAULT_PERMISSION_MODE.to_owned(),
            services: BTreeSet::new(),
            scopes: BTreeSet::new(),
            paused: true,
        }
    }
}

impl Hello {
    pub fn verify_identity(&self, identity: &PublicIdentity) -> Result<()> {
        if self.node_key != identity.ed25519_public || self.noise_key != identity.x25519_public {
            return Err(LinkError::Authentication);
        }
        Ok(())
    }

    pub fn negotiate(&self, peer: &Self, link_epoch: Counter) -> Result<HelloAck> {
        if !self.link_versions.contains(&WIRE_VERSION)
            || !peer.link_versions.contains(&WIRE_VERSION)
        {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        let features: BTreeSet<_> = self
            .features
            .intersection(&peer.features)
            .cloned()
            .collect();
        if !self.required_features.is_subset(&features)
            || !peer.required_features.is_subset(&features)
        {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        let native_version = if features.contains("native") {
            match (self.native_version, peer.native_version) {
                (Some(local), Some(remote)) if local == remote => Some(local),
                _ => return Err(LinkError::Closed(CloseCode::VersionMismatch)),
            }
        } else {
            None
        };
        Ok(HelloAck {
            link_version: WIRE_VERSION,
            native_version,
            features,
            link_epoch,
            addresses: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<HubAddress>,
    pub link_version: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_version: Option<u32>,
    pub features: BTreeSet<String>,
    pub link_epoch: Counter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub instance: Locator,
    pub kind: ProcessKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventorySession {
    pub session: String,
    pub title: String,
    pub project: String,
    pub holder: Holder,
    pub private: bool,
}

/// A subagent a session runs, as a status tells it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSubagent {
    pub id: String,
    pub name: String,
    pub started_at_ms: Counter,
}

/// A shell command a session runs, by the tool call that started it, as a
/// status tells it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusShell {
    pub call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// What a session runs beside its state: the subagents it lists, oldest
/// first, how many more it runs, how many shell commands it runs, the newest
/// of those it lists, oldest first, and its todo list. Nodes before the shell
/// list send none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusActivity {
    pub subagents: Vec<StatusSubagent>,
    pub more: usize,
    pub shells: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_shells: Vec<StatusShell>,
    /// Absent from a node too old to tell it, and where the agent never
    /// wrote a list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos: Option<TodoSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UrgentAction {
    Cancel,
    PermissionResponse { id: String, answer: Value },
    QuestionResponse { id: String, answer: Value },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Hello(Hello),
    HelloAck(HelloAck),
    Addresses {
        addresses: Vec<HubAddress>,
    },
    Inventory {
        revision: Counter,
        part: Counter,
        last: bool,
        sessions: Vec<InventorySession>,
    },
    Status {
        session: String,
        revision: Counter,
        run_id: Counter,
        epoch: Counter,
        state: String,
        needs_attention: bool,
        queue_revision: Counter,
        /// Absent from a node too old to tell it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<StatusActivity>,
    },
    Ping {
        nonce: String,
    },
    Pong {
        nonce: String,
    },
    Policy(Policy),
    PolicyAck {
        revision: Counter,
    },
    Urgent {
        op_id: Locator,
        session: String,
        controller: String,
        request_id: String,
        action: UrgentAction,
    },
    Result {
        op_id: Locator,
        state: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    Unlink {
        op_id: Locator,
        reason: String,
    },
    Move {
        op_id: Locator,
        session: String,
        from_instance: Locator,
        to_instance: Locator,
        expected_epoch: Counter,
    },
    OperationStatus {
        op_id: Locator,
    },
    ChannelClosed {
        channel: String,
        code: CloseCode,
    },
    /// How often each list a node serves may have changed, a new `revision`
    /// each time one moved, and the projects whose browser it tells of.
    Changed {
        revision: Counter,
        projects: Counter,
        sessions: Counter,
        terminals: Counter,
        browsers: Counter,
        browser_projects: Vec<String>,
    },
    /// A session the node announced that its own store has saved, told once
    /// per link and only over a link that negotiated `native`.
    Saved {
        session: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    v: u16,
    #[serde(flatten)]
    message: T,
}

impl Message {
    pub fn encode(&self) -> Result<Bytes> {
        if matches!(self, Self::Inventory { sessions, .. } if sessions.iter().any(|session| session.private))
        {
            return Err(LinkError::Protocol("private sessions cannot be announced"));
        }
        let bytes = serde_json::to_vec(&Envelope {
            v: WIRE_VERSION,
            message: self.clone(),
        })?;
        if bytes.len() > MAX_CONTROL_MESSAGE {
            return Err(LinkError::Oversized);
        }
        Ok(bytes.into())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CONTROL_MESSAGE {
            return Err(LinkError::Oversized);
        }
        let envelope: Envelope<Value> = serde_json::from_slice(bytes)?;
        if envelope.v != WIRE_VERSION {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        let message = serde_json::from_value(envelope.message)?;
        if matches!(&message, Self::Inventory { sessions, .. } if sessions.iter().any(|session| session.private))
        {
            return Err(LinkError::Protocol("private sessions cannot be announced"));
        }
        Ok(message)
    }

    /// A [`Message::Changed`] with the first of `browser_projects`, in order,
    /// that fit in one control message.
    pub fn changed(
        revision: Counter,
        projects: Counter,
        sessions: Counter,
        terminals: Counter,
        browsers: Counter,
        browser_projects: BTreeSet<String>,
    ) -> Self {
        let changed = |browser_projects| Self::Changed {
            revision,
            projects,
            sessions,
            terminals,
            browsers,
            browser_projects,
        };
        let mut room = changed(Vec::new())
            .encode()
            .map_or(0, |empty| MAX_CONTROL_MESSAGE.saturating_sub(empty.len()));
        changed(
            browser_projects
                .into_iter()
                .map_while(|project| {
                    let listed = serde_json::to_string(&project).ok()?.len() + SEPARATOR_BYTES;
                    room = room.checked_sub(listed)?;
                    Some(project)
                })
                .collect(),
        )
    }

    fn bulk(&self) -> bool {
        matches!(
            self,
            Self::Inventory { .. }
                | Self::Status { .. }
                | Self::Changed { .. }
                | Self::Saved { .. }
        )
    }

    /// Whether `self` is newer than `queued` when both tell the latest of
    /// the same thing, so only one of them needs sending; `None` when they
    /// tell different things.
    fn newer_than(&self, queued: &Self) -> Option<bool> {
        match (self, queued) {
            (
                Self::Status {
                    session, revision, ..
                },
                Self::Status {
                    session: queued_session,
                    revision: queued_revision,
                    ..
                },
            ) if session == queued_session => Some(revision > queued_revision),
            (
                Self::Changed { revision, .. },
                Self::Changed {
                    revision: queued_revision,
                    ..
                },
            ) => Some(revision > queued_revision),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Inventory {
    pending: Option<(Counter, Counter, usize, Vec<InventorySession>)>,
}

impl Inventory {
    pub fn push(&mut self, message: &Message) -> Result<Option<(Counter, Vec<InventorySession>)>> {
        let Message::Inventory {
            revision,
            part,
            last,
            sessions,
        } = message
        else {
            return Err(LinkError::Protocol("expected inventory"));
        };
        if part.0 == 0 {
            if self.pending.is_some() {
                return Err(LinkError::Protocol("interleaved inventory"));
            }
            self.pending = Some((*revision, Counter(0), 0, Vec::new()));
        }
        let (pending_revision, next, bytes, entries) = self
            .pending
            .as_mut()
            .ok_or(LinkError::Protocol("inventory starts with part zero"))?;
        if pending_revision != revision || next != part {
            return Err(LinkError::Protocol("out-of-order inventory"));
        }
        *bytes += message.encode()?.len();
        if *bytes > MAX_INVENTORY_BYTES || entries.len() + sessions.len() > MAX_INVENTORY_ENTRIES {
            return Err(LinkError::Oversized);
        }
        entries.extend(sessions.iter().cloned());
        next.0 += 1;
        if *last {
            let (revision, _, _, sessions) = self
                .pending
                .take()
                .ok_or(LinkError::Protocol("missing inventory"))?;
            Ok(Some((revision, sessions)))
        } else {
            Ok(None)
        }
    }
}

#[derive(Clone)]
pub struct Control {
    pub(crate) outgoing: Arc<MessageQueue>,
    pub(crate) incoming: Arc<MessageQueue>,
}

impl Control {
    pub(crate) fn new() -> Self {
        Self {
            outgoing: Arc::default(),
            incoming: Arc::default(),
        }
    }

    pub fn send(&self, message: Message) -> Result<()> {
        if matches!(message, Message::Hello(_) | Message::HelloAck(_)) {
            return Err(LinkError::Protocol("hello is managed by the link"));
        }
        self.outgoing.push(message)
    }

    pub async fn recv(&mut self) -> Result<Message> {
        self.incoming.pop().await
    }

    pub(crate) fn close(&self, code: CloseCode) {
        self.outgoing.close(code.clone());
        self.incoming.close(code);
    }
}

#[derive(Default)]
pub(crate) struct MessageQueue {
    state: Mutex<QueueState>,
    waker: AtomicWaker,
    reader: AsyncMutex<()>,
}

#[derive(Default)]
struct QueueState {
    urgent: Lane,
    bulk: Lane,
    closed: Option<CloseCode>,
}

#[derive(Default)]
struct Lane {
    entries: VecDeque<(Message, usize)>,
    bytes: usize,
}

impl MessageQueue {
    pub(crate) fn push(&self, message: Message) -> Result<()> {
        let size = message.encode()?.len() + size_of::<u32>();
        let mut state = self
            .state
            .lock()
            .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?;
        if let Some(code) = &state.closed {
            return Err(LinkError::Closed(code.clone()));
        }
        let lane = if message.bulk() {
            &mut state.bulk
        } else {
            &mut state.urgent
        };
        if let Some((index, newer)) = lane
            .entries
            .iter()
            .enumerate()
            .find_map(|(index, (queued, _))| message.newer_than(queued).map(|newer| (index, newer)))
        {
            if !newer {
                return Ok(());
            }
            if let Some((_, old_size)) = lane.entries.remove(index) {
                lane.bytes -= old_size;
            }
        }
        if lane.bytes + size > CONTROL_LANE_BYTES {
            return Err(LinkError::Closed(CloseCode::SlowConsumer));
        }
        lane.bytes += size;
        lane.entries.push_back((message, size));
        drop(state);
        self.waker.wake();
        Ok(())
    }

    pub(crate) async fn pop(&self) -> Result<Message> {
        let _reader = self.reader.lock().await;
        poll_fn(|cx| {
            self.waker.register(cx.waker());
            let mut state = match self.state.lock() {
                Ok(state) => state,
                Err(_) => return Poll::Ready(Err(LinkError::Closed(CloseCode::ProtocolError))),
            };
            if let Some(code) = &state.closed {
                return Poll::Ready(Err(LinkError::Closed(code.clone())));
            }
            let lane = if state.urgent.entries.is_empty() {
                &mut state.bulk
            } else {
                &mut state.urgent
            };
            if let Some((message, size)) = lane.entries.pop_front() {
                lane.bytes -= size;
                Poll::Ready(Ok(message))
            } else {
                Poll::Pending
            }
        })
        .await
    }

    fn close(&self, code: CloseCode) {
        if let Ok(mut state) = self.state.lock() {
            state.closed.get_or_insert(code);
        }
        self.waker.wake();
    }
}

pub(crate) struct Heartbeat {
    last_progress: Instant,
    next_ping: Instant,
}

impl Heartbeat {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            last_progress: now,
            next_ping: now + PING_INTERVAL,
        }
    }
    pub(crate) fn progress(&mut self, now: Instant) {
        self.last_progress = now;
    }
    pub(crate) fn tick(&mut self, now: Instant) -> Result<Option<Message>> {
        if now.duration_since(self.last_progress) >= LIVENESS_TIMEOUT {
            return Err(LinkError::Closed(CloseCode::LinkLost));
        }
        if now >= self.next_ping {
            self.next_ping = now + PING_INTERVAL;
            Ok(Some(Message::Ping {
                nonce: random_id()?.to_string(),
            }))
        } else {
            Ok(None)
        }
    }
}

pub(crate) async fn read_bytes(
    reader: &mut (impl AsyncRead + Unpin),
    maximum: usize,
) -> Result<Vec<u8>> {
    let mut length = [0; size_of::<u32>()];
    reader.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 {
        return Err(LinkError::Protocol("empty JSON message"));
    }
    if length > maximum {
        return Err(LinkError::Oversized);
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

pub(crate) async fn read_json<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
    maximum: usize,
) -> Result<T> {
    Ok(serde_json::from_slice(&read_bytes(reader, maximum).await?)?)
}

pub(crate) async fn write_bytes(
    writer: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
) -> Result<()> {
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(bytes).await?;
    writer.flush().await?;
    Ok(())
}

pub(crate) async fn write_json(
    writer: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
    maximum: usize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > maximum {
        return Err(LinkError::Oversized);
    }
    write_bytes(writer, &bytes).await
}
