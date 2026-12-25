use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use bytes::Bytes;
use caudra_storage::auth::{McpServerName, validate_name};
use caudra_storage::id::{ComputerId, NodeId};
use caudra_storage::log::HIDDEN_URL;
use caudra_storage::thinking::{ReasoningOption, ReasoningOptions};
use caudra_terminal_host::status::{PaneMode, RequestDelay};
use futures::{
    future::poll_fn,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    lock::Mutex as AsyncMutex,
    task::AtomicWaker,
};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeOwned, Error},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    net::SocketAddr,
    str::FromStr,
    sync::{Arc, Mutex},
    task::Poll,
    time::{Duration, Instant},
};
use thiserror::Error;
use url::Url;

use crate::{
    CloseCode, HubAddress, LinkError, Management, PublicIdentity, PublicKey, Result, WIRE_VERSION,
    identity::{Encoded, Locator, random_id},
    todos::TodoSummary,
};

pub const MAX_CONTROL_MESSAGE: usize = 16 * 1024;
pub const ADDRESSES_FEATURE: &str = "addresses";
pub const COMPUTER_NODE_FEATURE: &str = "computer_session_v3";
/// Offered by a process that takes [`Message::DirectCandidates`].
pub const DIRECT_FEATURE: &str = "direct";
/// The most candidates one [`Message::DirectCandidates`] names.
pub const MAX_DIRECT_CANDIDATES: usize = 16;
/// Offered by a process that takes [`Message::PunchRequest`] and
/// [`Message::PunchOffer`].
pub const PUNCH_FEATURE: &str = "punch";
/// Offered by a process that opens or takes a `memory` channel, which a
/// process that predates it would close the link over.
pub const MEMORY_FEATURE: &str = "memory";
/// Offered by a process that opens or takes a `library` channel, which a
/// process that predates it would close the link over.
pub const LIBRARY_FEATURE: &str = "library";
/// Offered by a process that opens or takes a `projects` channel, which a
/// process that predates it would close the link over.
pub const PROJECTS_FEATURE: &str = "projects";
/// Offered by a process that takes the frames about spaces and what they spent
/// on a `projects` channel, which a process that predates them cannot read.
pub const SPACES_FEATURE: &str = "spaces";
/// Offered by a process that opens or takes a `firewall` channel, which a
/// process that predates it would close the link over.
pub const FIREWALL_FEATURE: &str = "firewall";
/// Offered by a process that reads for whom a mail command runs, which a hub
/// that predates it would close the mail channel over.
pub const MAIL_ACTOR_FEATURE: &str = "mail_actor";
/// The most [`Message::PunchRequest`]s a hub answers over one link.
pub const MAX_PUNCH_ROUNDS: u32 = 3;
/// The bytes of a [`PunchKey`].
pub const PUNCH_KEY_BYTES: usize = 32;
pub const LOCAL_CONTROL_SERVICE: &str = "local-control";
const MOVE_RESULT_STATE: &str = "move";
const INVALID_MOVE_RESULT: &str = "invalid move result";
pub const CONTROL_LANE_BYTES: usize = 64 * 1024;
pub const MAX_INVENTORY_ENTRIES: usize = 10_000;
pub const MAX_INVENTORY_BYTES: usize = 4 * 1024 * 1024;
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
pub const LIVENESS_TIMEOUT: Duration = Duration::from_secs(45);
pub const MAX_LABEL_CHARS: usize = 64;
const DEFAULT_PERMISSION_MODE: &str = "ask";
/// The shape of [`HubProvider`] this build reads.
pub const HUB_PROVIDER_VERSION: u32 = 2;
/// The most providers one [`Message::HubLending`] defines.
pub const MAX_HUB_PROVIDERS: usize = 8;
/// The most models one [`HubProvider`] declares.
pub const MAX_HUB_PROVIDER_MODELS: usize = 32;
pub const MAX_HUB_PROVIDER_SLUG_CHARS: usize = 64;
pub const MAX_HUB_PROVIDER_URL_CHARS: usize = 512;
pub const MAX_HUB_MODEL_ID_CHARS: usize = 128;
pub const HUB_PROVIDER_PROTOCOLS: [&str; 4] = ["openai", "openai-responses", "anthropic", "google"];
const HUB_PROVIDER_SCHEMES: [&str; 2] = ["https", "http"];
/// The codes a node refuses a [`HubProvider`] with.
pub const REFUSED_VERSION: &str = "unsupported_version";
pub const REFUSED_SLUG: &str = "invalid_slug";
pub const REFUSED_NAME: &str = "invalid_name";
pub const REFUSED_PROTOCOL: &str = "unknown_protocol";
pub const REFUSED_BASE_URL: &str = "invalid_base_url";
pub const REFUSED_MODELS: &str = "invalid_models";
pub const REFUSED_TOO_MANY: &str = "too_many_providers";
pub const REFUSED_TAKEN: &str = "slug_taken";
pub const REFUSED_DEFAULT_MODEL: &str = "invalid_default_model";
pub const REFUSED_PURPOSES: &str = "invalid_purposes";
pub const REFUSED_MODEL_FIELDS: &str = "invalid_model_fields";
/// The model purposes a [`HubProvider`] names models for, as
/// `providers.toml` spells them.
pub const HUB_PROVIDER_PURPOSES: [&str; 2] = ["fast", "best"];
/// The most model ids one purpose of a [`HubProvider`] names.
pub const MAX_HUB_PURPOSE_MODELS: usize = 32;
/// The longest `default_model`, which names a slug and a model id.
pub const MAX_HUB_DEFAULT_MODEL_CHARS: usize =
    MAX_HUB_PROVIDER_SLUG_CHARS + MODEL_SEPARATOR_CHARS + MAX_HUB_MODEL_ID_CHARS;
/// What parts the slug from the model id in a model spec.
const MODEL_SEPARATOR: char = '/';
const MODEL_SEPARATOR_CHARS: usize = MODEL_SEPARATOR.len_utf8();
/// The most reasoning options one [`HubModelFields`] declares.
pub const MAX_HUB_REASONING_OPTIONS: usize = 8;
/// The most levels one effort option declares.
pub const MAX_HUB_EFFORT_VALUES: usize = 16;
pub const MAX_HUB_EFFORT_VALUE_CHARS: usize = 32;
/// The largest context window, output limit, or thinking budget a
/// [`HubModelFields`] declares.
pub const MAX_HUB_MODEL_TOKENS: u32 = 16_777_216;
/// The shape of [`HubEndpoint`] this build reads.
pub const HUB_ENDPOINT_VERSION: u32 = 1;
/// The most model endpoints one [`Message::HubLending`] defines.
pub const MAX_HUB_ENDPOINTS: usize = 8;
/// The codes a node refuses a [`HubEndpoint`] with, beside
/// [`REFUSED_VERSION`], [`REFUSED_BASE_URL`] and [`REFUSED_TOO_MANY`].
pub const REFUSED_ENDPOINT_NAME: &str = "invalid_endpoint_name";
pub const REFUSED_DEFINITION: &str = "invalid_definition";
pub const REFUSED_NAME_TAKEN: &str = "name_taken";
/// Why a hub refuses an endpoint key lease: the node named a definition
/// the hub no longer lends, so it waits for the new list.
pub const REFUSED_STALE_DEFINITION: &str = "stale_definition";
/// The shape of [`HubMcpServer`] this build reads.
pub const HUB_MCP_VERSION: u32 = 1;
/// The most MCP servers one [`Message::HubLending`] lends.
pub const MAX_HUB_MCP_SERVERS: usize = 8;
/// The longest `timeout` a [`HubMcpServer`] may ask, in milliseconds, as
/// `mcp.toml` bounds it.
pub const MAX_HUB_MCP_TIMEOUT_MS: u64 = 300_000;
/// The most headers a [`HubMcpServer`] signs in with.
pub const MAX_HUB_MCP_HEADERS: usize = 16;
pub const MAX_HUB_MCP_HEADER_NAME_CHARS: usize = 128;
/// What an HTTP header name holds beside letters and digits.
const HEADER_TOKEN_MARKS: &[u8] = b"!#$%&'*+-.^_`|~";
/// The headers a lent server may not sign in with, in lowercase: those
/// that frame the request or its connection, speak to a proxy, or that the
/// MCP transport sets itself.
const RESERVED_MCP_HEADERS: [&str; 15] = [
    "accept",
    "connection",
    "content-length",
    "content-type",
    "expect",
    "host",
    "keep-alive",
    "last-event-id",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];
/// The prefix of the headers the MCP transport sets itself, in lowercase.
const RESERVED_MCP_HEADER_PREFIX: &str = "mcp-";
/// The longest [`HubMcpServer::sign_in`].
pub const MAX_HUB_MCP_SIGN_IN_CHARS: usize = 64;
/// The length of [`HubMcpServer::url_mark`]: a SHA-256 MAC in unpadded
/// URL-safe base64.
pub const HUB_MCP_URL_MARK_CHARS: usize = 43;
/// A locator as long as any other, which measures a message.
const MEASURED_LOCATOR: Locator = Encoded([0; 16]);
/// The codes a node refuses a [`HubMcpServer`] with, beside
/// [`REFUSED_VERSION`], [`REFUSED_BASE_URL`], [`REFUSED_DEFINITION`],
/// [`REFUSED_NAME_TAKEN`] and [`REFUSED_TOO_MANY`].
pub const REFUSED_MCP_NAME: &str = "invalid_server_name";
/// The most shell variables one [`Message::HubLending`] lends.
pub const MAX_HUB_VARIABLES: usize = 64;
pub const MAX_HUB_VARIABLE_ID_CHARS: usize = 256;
pub const MAX_HUB_VARIABLE_NAME_CHARS: usize = 128;
/// The length of [`HubVariable::digest`]: a SHA-256 MAC in unpadded URL-safe base64.
pub const HUB_VARIABLE_DIGEST_CHARS: usize = 43;
/// The codes a node refuses a [`HubVariable`] with, beside [`REFUSED_DEFINITION`] and
/// [`REFUSED_TOO_MANY`]: a name no shell command may receive, and a name the hub lends twice.
pub const REFUSED_VARIABLE_NAME: &str = "reserved_variable_name";
pub const REFUSED_DUPLICATE_NAME: &str = "duplicate_variable_name";
/// The comma between two entries of a JSON list.
const SEPARATOR_BYTES: usize = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerBinding {
    pub hub: NodeId,
    pub host: NodeId,
    pub computer: ComputerId,
    pub revision: u64,
    pub boot: u64,
    pub expires_at: Option<u64>,
}

impl ComputerBinding {
    pub fn same_computer(&self, other: &Self) -> bool {
        self.host == other.host && self.computer == other.computer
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<ComputerBinding>,
    /// [`COMPUTER_PROTOCOL_VERSION`](crate::COMPUTER_PROTOCOL_VERSION) on a computer's link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_protocol: Option<u16>,
    pub policy: Policy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<NodeLabel>,
    /// Which hub manages the node: the one it links to (`Managing`),
    /// another (`Operational`), or none (`OptedOut`). Nothing reads it in a
    /// hub's own hello.
    pub management: Management,
    /// The tenure of the hub's management of the node, while it manages
    /// it. A hub binds what it gives the node to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenure: Option<Locator>,
}

/// The initial policy travels in Hello, before a process becomes routable.
/// A policy with only [`LOCAL_CONTROL_SERVICE`], no scopes and no new sessions
/// restricts both directions to inventory, status and owner-requested Move,
/// their replies and link liveness. It admits no data channels. The host must
/// authenticate the same UID and state directory and authorize each Move;
/// advertising this service alone does not prove local ownership.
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

impl Policy {
    pub fn is_local_control(&self) -> bool {
        self.services.contains(LOCAL_CONTROL_SERVICE)
    }

    pub fn validate(&self) -> Result<()> {
        if self.is_local_control()
            && (self.services.len() != 1 || !self.scopes.is_empty() || self.allow_new_sessions)
        {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        Ok(())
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
        if self.computer != peer.computer {
            return Err(LinkError::Authentication);
        }
        if self.computer.is_some() {
            if self.computer_protocol.is_none()
                || self.computer_protocol != peer.computer_protocol
                || [self, peer]
                    .iter()
                    .any(|side| !side.required_features.contains(COMPUTER_NODE_FEATURE))
            {
                return Err(LinkError::Closed(CloseCode::VersionMismatch));
            }
            if [self, peer].iter().any(|side| {
                side.management != Management::Operational
                    || side.tenure.is_some()
                    || side.policy != Policy::default()
                    || side.native_version.is_some()
                    || side.features.len() != 1
                    || side.label.is_some()
            }) {
                return Err(LinkError::Closed(CloseCode::PolicyDenied));
            }
        }
        if !self.link_versions.contains(&WIRE_VERSION)
            || !peer.link_versions.contains(&WIRE_VERSION)
        {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        self.policy.validate()?;
        peer.policy.validate()?;
        let mut features: BTreeSet<_> = self
            .features
            .intersection(&peer.features)
            .cloned()
            .collect();
        features.remove(LOCAL_CONTROL_SERVICE);
        if self.policy.is_local_control() || peer.policy.is_local_control() {
            features = BTreeSet::from([LOCAL_CONTROL_SERVICE.to_owned()]);
        }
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

impl HelloAck {
    pub fn is_local_control(&self) -> bool {
        self.features.contains(LOCAL_CONTROL_SERVICE)
    }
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
    /// The first line of the session's first prompt, for a session whose
    /// only title is derived from that prompt, which leaves `title` empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub project: String,
    pub holder: Holder,
    pub private: bool,
    /// The holder's tenure of the session, which a Move names as its
    /// expected epoch.
    pub epoch: Counter,
    /// The space the session works in, `null` while nobody decided it. Absent
    /// for General, and from a node that has no spaces or is too old to tell.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub space: Option<Option<String>>,
}

/// Reads a field that is there, where `null` tells something else than the
/// field left out.
fn present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

/// A subagent a session runs, as a status tells it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSubagent {
    pub id: String,
    pub name: String,
    pub started_at_ms: Counter,
    /// Absent where the node does not know, as one too old to tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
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
    /// Absent where the node does not know, as one too old to tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<Counter>,
}

/// What a session runs beside its state: the subagents it lists, oldest
/// first, how many more it runs, how many shell commands it runs, the newest
/// of those it lists, oldest first, its todo list, and whether its main agent
/// builds or plans. Nodes before the shell list send none.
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
    /// Absent from a node too old to tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PaneMode>,
    /// Absent while nothing delays the main agent's request, and from a node
    /// too old to tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestDelay>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UrgentAction {
    Cancel,
    PermissionResponse { id: String, answer: Value },
    QuestionResponse { id: String, answer: Value },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveWhen {
    /// Wait for the current turn to finish before saving and closing.
    Idle,
    /// Cancel the current turn, then save and close once it stops.
    Now,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveRefusal {
    UnsavedEdits,
    BusyTurn,
    StaleEpoch,
    NotHeld,
}

/// The holder answers Released only after saving and releasing the session.
/// A missing write version means the session had no stored save, as with a
/// newly opened session. TimedOut leaves ownership unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MoveOutcome {
    Released { write_version: Option<i64> },
    Refused { reason: MoveRefusal },
    TimedOut,
}

/// How a node reaches a hub's direct endpoint past the relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectVia {
    /// A global IPv6 address of the hub.
    Ipv6,
    /// The address the relay saw the hub's tunnel arrive from.
    Public,
    /// A Tailscale address of the hub, which punches never aim at.
    Tailscale,
    /// A private address of the hub on a local network, which punches never
    /// aim at.
    Lan,
    /// A way a newer hub names, which this process does not dial.
    #[serde(other)]
    Unknown,
}

/// An address at which a hub's direct endpoint may take a QUIC connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectCandidate {
    pub address: SocketAddr,
    pub via: DirectVia,
}

/// The key both ends of one punch round authenticate their punches with,
/// base64 on the wire.
#[derive(Clone, PartialEq, Eq)]
pub struct PunchKey([u8; PUNCH_KEY_BYTES]);

impl PunchKey {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0; PUNCH_KEY_BYTES];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| LinkError::Authentication)?;
        Ok(Self(bytes))
    }

    pub fn bytes(&self) -> &[u8; PUNCH_KEY_BYTES] {
        &self.0
    }
}

impl fmt::Debug for PunchKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PunchKey")
    }
}

impl Serialize for PunchKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64_URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl<'de> Deserialize<'de> for PunchKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = BASE64_URL_SAFE_NO_PAD
            .decode(text)
            .map_err(D::Error::custom)?;
        bytes
            .try_into()
            .map(Self)
            .map_err(|_| D::Error::custom("expected a 32-byte punch key"))
    }
}

/// A credential a hub lends, which no `Debug` output shows.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LeasedSecret(String);

impl LeasedSecret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LeasedSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LeasedSecret")
    }
}

/// How one of a hub's provider accounts signs in, which is all a node learns of it
/// before it holds a lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubProviderAccountKind {
    Subscription,
    ApiKey,
    /// A hub-defined provider that runs with no key, which the hub never
    /// leases.
    Keyless,
}

/// One of a hub's provider accounts that a node may use, by name only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubProviderAccount {
    pub provider: String,
    pub provider_account: String,
    pub kind: HubProviderAccountKind,
    /// An opaque digest that stays with the account when the hub renames
    /// it and tells nothing of its secret, so a node follows the rename.
    /// None for a keyless provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl HubProviderAccount {
    /// `(from, to)` for each account of `before` that `after` lists under
    /// another name: the one account of `after` new under its name with
    /// the same provider, kind and origin, which no other leaver of
    /// `before` shares.
    pub fn renames<'a>(before: &'a [Self], after: &'a [Self]) -> Vec<(&'a Self, &'a Self)> {
        let named = |list: &[Self], held: &Self| {
            list.iter().any(|listed| {
                listed.provider == held.provider && listed.provider_account == held.provider_account
            })
        };
        let left: Vec<&Self> = before.iter().filter(|held| !named(after, held)).collect();
        let arrived: Vec<&Self> = after.iter().filter(|held| !named(before, held)).collect();
        let same = |left: &Self, arrived: &Self| {
            left.origin.is_some()
                && left.origin == arrived.origin
                && left.provider == arrived.provider
                && left.kind == arrived.kind
        };
        left.iter()
            .filter_map(|from| {
                let mut matches = arrived.iter().filter(|to| same(from, to));
                let to = matches.next()?;
                let alone = matches.next().is_none()
                    && left.iter().filter(|other| same(other, to)).count() == 1;
                alone.then_some((*from, *to))
            })
            .collect()
    }
}

/// A custom provider the hub defines, which a node it lends the provider's
/// accounts to builds them with, in memory only: its `providers.toml`
/// table but for how it signs in. It holds no secret and no reference to a
/// file, a variable, or a script, and `version` says which shape of
/// definition it is. `unknown` holds each field this build does not read,
/// which refuses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubProvider {
    pub version: u32,
    pub slug: String,
    pub name: String,
    /// `openai`, `openai-responses`, `anthropic`, or `google`.
    pub protocol: String,
    pub base_url: String,
    /// Whether the node asks the endpoint which models it serves.
    #[serde(default, skip_serializing_if = "is_false")]
    pub discover_models: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Model id prefixes by [`HUB_PROVIDER_PURPOSES`], the one that wins
    /// the slot first.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub purposes: BTreeMap<String, Vec<String>>,
    /// What every model declares unless its own entry says otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_defaults: Option<HubModelFields>,
    /// Under a key of its own rather than v1's `models`, a list of ids, so
    /// a node of any version decodes the definition and refuses another
    /// version by `version` alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_list: Vec<HubModel>,
    /// An opaque digest that stays with the provider when the hub renames
    /// it, so a node follows the rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown: BTreeMap<String, Value>,
}

/// One model a [`HubProvider`] declares, with what it declares of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubModel {
    pub id: String,
    #[serde(flatten)]
    pub fields: HubModelFields,
}

/// What a [`HubProvider`] declares of a model, each as `providers.toml`
/// names it, and `unknown`, each field this build does not read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HubModelFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tool_examples: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_pdf: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_cache_breakpoints: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_options: Option<ReasoningOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_cache_write: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_fast_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_fast_output: Option<f64>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown: BTreeMap<String, Value>,
}

/// `(from, to)` for each name of `before` that `after` lists under another:
/// the one name new to `after` with the same origin, which no other name
/// gone from `before` shares. Both map the names of one kind of thing a hub
/// lends, such as its custom providers or one class of its endpoints, to
/// their origins.
pub fn origin_renames<'a>(
    before: &'a BTreeMap<String, String>,
    after: &'a BTreeMap<String, String>,
) -> Vec<(&'a str, &'a str)> {
    let left: Vec<(&String, &String)> = before
        .iter()
        .filter(|(name, _)| !after.contains_key(*name))
        .collect();
    let arrived: Vec<(&String, &String)> = after
        .iter()
        .filter(|(name, _)| !before.contains_key(*name))
        .collect();
    let sharing = |list: &[(&String, &String)], origin: &String| {
        list.iter().filter(|(_, other)| *other == origin).count()
    };
    left.iter()
        .filter(|(_, origin)| sharing(&left, origin) == 1 && sharing(&arrived, origin) == 1)
        .filter_map(|(from, origin)| {
            let (to, _) = arrived.iter().find(|(_, other)| other == origin)?;
            Some((from.as_str(), to.as_str()))
        })
        .collect()
}

impl HubProvider {
    /// Each of `providers` with an origin, by slug.
    pub fn origins(providers: &[Self]) -> BTreeMap<String, String> {
        providers
            .iter()
            .filter_map(|provider| Some((provider.slug.clone(), provider.origin.clone()?)))
            .collect()
    }

    /// The code a node refuses this definition with, `None` when it is one
    /// this build takes: its own shape with no other field, a lowercase
    /// slug, a known protocol, an `http` or `https` base URL with no
    /// credentials, query, or fragment, facts a model may have, a default
    /// model of its own slug, and purposes that name each model for one of
    /// them only, all within bounds.
    pub fn problem(&self) -> Option<&'static str> {
        let slug_chars = |character: char| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        };
        if self.version != HUB_PROVIDER_VERSION {
            Some(REFUSED_VERSION)
        } else if !self.unknown.is_empty()
            || self.model_fields().any(|fields| !fields.unknown.is_empty())
        {
            Some(REFUSED_DEFINITION)
        } else if self.slug.is_empty()
            || self.slug.len() > MAX_HUB_PROVIDER_SLUG_CHARS
            || !self.slug.chars().all(slug_chars)
        {
            Some(REFUSED_SLUG)
        } else if self.name.trim().is_empty() || self.name.chars().count() > MAX_LABEL_CHARS {
            Some(REFUSED_NAME)
        } else if !HUB_PROVIDER_PROTOCOLS.contains(&self.protocol.as_str()) {
            Some(REFUSED_PROTOCOL)
        } else if self.base_url.chars().count() > MAX_HUB_PROVIDER_URL_CHARS
            || !base_url_takes(&self.base_url)
        {
            Some(REFUSED_BASE_URL)
        } else if self.model_list.len() > MAX_HUB_PROVIDER_MODELS
            || !self
                .model_list
                .iter()
                .all(|model| text_takes(&model.id, MAX_HUB_MODEL_ID_CHARS))
        {
            Some(REFUSED_MODELS)
        } else if !self.model_fields().all(HubModelFields::takes) {
            Some(REFUSED_MODEL_FIELDS)
        } else if !self.default_model.as_ref().is_none_or(|model| {
            text_takes(model, MAX_HUB_DEFAULT_MODEL_CHARS)
                && model
                    .strip_prefix(self.slug.as_str())
                    .and_then(|id| id.strip_prefix(MODEL_SEPARATOR))
                    .is_some_and(|id| !id.trim().is_empty())
        }) {
            Some(REFUSED_DEFAULT_MODEL)
        } else if !self.purposes_take() {
            Some(REFUSED_PURPOSES)
        } else {
            None
        }
    }

    /// `model_defaults` and what each model declares.
    fn model_fields(&self) -> impl Iterator<Item = &HubModelFields> {
        self.model_defaults
            .iter()
            .chain(self.model_list.iter().map(|model| &model.fields))
    }

    /// Whether `purposes` names only purposes this build reads, each with
    /// at least one model and no more than the bound, and no model for both.
    fn purposes_take(&self) -> bool {
        let [fast, best] = HUB_PROVIDER_PURPOSES;
        let named = |purpose| self.purposes.get(purpose).map_or(&[][..], Vec::as_slice);
        self.purposes
            .keys()
            .all(|purpose| HUB_PROVIDER_PURPOSES.contains(&purpose.as_str()))
            && self.purposes.values().all(|models| {
                !models.is_empty()
                    && models.len() <= MAX_HUB_PURPOSE_MODELS
                    && models
                        .iter()
                        .all(|model| text_takes(model, MAX_HUB_MODEL_ID_CHARS))
            })
            && !named(fast).iter().any(|model| named(best).contains(model))
    }
}

impl HubModelFields {
    /// Whether these are facts a model may have: token counts and budgets
    /// within [`MAX_HUB_MODEL_TOKENS`], prices that are finite and not
    /// negative, and reasoning options within bounds.
    fn takes(&self) -> bool {
        let tokens_take = |tokens: Option<u32>| {
            tokens.is_none_or(|tokens| (1..=MAX_HUB_MODEL_TOKENS).contains(&tokens))
        };
        tokens_take(self.context_window)
            && tokens_take(self.max_output_tokens)
            && [
                self.pricing_input,
                self.pricing_output,
                self.pricing_cache_write,
                self.pricing_cache_read,
                self.pricing_fast_input,
                self.pricing_fast_output,
            ]
            .into_iter()
            .all(|price| price.is_none_or(|price| price.is_finite() && price >= 0.0))
            && self
                .reasoning_options
                .as_ref()
                .is_none_or(reasoning_options_take)
    }
}

fn reasoning_options_take(options: &ReasoningOptions) -> bool {
    let budget_takes =
        |budget: &Option<u32>| budget.is_none_or(|budget| budget <= MAX_HUB_MODEL_TOKENS);
    options.options().len() <= MAX_HUB_REASONING_OPTIONS
        && options.options().iter().all(|option| match option {
            ReasoningOption::Toggle => true,
            ReasoningOption::Effort { values } => {
                values.len() <= MAX_HUB_EFFORT_VALUES
                    && values
                        .iter()
                        .all(|value| text_takes(value, MAX_HUB_EFFORT_VALUE_CHARS))
            }
            ReasoningOption::BudgetTokens { min, max } => {
                budget_takes(min)
                    && budget_takes(max)
                    && min.zip(*max).is_none_or(|(min, max)| min <= max)
            }
        })
}

/// Whether `text` holds more than blanks, in no more than `max` characters.
fn text_takes(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max
}

/// A hub-defined provider a node refused, and the code that says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedProvider {
    pub slug: String,
    pub code: String,
}

/// A class of model endpoint a hub lends. Its name is also the `provider`
/// of a [`Message::LeaseRequest`] or [`Message::LeaseRevoked`] for one of
/// its endpoints' keys, whose `name` names the endpoint: no provider
/// answers to either name, as `providers.toml` keeps both tables for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelClass {
    Decisions,
    Embeddings,
}

impl ModelClass {
    pub const ALL: [Self; 2] = [Self::Decisions, Self::Embeddings];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decisions => "decisions",
            Self::Embeddings => "embeddings",
        }
    }

    /// The class a lease request's `provider` names, if any.
    pub fn of(provider: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|class| class.as_str() == provider)
    }
}

/// A decision or embedding endpoint of the hub's own `providers.toml`,
/// which a node it lends it to keeps in memory only and calls at
/// `base_url` alone. It holds no secret and no reference to a file or a
/// variable. `keyed` says the hub leases a key for it, which a node asks
/// for as it would a provider account's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubEndpoint {
    pub version: u32,
    pub class: ModelClass,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<bool>,
    #[serde(default)]
    pub allow_http: bool,
    pub keyed: bool,
    /// An opaque digest that stays with the endpoint when the hub renames
    /// it, so a node follows the rename. [`Self::digest`] leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl HubEndpoint {
    /// Each of `endpoints` of `class` with an origin, by name.
    pub fn origins(endpoints: &[Self], class: ModelClass) -> BTreeMap<String, String> {
        endpoints
            .iter()
            .filter(|endpoint| endpoint.class == class)
            .filter_map(|endpoint| Some((endpoint.name.clone(), endpoint.origin.clone()?)))
            .collect()
    }

    /// `(class, from, to)` for each of `before` that `after` lists under
    /// another name, paired by origin within its class as
    /// [`origin_renames`] pairs names.
    pub fn renames(before: &[Self], after: &[Self]) -> Vec<(ModelClass, String, String)> {
        ModelClass::ALL
            .into_iter()
            .flat_map(|class| {
                let (before, after) = (Self::origins(before, class), Self::origins(after, class));
                origin_renames(&before, &after)
                    .into_iter()
                    .map(|(from, to)| (class, from.to_owned(), to.to_owned()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Whether `renamed` is this endpoint as it was, under another name.
    pub fn renamed_as(&self, renamed: &Self) -> bool {
        *self
            == Self {
                name: self.name.clone(),
                ..renamed.clone()
            }
    }

    /// The code a node refuses this definition with on its face, `None`
    /// when it is one this build reads: its own shape, a valid name, and an
    /// `http` or `https` base URL with no credentials, query, or fragment.
    /// The node checks the rest as it builds the endpoint.
    pub fn problem(&self) -> Option<&'static str> {
        if self.version != HUB_ENDPOINT_VERSION {
            Some(REFUSED_VERSION)
        } else if validate_name(&self.name).is_err() {
            Some(REFUSED_ENDPOINT_NAME)
        } else if self.base_url.chars().count() > MAX_HUB_PROVIDER_URL_CHARS
            || !base_url_takes(&self.base_url)
        {
            Some(REFUSED_BASE_URL)
        } else if self.model.is_empty() || self.model.chars().count() > MAX_HUB_MODEL_ID_CHARS {
            Some(REFUSED_DEFINITION)
        } else {
            None
        }
    }

    /// A digest of every field, which both ends compute alike and which a
    /// [`Message::LeaseRequest`] for the endpoint's key names, so the hub
    /// lends a key only for the definition the node calls with it. It
    /// holds no secret.
    pub fn digest(&self) -> String {
        let defined = Self {
            origin: None,
            ..self.clone()
        };
        let encoded = serde_json::to_vec(&defined).unwrap_or_default();
        BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, &encoded))
    }
}

/// A hub endpoint a node refused, and the code that says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedEndpoint {
    pub class: ModelClass,
    pub name: String,
    pub code: String,
}

/// What a lease is for: one of the hub's provider accounts or the key of one of its
/// model endpoints, which `provider` and `name` name, what one of its
/// MCP servers signs in with, which `name` names, or the value of one of
/// the shell variables it lends, whose entry id `name` names and whose
/// [`HubVariable::digest`] `definition` names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseResource {
    #[default]
    ProviderAccount,
    McpServer,
    ShellVariable,
}

impl LeaseResource {
    fn is_provider_account(&self) -> bool {
        *self == Self::ProviderAccount
    }
}

/// How a lent MCP server signs in: not at all, with headers whose values
/// the hub leases, or with the hub's own OAuth sign-in, whose access token
/// it leases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubMcpAuth {
    None,
    Headers,
    Oauth,
}

/// A remote HTTP MCP server of the hub's own global `mcp.toml`, which a node
/// it lends it to keeps in memory only and sends requests to at `url`
/// alone. It holds no secret and no reference to a file or a variable.
/// `timeout` is in milliseconds, and `allow_private` lets the node reach it
/// at a loopback, private, or link-local address, or over plain HTTP.
/// `headers` names, in order, the headers whose values the hub leases for a
/// server that signs in with [`HubMcpAuth::Headers`]. `sign_in` names the
/// hub's OAuth sign-in a server that signs in with [`HubMcpAuth::Oauth`]
/// lends now, and moves with each new sign-in or sign-out, so the node
/// drops what it was lent of the one before. It holds no secret. `unknown`
/// holds each field this build does not read, which refuses it.
///
/// `url_hidden` marks a URL the hub read from a variable or a file, which
/// the node sends to but never shows or logs. `url_mark`, a MAC only the hub
/// can compute of the URL as written and as read, then stands in for the
/// URL in the digest, so the digest moves with the URL and reveals nothing
/// of it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubMcpServer {
    pub version: u32,
    pub name: String,
    pub url: String,
    pub timeout: u64,
    pub auth: HubMcpAuth,
    #[serde(default)]
    pub allow_private: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub url_hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_mark: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown: BTreeMap<String, Value>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Shows a hidden URL as [`HIDDEN_URL`].
impl fmt::Debug for HubMcpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HubMcpServer")
            .field("version", &self.version)
            .field("name", &self.name)
            .field(
                "url",
                &if self.url_hidden {
                    HIDDEN_URL
                } else {
                    &self.url
                },
            )
            .field("timeout", &self.timeout)
            .field("auth", &self.auth)
            .field("allow_private", &self.allow_private)
            .field("headers", &self.headers)
            .field("sign_in", &self.sign_in)
            .field("url_hidden", &self.url_hidden)
            .field("url_mark", &self.url_mark)
            .field("unknown", &self.unknown)
            .finish()
    }
}

impl HubMcpServer {
    /// The code a node refuses this definition with on its face, `None`
    /// when it is one this build reads: its own shape with no other field,
    /// an MCP server name, a timeout `mcp.toml` takes, header names only for
    /// a server that signs in with them, each a token named once in order
    /// and none that frames the request or the transport sets, a sign-in
    /// named only for one that signs in with OAuth, and an `http` or
    /// `https` URL with no credentials, query, or fragment.
    pub fn problem(&self) -> Option<&'static str> {
        if self.version != HUB_MCP_VERSION {
            Some(REFUSED_VERSION)
        } else if !self.unknown.is_empty()
            || !(1..=MAX_HUB_MCP_TIMEOUT_MS).contains(&self.timeout)
            || !self.headers_take()
            || !self.sign_in_takes()
            || !self.url_mark_takes()
        {
            Some(REFUSED_DEFINITION)
        } else if McpServerName::new(&self.name).is_err() {
            Some(REFUSED_MCP_NAME)
        } else if self.url.chars().count() > MAX_HUB_PROVIDER_URL_CHARS
            || !base_url_takes(&self.url)
        {
            Some(REFUSED_BASE_URL)
        } else {
            None
        }
    }

    /// Whether `headers` are named for a server that signs in with them
    /// alone, within bounds, each an HTTP token no request reserves,
    /// ordered by its lowercase form with none named twice.
    fn headers_take(&self) -> bool {
        let signs_in_with_headers = self.auth == HubMcpAuth::Headers;
        signs_in_with_headers != self.headers.is_empty()
            && self.headers.len() <= MAX_HUB_MCP_HEADERS
            && self.headers.iter().all(|name| lendable_header(name))
            && self
                .headers
                .windows(2)
                .all(|pair| pair[0].to_ascii_lowercase() < pair[1].to_ascii_lowercase())
    }

    /// Whether `sign_in` is named only for a server that signs in with
    /// OAuth, within bounds, in letters, digits, hyphens, and underscores.
    fn sign_in_takes(&self) -> bool {
        self.sign_in.as_ref().is_none_or(|sign_in| {
            self.auth == HubMcpAuth::Oauth
                && (1..=MAX_HUB_MCP_SIGN_IN_CHARS).contains(&sign_in.len())
                && sign_in
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    }

    /// Whether `url_mark` comes with a hidden URL alone, as the hub makes
    /// it.
    fn url_mark_takes(&self) -> bool {
        match &self.url_mark {
            None => !self.url_hidden,
            Some(mark) => {
                self.url_hidden
                    && mark.len() == HUB_MCP_URL_MARK_CHARS
                    && mark
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            }
        }
    }

    /// A digest of every field, which both ends compute alike, so a lease
    /// goes only with the definition the node sends it to. It holds no
    /// secret, and of a hidden URL only its `url_mark`.
    pub fn digest(&self) -> String {
        let mut hashed = self.clone();
        if self.url_hidden {
            hashed.url.clear();
        }
        let encoded = serde_json::to_vec(&hashed).unwrap_or_default();
        BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, &encoded))
    }
}

/// A hub MCP server a node refused, and the code that says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedMcpServer {
    pub name: String,
    pub code: String,
}

/// How a lent shell variable shows in a node's shell output: a literal the
/// hub may reveal stays readable, and a secret, or a value a reference read on
/// the hub, is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubVariableKind {
    Variable,
    Secret,
}

/// One of the hub's lendable shell variables a node may use, which it keeps in
/// memory only and leases the value of by `id`. Several entries may share a
/// `name`, and a node holds at most one of them. `digest` is the hub's MAC of
/// the name, kind and value as it stands, which moves with each change and
/// reveals nothing of the value: a lease goes only for the digest the node
/// holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubVariable {
    pub id: String,
    pub name: String,
    pub label: String,
    pub kind: HubVariableKind,
    pub digest: String,
}

impl HubVariable {
    /// Whether a node reads it on its face: its id, name and digest within
    /// bounds and its label one a node takes. The node checks the name
    /// against the variables a shell command may receive itself.
    pub fn takes(&self) -> bool {
        (1..=MAX_HUB_VARIABLE_ID_CHARS).contains(&self.id.len())
            && (1..=MAX_HUB_VARIABLE_NAME_CHARS).contains(&self.name.len())
            && self.label.parse::<NodeLabel>().is_ok()
            && self.digest.len() == HUB_VARIABLE_DIGEST_CHARS
            && self
                .digest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }
}

/// A hub shell variable a node refused, by entry id, and the code that says
/// why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedVariable {
    pub id: String,
    pub code: String,
}

/// Whether a lent MCP server may sign in with header `name`: an HTTP token
/// within bounds that neither frames the request nor is the transport's.
pub fn lendable_header(name: &str) -> bool {
    let lowercase = name.to_ascii_lowercase();
    (1..=MAX_HUB_MCP_HEADER_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || HEADER_TOKEN_MARKS.contains(&byte))
        && !RESERVED_MCP_HEADERS.contains(&lowercase.as_str())
        && !lowercase.starts_with(RESERVED_MCP_HEADER_PREFIX)
}

/// Whether `value` is one an HTTP header carries as sent: visible ASCII,
/// spaces, and tabs, with no line break.
pub fn header_value_takes(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
}

/// Whether `base_url` is an `http` or `https` URL with a host and no
/// credentials, query, or fragment.
pub fn base_url_takes(base_url: &str) -> bool {
    Url::parse(base_url).is_ok_and(|url| {
        HUB_PROVIDER_SCHEMES.contains(&url.scheme())
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// What a hub lends a node for one of its provider accounts: a subscription's
/// access token without the refresh token that renews it, or an API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LeaseGrant {
    Access {
        access: LeasedSecret,
        /// Unix milliseconds.
        expires_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
    },
    ApiKey {
        key: LeasedSecret,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// The values of a lent MCP server's headers, by header name.
    Headers {
        headers: BTreeMap<String, LeasedSecret>,
    },
    /// The value of a lent shell variable.
    Value { value: LeasedSecret },
}

impl LeaseGrant {
    /// Whether the answer that grants it fits in one control message.
    pub fn fits(&self) -> bool {
        Message::Lease {
            request: MEASURED_LOCATOR,
            outcome: LeaseOutcome::Granted {
                grant: self.clone(),
                tenure: MEASURED_LOCATOR,
            },
        }
        .encode()
        .is_ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LeaseOutcome {
    /// Lent in the tenure `tenure` of the hub's management of the node,
    /// which the node keeps only while that tenure lasts.
    Granted { grant: LeaseGrant, tenure: Locator },
    /// `code` says why: `not_assigned`, `not_managing`, `not_leasable`,
    /// `signed_out`, `failed`, or `busy`, which asks the node to try again
    /// later.
    Refused { code: String },
}

/// One quota window as a node read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindowReading {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_scope: Option<String>,
    pub label: String,
    pub used_percent: f32,
    /// Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<u64>,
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
        /// The holder's monotonically increasing session tenure, not a PID
        /// or link epoch. The holder refuses a stale tenure before acting.
        expected_epoch: Counter,
        /// Unix time in milliseconds. Bounds waiting and the final save;
        /// the holder must not release after this deadline or disconnection.
        deadline_ms: Counter,
        when: MoveWhen,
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
        #[serde(default)]
        computers: Counter,
    },
    /// A session the node announced that its own store has saved, told once
    /// per link and only over a link that negotiated `native`.
    Saved {
        session: String,
    },
    /// Where the hub's direct endpoint takes connections now, none once it
    /// withdrew them, with `server_name` the TLS name a dial there names.
    /// Told only over a link whose node offered [`DIRECT_FEATURE`].
    DirectCandidates {
        server_name: String,
        candidates: Vec<DirectCandidate>,
    },
    /// Asks the hub to punch toward the node's socket in round `round`,
    /// which the node chose at random, at the address the hub sees the link
    /// arrive from and at `local`, the socket's addresses on the node's own
    /// networks. Sent only over a link whose hub offered [`PUNCH_FEATURE`].
    PunchRequest {
        round: Counter,
        local: Vec<SocketAddr>,
    },
    /// The hub's answer to a [`Message::PunchRequest`]: the round's key,
    /// the address the hub saw the link arrive from, if any, the candidates
    /// of its direct endpoint to punch toward, and how long after this
    /// message the hub starts punching.
    PunchOffer {
        round: Counter,
        key: PunchKey,
        seen: Option<SocketAddr>,
        candidates: Vec<DirectCandidate>,
        in_ms: Counter,
    },
    /// The devices signed in to the hub, by the hub's id for each, told
    /// when a link opens and each time the list changes. The node ends
    /// what a device it no longer lists opened there and opens nothing more
    /// for it.
    SignedIn {
        devices: Vec<String>,
    },
    /// Which hub manages the node now, as [`Hello::management`] tells it,
    /// and the tenure, told by the node each time either changes after the
    /// hello.
    Management {
        management: Management,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenure: Option<Locator>,
    },
    /// The hub's provider accounts the node may use in the tenure `tenure` of the
    /// hub's management, told when a link opens and each time the list
    /// changes. A lease for a provider account the list no longer names ends with
    /// it, and a node in another tenure takes the list as empty. `providers`
    /// defines the custom providers the provider accounts belong to, `endpoints` the
    /// hub's decision and embedding endpoints the node may use, and `mcp`
    /// the hub's MCP servers, and `variables` the shell variables it lends,
    /// which hold only as long as the list does.
    HubLending {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenure: Option<Locator>,
        provider_accounts: Vec<HubProviderAccount>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        providers: Vec<HubProvider>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        endpoints: Vec<HubEndpoint>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mcp: Vec<HubMcpServer>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        variables: Vec<HubVariable>,
    },
    /// The hub-defined providers, endpoints, MCP servers, and shell
    /// variables of the last [`Message::HubLending`] that the node refused,
    /// none once it took them all.
    HubProvidersRefused {
        refused: Vec<RefusedProvider>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        endpoints: Vec<RefusedEndpoint>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mcp: Vec<RefusedMcpServer>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        variables: Vec<RefusedVariable>,
    },
    /// Asks the hub to lend what `resource` names: one of its provider accounts, or
    /// the key of one of its model endpoints when `provider` names a
    /// [`ModelClass`], or what its MCP server `name` signs in with.
    /// `rejected` is the access token the provider refused, which the hub
    /// renews only while it is still the current one. `definition` is the
    /// digest of the endpoint or MCP server the node holds, which the hub
    /// lends for only while it is still the current definition, and refuses
    /// with [`REFUSED_STALE_DEFINITION`] otherwise.
    LeaseRequest {
        request: Locator,
        #[serde(default, skip_serializing_if = "LeaseResource::is_provider_account")]
        resource: LeaseResource,
        provider: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rejected: Option<LeasedSecret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        definition: Option<String>,
    },
    /// The hub's answer to the [`Message::LeaseRequest`] named `request`.
    Lease {
        request: Locator,
        outcome: LeaseOutcome,
    },
    /// Withdraws what the hub lent for what `resource` names.
    LeaseRevoked {
        #[serde(default, skip_serializing_if = "LeaseResource::is_provider_account")]
        resource: LeaseResource,
        provider: String,
        name: String,
    },
    /// What the node last read of a hub provider account's quota.
    QuotaReading {
        provider: String,
        provider_account: String,
        /// Unix milliseconds.
        observed_at_ms: u64,
        windows: Vec<QuotaWindowReading>,
    },
}

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    v: u16,
    #[serde(flatten)]
    message: T,
}

impl Message {
    pub fn move_result(op_id: Locator, outcome: MoveOutcome) -> Result<Self> {
        Ok(Self::Result {
            op_id,
            state: MOVE_RESULT_STATE.to_owned(),
            value: Some(serde_json::to_value(outcome)?),
            code: None,
        })
    }

    pub fn move_outcome(&self) -> Result<Option<MoveOutcome>> {
        match self {
            Self::Result {
                state, value, code, ..
            } if state == MOVE_RESULT_STATE => {
                if code.is_some() {
                    return Err(LinkError::Protocol(INVALID_MOVE_RESULT));
                }
                let value = value
                    .as_ref()
                    .ok_or(LinkError::Protocol(INVALID_MOVE_RESULT))?;
                Ok(Some(serde_json::from_value(value.clone())?))
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn validate_local_control(&self) -> Result<()> {
        match self {
            Self::Inventory { .. }
            | Self::Status { .. }
            | Self::Move { .. }
            | Self::Ping { .. }
            | Self::Pong { .. }
            | Self::ChannelClosed { .. } => Ok(()),
            Self::Result { .. } if self.move_outcome()?.is_some() => Ok(()),
            _ => Err(LinkError::Closed(CloseCode::PolicyDenied)),
        }
    }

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
        computers: Counter,
    ) -> Self {
        let changed = |browser_projects| Self::Changed {
            revision,
            projects,
            sessions,
            terminals,
            browsers,
            browser_projects,
            computers,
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

pub async fn read_json<T: DeserializeOwned>(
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

pub async fn write_json(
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        Counter, DIRECT_FEATURE, DirectCandidate, DirectVia, HUB_ENDPOINT_VERSION, Hello,
        HubEndpoint, HubProviderAccount, HubProviderAccountKind, INVALID_MOVE_RESULT,
        LOCAL_CONTROL_SERVICE, MOVE_RESULT_STATE, Message, ModelClass, MoveOutcome, MoveRefusal,
        MoveWhen, PUNCH_FEATURE, PUNCH_KEY_BYTES, Policy, ProcessKind, PunchKey, origin_renames,
    };
    use crate::{
        CloseCode, LinkError, Management, NodeIdentity, WIRE_VERSION, identity::random_id,
    };

    const SESSION: &str = "session";
    const PROVIDER: &str = "anthropic";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const SPARE: &str = "spare";
    const ORIGIN: &str = "4b1d";
    const OTHER_ORIGIN: &str = "9c2e";
    const PROTOCOL: &str = "openai";
    const BASE_URL: &str = "https://gateway.example.com/v1";
    const MODEL: &str = "nomic-embed";
    const DEADLINE_MS: Counter = Counter(1_800_000_000_000);
    const HOLDER_EPOCH: Counter = Counter(42);
    const WRITE_VERSION: i64 = 17;
    const NATIVE_SERVICE: &str = "native";
    const SESSIONS_SCOPE: &str = "sessions";
    const APP_VERSION: &str = "test";
    const NATIVE_PROTOCOL: u32 = 7;
    const PROCESS_ID: u32 = 3141;
    const UNKNOWN_OUTCOME: &str = "unknown";
    const DEADLINE_FIELD: &str = "deadline_ms";
    const EPOCH_FIELD: &str = "expected_epoch";
    const WHEN_FIELD: &str = "when";
    const SERVER_NAME: &str = "quiet-otter.eu.d.caudra.net";
    const IPV6_CANDIDATE: &str = "[2001:db8:1::22]:41641";
    const PUBLIC_CANDIDATE: &str = "203.0.113.7:51234";
    const TAILSCALE_CANDIDATE: &str = "100.64.0.2:41641";
    const LAN_CANDIDATE: &str = "192.168.1.20:41641";
    const DIRECT_CANDIDATES_TYPE: &str = "direct_candidates";
    const NEWER_WAY: &str = "punched";
    const ROUND: Counter = Counter(9_007_199_254_740_993);
    const SEEN: &str = "198.51.100.4:51234";
    const LOCAL: &str = "192.168.1.20:51234";
    const PUNCH_IN_MS: Counter = Counter(50);
    const PUNCH_OFFER_TYPE: &str = "punch_offer";
    const KEY_FIELD: &str = "key";
    const MANAGEMENT_TYPE: &str = "management";

    fn move_request(when: MoveWhen) -> Message {
        Message::Move {
            op_id: random_id().unwrap(),
            session: SESSION.into(),
            from_instance: random_id().unwrap(),
            to_instance: random_id().unwrap(),
            expected_epoch: HOLDER_EPOCH,
            deadline_ms: DEADLINE_MS,
            when,
        }
    }

    fn hello() -> Hello {
        let identity = NodeIdentity::generate().unwrap();
        Hello {
            node_key: identity.public().ed25519_public.clone(),
            noise_key: identity.public().x25519_public.clone(),
            instance: random_id().unwrap(),
            process_kind: ProcessKind::Tui,
            pid: PROCESS_ID,
            app_version: APP_VERSION.into(),
            link_versions: BTreeSet::from([WIRE_VERSION]),
            native_version: Some(NATIVE_PROTOCOL),
            features: BTreeSet::from([NATIVE_SERVICE.into()]),
            required_features: BTreeSet::new(),
            computer: None,
            computer_protocol: None,
            policy: Policy::default(),
            label: None,
            management: Default::default(),
            tenure: None,
        }
    }

    #[test_case(MoveWhen::Idle; "idle")]
    #[test_case(MoveWhen::Now; "now")]
    fn move_round_trip(when: MoveWhen) {
        let message = move_request(when);
        let encoded = message.encode().unwrap();
        assert_eq!(Message::decode(&encoded).unwrap(), message);
        let wire: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(wire[DEADLINE_FIELD], DEADLINE_MS.0.to_string());
        assert_eq!(wire[EPOCH_FIELD], HOLDER_EPOCH.0.to_string());
        message.validate_local_control().unwrap();
    }

    #[test_case(DEADLINE_FIELD; "deadline")]
    #[test_case(EPOCH_FIELD; "epoch")]
    #[test_case(WHEN_FIELD; "when")]
    fn move_requires_release_fields(field: &str) {
        let mut wire: Value =
            serde_json::from_slice(&move_request(MoveWhen::Idle).encode().unwrap()).unwrap();
        wire.as_object_mut().unwrap().remove(field);
        assert!(Message::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    }

    #[test_case(MoveOutcome::Released { write_version: Some(WRITE_VERSION) }; "saved")]
    #[test_case(MoveOutcome::Released { write_version: None }; "never_saved")]
    #[test_case(MoveOutcome::Refused { reason: MoveRefusal::UnsavedEdits }; "unsaved_edits")]
    #[test_case(MoveOutcome::Refused { reason: MoveRefusal::BusyTurn }; "busy_turn")]
    #[test_case(MoveOutcome::Refused { reason: MoveRefusal::StaleEpoch }; "stale_epoch")]
    #[test_case(MoveOutcome::Refused { reason: MoveRefusal::NotHeld }; "not_held")]
    #[test_case(MoveOutcome::TimedOut; "timed_out")]
    fn move_result_round_trip(outcome: MoveOutcome) {
        let message = Message::move_result(random_id().unwrap(), outcome.clone()).unwrap();
        let decoded = Message::decode(&message.encode().unwrap()).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(decoded.move_outcome().unwrap(), Some(outcome));
        decoded.validate_local_control().unwrap();
    }

    #[test_case(None, None; "missing_value")]
    #[test_case(Some(json!({ "outcome": UNKNOWN_OUTCOME })), None; "unknown_outcome")]
    #[test_case(Some(serde_json::to_value(MoveOutcome::TimedOut).unwrap()), Some(UNKNOWN_OUTCOME.into()); "unexpected_code")]
    fn invalid_move_results_are_refused(value: Option<Value>, code: Option<String>) {
        let message = Message::Result {
            op_id: random_id().unwrap(),
            state: MOVE_RESULT_STATE.into(),
            value,
            code,
        };
        assert!(message.validate_local_control().is_err());
        if let Err(LinkError::Protocol(reason)) = message.move_outcome() {
            assert_eq!(reason, INVALID_MOVE_RESULT);
        }
    }

    #[test_case(false; "node_requests")]
    #[test_case(true; "hub_requests")]
    fn local_control_negotiation_restricts_both_directions(reverse: bool) {
        let mut local = hello();
        let mut peer = hello();
        local.policy.services.insert(LOCAL_CONTROL_SERVICE.into());
        if reverse {
            std::mem::swap(&mut local, &mut peer);
        }
        let selected = local.negotiate(&peer, HOLDER_EPOCH).unwrap();
        assert_eq!(selected, peer.negotiate(&local, HOLDER_EPOCH).unwrap());
        assert!(selected.is_local_control());
        assert_eq!(selected.native_version, None);
        assert_eq!(
            selected.features,
            BTreeSet::from([LOCAL_CONTROL_SERVICE.into()])
        );
        for message in [Message::Hello(local), Message::HelloAck(selected)] {
            assert_eq!(
                Message::decode(&message.encode().unwrap()).unwrap(),
                message
            );
        }
    }

    #[test_case(false; "local_requires_native")]
    #[test_case(true; "peer_requires_native")]
    fn local_control_does_not_satisfy_required_data_features(peer_requires: bool) {
        let mut local = hello();
        let mut peer = hello();
        local.policy.services.insert(LOCAL_CONTROL_SERVICE.into());
        let requires = if peer_requires { &mut peer } else { &mut local };
        requires.required_features.insert(NATIVE_SERVICE.into());
        assert!(matches!(
            local.negotiate(&peer, HOLDER_EPOCH),
            Err(LinkError::Closed(CloseCode::VersionMismatch))
        ));
    }

    #[test_case(true, false, false; "extra_service")]
    #[test_case(false, true, false; "scope")]
    #[test_case(false, false, true; "new_sessions")]
    fn local_control_rejects_broader_policy(service: bool, scope: bool, allow_new_sessions: bool) {
        let mut local = hello();
        local.policy.services.insert(LOCAL_CONTROL_SERVICE.into());
        if service {
            local.policy.services.insert(NATIVE_SERVICE.into());
        }
        if scope {
            local.policy.scopes.insert(SESSIONS_SCOPE.into());
        }
        local.policy.allow_new_sessions = allow_new_sessions;
        assert!(matches!(
            local.negotiate(&hello(), HOLDER_EPOCH),
            Err(LinkError::Closed(CloseCode::PolicyDenied))
        ));
    }

    #[test_case(Message::Policy(Policy::default()); "policy_cannot_upgrade")]
    #[test_case(Message::Saved { session: SESSION.into() }; "saved")]
    #[test_case(Message::Addresses { addresses: Vec::new() }; "addresses")]
    #[test_case(Message::DirectCandidates { server_name: SERVER_NAME.into(), candidates: Vec::new() }; "direct_candidates")]
    #[test_case(Message::PunchRequest { round: ROUND, local: Vec::new() }; "punch_request")]
    #[test_case(Message::SignedIn { devices: Vec::new() }; "signed_in")]
    #[test_case(Message::Management { management: Management::Managing, tenure: None }; "management")]
    #[test_case(Message::Unlink { op_id: random_id().unwrap(), reason: UNKNOWN_OUTCOME.into() }; "unlink")]
    #[test_case(Message::OperationStatus { op_id: random_id().unwrap() }; "operation_status")]
    #[test_case(Message::Result { op_id: random_id().unwrap(), state: UNKNOWN_OUTCOME.into(), value: None, code: None }; "unrelated_result")]
    fn local_control_refuses_other_operations(message: Message) {
        assert!(matches!(
            message.validate_local_control(),
            Err(LinkError::Closed(CloseCode::PolicyDenied))
        ));
    }

    #[test]
    fn direct_candidates_travel_as_addresses_and_ways() {
        let message = Message::DirectCandidates {
            server_name: SERVER_NAME.into(),
            candidates: vec![
                DirectCandidate {
                    address: IPV6_CANDIDATE.parse().unwrap(),
                    via: DirectVia::Ipv6,
                },
                DirectCandidate {
                    address: PUBLIC_CANDIDATE.parse().unwrap(),
                    via: DirectVia::Public,
                },
                DirectCandidate {
                    address: TAILSCALE_CANDIDATE.parse().unwrap(),
                    via: DirectVia::Tailscale,
                },
                DirectCandidate {
                    address: LAN_CANDIDATE.parse().unwrap(),
                    via: DirectVia::Lan,
                },
            ],
        };

        let encoded = message.encode().unwrap();

        assert_eq!(Message::decode(&encoded).unwrap(), message);
        let wire: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(
            wire,
            json!({
                "v": WIRE_VERSION,
                "type": DIRECT_CANDIDATES_TYPE,
                "server_name": SERVER_NAME,
                "candidates": [
                    { "address": IPV6_CANDIDATE, "via": "ipv6" },
                    { "address": PUBLIC_CANDIDATE, "via": "public" },
                    { "address": TAILSCALE_CANDIDATE, "via": "tailscale" },
                    { "address": LAN_CANDIDATE, "via": "lan" },
                ],
            })
        );
    }

    #[test_case(Management::Managing, "managing"; "managing")]
    #[test_case(Management::Operational, "operational"; "operational")]
    #[test_case(Management::OptedOut, "opted_out"; "opted_out")]
    fn management_travels_by_its_name(management: Management, name: &str) {
        let tenure = random_id().unwrap();
        let message = Message::Management {
            management,
            tenure: Some(tenure.clone()),
        };

        let encoded = message.encode().unwrap();

        assert_eq!(Message::decode(&encoded).unwrap(), message);
        assert_eq!(
            serde_json::from_slice::<Value>(&encoded).unwrap(),
            json!({
                "v": WIRE_VERSION,
                "type": MANAGEMENT_TYPE,
                "management": name,
                "tenure": tenure.to_string(),
            })
        );
    }

    #[test]
    fn a_way_a_newer_hub_names_decodes_as_unknown() {
        let wire = json!({
            "v": WIRE_VERSION,
            "type": DIRECT_CANDIDATES_TYPE,
            "server_name": SERVER_NAME,
            "candidates": [{ "address": PUBLIC_CANDIDATE, "via": NEWER_WAY }],
        });

        let decoded = Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap();

        assert_eq!(
            decoded,
            Message::DirectCandidates {
                server_name: SERVER_NAME.into(),
                candidates: vec![DirectCandidate {
                    address: PUBLIC_CANDIDATE.parse().unwrap(),
                    via: DirectVia::Unknown,
                }],
            }
        );
    }

    #[test_case(DIRECT_FEATURE, true, true, true ; "direct_both_offer_it")]
    #[test_case(DIRECT_FEATURE, true, false, false ; "direct_old_node")]
    #[test_case(DIRECT_FEATURE, false, true, false ; "direct_old_hub")]
    #[test_case(PUNCH_FEATURE, true, true, true ; "punch_both_offer_it")]
    #[test_case(PUNCH_FEATURE, true, false, false ; "punch_old_node")]
    #[test_case(PUNCH_FEATURE, false, true, false ; "punch_old_hub")]
    fn a_feature_is_selected_only_when_both_offer_it(
        feature: &str,
        hub_offers: bool,
        node_offers: bool,
        selected: bool,
    ) {
        let (mut hub, mut node) = (hello(), hello());
        for (greeting, offers) in [(&mut hub, hub_offers), (&mut node, node_offers)] {
            if offers {
                greeting.features.insert(feature.into());
            }
        }

        let negotiated = hub.negotiate(&node, HOLDER_EPOCH).unwrap();

        assert_eq!(negotiated.features.contains(feature), selected);
        assert_eq!(negotiated, node.negotiate(&hub, HOLDER_EPOCH).unwrap());
    }

    fn punch_offer(key: PunchKey) -> Message {
        Message::PunchOffer {
            round: ROUND,
            key,
            seen: Some(SEEN.parse().unwrap()),
            candidates: vec![DirectCandidate {
                address: PUBLIC_CANDIDATE.parse().unwrap(),
                via: DirectVia::Public,
            }],
            in_ms: PUNCH_IN_MS,
        }
    }

    #[test]
    fn a_punch_request_and_offer_round_trip() {
        let key = PunchKey::generate().unwrap();
        let request = Message::PunchRequest {
            round: ROUND,
            local: vec![LOCAL.parse().unwrap()],
        };

        for message in [request, punch_offer(key.clone())] {
            assert_eq!(
                Message::decode(&message.encode().unwrap()).unwrap(),
                message
            );
        }
        let wire: Value =
            serde_json::from_slice(&punch_offer(key.clone()).encode().unwrap()).unwrap();
        assert_eq!(wire["type"], PUNCH_OFFER_TYPE);
        assert_eq!(wire["round"], ROUND.0.to_string());
        assert_eq!(
            BASE64_URL_SAFE_NO_PAD
                .decode(wire[KEY_FIELD].as_str().unwrap())
                .unwrap(),
            key.bytes()
        );
    }

    #[test_case(PUNCH_KEY_BYTES - 1 ; "short")]
    #[test_case(PUNCH_KEY_BYTES + 1 ; "long")]
    fn a_punch_key_of_another_length_is_refused(length: usize) {
        let mut wire: Value =
            serde_json::from_slice(&punch_offer(PunchKey::generate().unwrap()).encode().unwrap())
                .unwrap();
        wire[KEY_FIELD] = json!(BASE64_URL_SAFE_NO_PAD.encode(vec![0; length]));

        assert!(Message::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    }

    #[test]
    fn a_punch_key_never_shows_in_debug_output() {
        let key = PunchKey::generate().unwrap();

        let shown = format!("{:?}", punch_offer(key.clone()));

        assert!(!shown.contains(&BASE64_URL_SAFE_NO_PAD.encode(key.bytes())));
        assert!(!shown.contains(&format!("{:?}", key.bytes())));
    }
    fn lent(name: &str, origin: Option<&str>) -> HubProviderAccount {
        HubProviderAccount {
            provider: PROVIDER.to_owned(),
            provider_account: name.to_owned(),
            kind: HubProviderAccountKind::Subscription,
            origin: origin.map(str::to_owned),
        }
    }

    /// A name that left and one that arrived with the same origin are a
    /// rename, unless no origin or more than one account names it.
    #[test_case(vec![lent(WORK, Some(ORIGIN))], vec![lent(TEAM, Some(ORIGIN))], &[(WORK, TEAM)] ; "renamed")]
    #[test_case(vec![lent(WORK, Some(ORIGIN))], vec![lent(TEAM, Some(OTHER_ORIGIN))], &[] ; "another_account")]
    #[test_case(vec![lent(WORK, None)], vec![lent(TEAM, None)], &[] ; "no_origin")]
    #[test_case(vec![lent(WORK, Some(ORIGIN))], vec![lent(WORK, Some(ORIGIN)), lent(TEAM, Some(ORIGIN))], &[] ; "kept")]
    #[test_case(vec![lent(WORK, Some(ORIGIN))], vec![lent(TEAM, Some(ORIGIN)), lent(SPARE, Some(ORIGIN))], &[] ; "two_arrivals")]
    #[test_case(vec![lent(WORK, Some(ORIGIN)), lent(SPARE, Some(ORIGIN))], vec![lent(TEAM, Some(ORIGIN))], &[] ; "two_leavers")]
    fn a_rename_is_one_origin_under_a_new_name(
        before: Vec<HubProviderAccount>,
        after: Vec<HubProviderAccount>,
        expected: &[(&str, &str)],
    ) {
        let renames: Vec<(&str, &str)> = HubProviderAccount::renames(&before, &after)
            .into_iter()
            .map(|(from, to)| (from.provider_account.as_str(), to.provider_account.as_str()))
            .collect();

        assert_eq!(renames, expected);
    }

    fn origins(slugs: &[(&str, &str)]) -> BTreeMap<String, String> {
        slugs
            .iter()
            .map(|(slug, origin)| ((*slug).to_owned(), (*origin).to_owned()))
            .collect()
    }

    /// A name that left and one that arrived with the same origin are a
    /// rename, unless another name that left or arrived shares it.
    #[test_case(&[(WORK, ORIGIN)], &[(TEAM, ORIGIN)], &[(WORK, TEAM)] ; "renamed")]
    #[test_case(&[(WORK, ORIGIN)], &[(TEAM, OTHER_ORIGIN)], &[] ; "another_origin")]
    #[test_case(&[(WORK, ORIGIN)], &[(WORK, ORIGIN), (TEAM, ORIGIN)], &[] ; "kept")]
    #[test_case(&[(WORK, ORIGIN)], &[(TEAM, ORIGIN), (SPARE, ORIGIN)], &[] ; "two_arrivals")]
    #[test_case(&[(WORK, ORIGIN), (SPARE, ORIGIN)], &[(TEAM, ORIGIN)], &[] ; "two_leavers")]
    #[test_case(&[(WORK, ORIGIN), (SPARE, OTHER_ORIGIN)], &[(TEAM, ORIGIN), (PROVIDER, OTHER_ORIGIN)], &[(SPARE, PROVIDER), (WORK, TEAM)] ; "two_renames")]
    fn a_rename_by_origin_is_one_origin_under_a_new_name(
        before: &[(&str, &str)],
        after: &[(&str, &str)],
        expected: &[(&str, &str)],
    ) {
        let (before, after) = (origins(before), origins(after));

        assert_eq!(origin_renames(&before, &after), expected);
    }

    fn endpoint(class: ModelClass, name: &str, origin: Option<&str>) -> HubEndpoint {
        HubEndpoint {
            version: HUB_ENDPOINT_VERSION,
            class,
            name: name.to_owned(),
            protocol: PROTOCOL.to_owned(),
            base_url: BASE_URL.to_owned(),
            model: MODEL.to_owned(),
            dimensions: None,
            images: None,
            allow_http: false,
            keyed: true,
            origin: origin.map(str::to_owned),
        }
    }

    /// An endpoint renamed within its class pairs by origin, never with one
    /// of the other class or one without an origin.
    #[test_case(vec![endpoint(ModelClass::Embeddings, TEAM, Some(ORIGIN))], &[(WORK, TEAM)] ; "renamed")]
    #[test_case(vec![endpoint(ModelClass::Decisions, TEAM, Some(ORIGIN))], &[] ; "another_class")]
    #[test_case(vec![endpoint(ModelClass::Embeddings, TEAM, None)], &[] ; "no_origin")]
    #[test_case(vec![endpoint(ModelClass::Embeddings, TEAM, Some(ORIGIN)), endpoint(ModelClass::Embeddings, SPARE, Some(ORIGIN))], &[] ; "two_arrivals")]
    fn an_endpoint_rename_pairs_within_its_class(
        after: Vec<HubEndpoint>,
        expected: &[(&str, &str)],
    ) {
        let before = [endpoint(ModelClass::Embeddings, WORK, Some(ORIGIN))];

        let renames = HubEndpoint::renames(&before, &after);

        let expected: Vec<(ModelClass, String, String)> = expected
            .iter()
            .map(|(from, to)| (ModelClass::Embeddings, (*from).to_owned(), (*to).to_owned()))
            .collect();
        assert_eq!(renames, expected);
    }

    #[test_case(endpoint(ModelClass::Embeddings, TEAM, Some(ORIGIN)), true ; "renamed")]
    #[test_case(endpoint(ModelClass::Embeddings, WORK, Some(ORIGIN)), true ; "unchanged")]
    #[test_case(HubEndpoint { model: TEAM.to_owned(), ..endpoint(ModelClass::Embeddings, TEAM, Some(ORIGIN)) }, false ; "another_model")]
    #[test_case(endpoint(ModelClass::Embeddings, TEAM, Some(OTHER_ORIGIN)), false ; "another_origin")]
    fn an_endpoint_is_renamed_as_one_that_differs_only_in_name(renamed: HubEndpoint, same: bool) {
        let endpoint = endpoint(ModelClass::Embeddings, WORK, Some(ORIGIN));

        assert_eq!(endpoint.renamed_as(&renamed), same);
    }
}
