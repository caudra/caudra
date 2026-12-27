//! Other Caudra processes linked to this server. A node dials in, over the
//! server's socket on this machine or a WebSocket on its port from another,
//! proves the keys it paired with, and from then on serves its sessions,
//! files and terminals to the hub through the same [`Node`] trait as the
//! server's own node. `channels::serve_link` is the node's side of a link.

mod acp_scope;
mod api;
mod channels;
mod command;
#[cfg_attr(not(any(test, caudra_computers)), expect(dead_code))]
mod computer;
#[cfg(caudra_computers)]
pub(crate) use computer::{
    ArchiveAction, ArchiveView, ComputerTarget, RemoteAction, Review, SessionAction,
    SessionRefusal, TurnView,
};
#[cfg(target_os = "linux")]
pub use computer::{AskError, ComputerAsk, ask_from_computer, managed_computer_node};
mod controls;
mod dial;
mod directory;
#[cfg(caudra_computers)]
mod firewall_command;
#[cfg(caudra_computers)]
mod firewall_sync;
mod headless;
mod hub_assignments;
mod hub_endpoints;
mod hub_env;
#[cfg(caudra_computers)]
mod hub_firewall;
mod hub_leases;
mod hub_library;
mod hub_mcp;
mod hub_projects;
mod hub_provider_accounts;
mod hub_providers;
mod lease_work;
mod lending_relay;
mod lent_env;
mod library_store;
mod library_sync;
mod library_unpack;
mod limits;
mod linked;
mod lists;
mod mail;
mod mail_client;
mod memory;
mod memory_api;
mod memory_command;
mod moves;
mod node_controls;
mod policy;
mod probe;
mod projects;
mod quic;
mod registry;
#[cfg(caudra_computers)]
pub(crate) use registry::computers::funding::{FundingAction, FundingError, FundingView};
mod relay;
mod revocations;
mod routing;
mod spaces;
#[cfg(test)]
mod tests;
#[cfg(unix)]
mod tui_links;
mod vault_quota;
mod wake;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::iter;
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process;
#[cfg(any(test, caudra_computers))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use caudra_agent::library::{LibraryListener, LibraryRoots, listen};
use caudra_agent::native::NATIVE_PROTOCOL_VERSION;
#[cfg(caudra_computers)]
use caudra_link::control::FIREWALL_FEATURE;
use caudra_link::control::{
    ADDRESSES_FEATURE, Counter, DIRECT_FEATURE, DirectCandidate as OfferedCandidate, Hello, Holder,
    HubEndpoint, HubProvider, HubProviderAccount, Inventory, InventorySession, LIBRARY_FEATURE,
    LeaseOutcome, LeaseResource, MAIL_ACTOR_FEATURE, MAX_DIRECT_CANDIDATES, MAX_PUNCH_ROUNDS,
    MEMORY_FEATURE, Message, PROJECTS_FEATURE, PUNCH_FEATURE, Policy, ProcessKind, PunchKey,
    QuotaWindowReading, SPACES_FEATURE, StatusActivity, StatusShell, StatusSubagent,
    origin_renames,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::invitation::Invitations;
use caudra_link::todos::TodoSummary;
use caudra_link::transport::Frames;
#[cfg(any(unix, test))]
use caudra_link::transport::VerifiedLocalFrames;
use caudra_link::{
    Acceptor, AddressKind, ChannelKind, CloseCode, Driver, HubAddress, HubAuthenticator, HubTrust,
    Invitation, Link, LinkError, LinkOptions, Management, NodeIdentity, PublicIdentity, Session,
    WIRE_VERSION,
};
use caudra_storage::StateDir;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::{NodeId, SessionId, SpaceId};
use caudra_storage::provider_accounts::ProviderAccountName;
use caudra_storage::sessions::SessionName;
use caudra_terminal_host::status::{BlockKind, PaneShell, PaneState, PaneSubagent};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::{self, JoinSet};
use tokio::time::{self, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::VERSION;
use crate::access::Scope;
use crate::auth::Auth;
use crate::connect::{
    DirectCandidate, PUNCH_IN, Punches, offered_candidates, punch_targets, told_candidates,
};
use crate::events::{Changes, HeldBy, NodePresence, SessionStatus, listed_stall};
use crate::inbox::SpentBudgets;
use crate::instance::SERVE_DIRECTORY;
use crate::interfaces::is_tailscale;
use crate::manage::Enrollments;
use crate::manage::library::mirror::{self, MirrorError, MirrorLock};
use crate::manage::library::store::EntryFile;
use crate::node::{Node, NodeLookup};
use crate::projects::Projects;
use crate::route::{Route, RoutePath};
pub(crate) use api::InstanceView;
pub(crate) use api::{
    INVITATIONS_PATH, LINK_PATH, NODES_PATH, NodeChange, NodeInvitation, NodeView, node_path,
    node_remove_path, routes, upgrade,
};
use api::{PolicyView, SessionCounts};
pub use caudra_link::control::NodeLabel;
use channels::NativeHost;
pub(crate) use channels::{HostedSessions, TuiSessions};
pub use command::{
    NO_HUB_LINE, NO_NODES_LINE, NODE_PAIR_LINE, SHELL_HISTORY_LINE, grant_node, invite_node,
    node_lines, remove_node, revoke_node,
};
pub use controls::{
    AttachError, LinkPath, LinkPhase, LinkWatch, LinkedControl, LinkedHubStatus, NOT_ON_HUB,
    ProcessLinkStatus,
};
pub use dial::LinkStore;
use directory::announced_name;
#[cfg(caudra_computers)]
pub use firewall_command::{
    HubFirewallReview, HubFirewallSaid, HubProfileEdit, HubRules, NO_HUB_PROFILES_LINE,
    assign_hub_firewall, create_hub_firewall, edit_hub_firewall, hub_firewall_lines,
    hub_firewall_profile_lines, import_hub_firewall, remove_hub_firewall, review_hub_firewall,
};
#[cfg(caudra_computers)]
use firewall_sync::HubFirewall;
#[cfg(caudra_computers)]
pub(crate) use firewall_sync::keep_own_firewalls;
pub(crate) use headless::machine_name;
pub use headless::{
    HeadlessNode, LinkedProcess, NO_PAIRED_HUB_LINE, NODE_READY_LINE, NodeError, NodeParts,
    NodePolicy, has_linked_machine, hub_lines, hub_status, linked_labels, manage_hub, own_node_id,
    pair_hub, pair_unless_paired, remove_hub, reset_key, reset_key_preview,
};
use hub_library::{Watch, keep_own_grants, reconciled};
use hub_mcp::McpSignIns;
#[cfg(test)]
use hub_provider_accounts::Pause;
pub use hub_provider_accounts::follow_provider_account_renames;
pub(crate) use hub_provider_accounts::{
    Assignment, HubProviderAccountsStore, LendingBreak, lending_break, rename_lending_break,
};
use hub_provider_accounts::{Lending, NodeReading, Refusals};
use lease_work::{InFlight, LeaseWork, LinkWork};
pub use lent_env::install_hub_choices;
pub(crate) use lent_env::{LentEnvStore, config_id, install_hub_side};
use library_store::Catalog;
pub(crate) use library_store::HubLibrary;
pub use limits::{LimitDefaults, LimitsChange, change_limits, limit_lines, services_in_force};
pub(crate) use limits::{NodeLimits, limits_in_force};
pub(crate) use linked::{
    HUB_HEADER_PREFIX, POLICY_REVISION_HEADER, PROTOCOL_HEADER, SESSION_HEADER,
};
use linked::{HubLink, LinkedNode};
use lists::{Heard, Watched, listed};
use mail::{HubRouter, mail_only};
pub(crate) use mail_client::local_hub;
pub use mail_client::{
    MAIL_OFF, MailHubError, MailLink, NO_SUCH_TOKEN, NOT_A_SUBSCRIBE_TOKEN, NOT_THE_HUB,
    change_mail_token, create_mail_subscription, create_mail_token, hub_reach, mail_command,
    mail_subscriptions, mail_tokens, pause_mail, remove_mail_subscription, revoke_mail_token,
};
pub use memory_command::{CollectionsError, collection_lines};
pub use node_controls::NodeControls;
pub(crate) use policy::PAUSED;
#[cfg(test)]
pub(crate) use policy::POLICY_CHANGED;
use policy::canonical_roots;
pub(crate) use policy::{
    ChannelPolicy, CheckoutRoot, LentRoots, PolicyAdmission, spawn, spawn_blocking,
};
pub use policy::{LiveNodePolicy, PolicySnapshot};
pub use quic::LinkTransport;
pub(crate) use registry::Removal;
use registry::{Grant, NodeRecord, NodeRegistry};
pub(crate) use routing::{RoutingRefusal, Selection, WORKTREES_SEGMENT};
pub(crate) use spaces::{HubSpaces, SpacesView, Unfit};
use spaces::{MachineGate, MachineSpaces};
#[cfg(unix)]
pub(crate) use tui_links::TuiLinks;
#[cfg(test)]
pub(crate) use vault_quota::NodeDeadlines;
pub(crate) use vault_quota::{VaultQuota, node_deadlines};

const IDLE: &str = "idle";
/// How often each link reads the hub's provider accounts again, so a key replaced or
/// removed by another process withdraws what was lent of it.
const VAULT_REREAD_EVERY: Duration = Duration::from_secs(15);
const WORKING: &str = "working";
const BLOCKED: &str = "blocked";
const BLOCKED_ON_PERMISSION: &str = "blocked_on_permission";
const BLOCKED_ON_QUESTION: &str = "blocked_on_question";
const BLOCKED_ON_AUTH: &str = "blocked_on_auth";
const BLOCKED_ON_PLAN: &str = "blocked_on_plan";
const BLOCKED_ON_SECRET: &str = "blocked_on_secret";
const BLOCKED_ON_PROVIDER: &str = "blocked_on_provider";
const DONE: &str = "done";
const ERROR: &str = "error";
const FRAGMENT: char = '#';
/// How the nodes list names a process of this machine.
const LOCAL_LABEL: &str = "This machine";
/// What a server that cannot link says, before the error and the remedy.
const LINKING_OFF: &str = "Caudra processes cannot link to this server. It could not open its link key or its list of paired nodes:";
const RESTART_TO_LINK: &str = "Fix that, then restart the server with caudra serve --replace.";
const REMOTE_TUI_REFUSED: &str = "refused a TUI's link from another machine: a TUI reaches a paired hub only through the caudra node of its machine";
const OTHER_HUB_MANAGES: &str = "another hub manages this machine";

/// How the hub reaches a node: one that paired from another machine, or a
/// process of this machine that shares the server's state, and so its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NodeKind {
    Remote,
    Local,
}

/// The punch rounds of one link: the one running, and how many it ran.
#[derive(Default)]
struct Punching {
    tasks: JoinSet<()>,
    rounds: u32,
}

/// Whether a hub may punch toward `address`, a local address a node named
/// rather than one the relay saw: never port 0 or an unspecified,
/// loopback, multicast or broadcast address.
fn punchable(address: SocketAddr) -> bool {
    let ip = address.ip();
    let broadcast = matches!(ip, IpAddr::V4(ip) if ip.is_broadcast());
    address.port() != 0
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_multicast()
        && !broadcast
}

/// Where a hub with candidates `direct` punches toward a node in a round:
/// where the relay saw its link arrive from, `seen`, and the addresses it
/// `gathered` for the round, those of a family a public candidate is in,
/// then the addresses on its own networks it named, `local`, that a punch
/// may aim at, each once.
fn round_targets(
    direct: &[DirectCandidate],
    seen: SocketAddr,
    gathered: &[SocketAddr],
    local: Vec<SocketAddr>,
) -> Vec<SocketAddr> {
    let mut targets = punch_targets(direct, iter::once(seen).chain(gathered.iter().copied()));
    let local = local
        .into_iter()
        .map(|address| SocketAddr::new(address.ip().to_canonical(), address.port()))
        .filter(|address| punchable(*address))
        .take(MAX_DIRECT_CANDIDATES);
    for address in local {
        if !targets.contains(&address) {
            targets.push(address);
        }
    }
    targets
}

/// The invitations not yet redeemed and the nodes paired, which the
/// handshake asks before it confirms a node.
struct Pairing {
    registry: NodeRegistry,
    /// Held by each redemption, on a blocking thread, while it saves the
    /// node it trusts, so a worker that wants it awaits it instead.
    invitations: AsyncMutex<Invitations<Grant>>,
}

impl Pairing {
    /// The record of node `id` while it may link, once what its `hello` says
    /// of it is saved: its name when it has none yet, and whether this hub
    /// manages it, and in which tenure. Once it may not link, the code its link
    /// closes with: `Removed` once its record went.
    fn admit(&self, id: &str, hello: Option<&Hello>) -> Result<NodeRecord, CloseCode> {
        if self.registry.revoked(id) {
            return Err(CloseCode::Revoked);
        }
        if let Some(hello) = hello
            && let Err(error) = self.registry.told(
                id,
                hello.label.as_ref().map(NodeLabel::as_str),
                hello.management,
                hello.tenure.as_ref(),
            )
        {
            tracing::warn!(node = %id, %error, "could not save what a node told of itself");
        }
        self.registry
            .list()
            .map_err(|error| {
                tracing::warn!(node = %id, %error, "could not read a node's record");
                CloseCode::Revoked
            })?
            .into_iter()
            .find(|record| record.id == id)
            .ok_or(CloseCode::Removed)
    }
}

struct Trust(Arc<Pairing>);

impl HubAuthenticator for Trust {
    fn invitation<'a>(
        &'a self,
        locator: &'a Locator,
    ) -> BoxFuture<'a, caudra_link::Result<[u8; 32]>> {
        async move {
            self.0
                .invitations
                .lock()
                .await
                .lookup(locator, Instant::now())
        }
        .boxed()
    }

    /// Trusts the node before it spends the invitation, under the lock
    /// every redemption takes, so of two proofs one wins and a node whose
    /// trust was not saved can redeem the invitation again. A redemption
    /// its handshake dropped still runs to its end.
    fn commit_pair<'a>(
        &'a self,
        locator: &'a Locator,
        peer: &'a PublicIdentity,
    ) -> BoxFuture<'a, caudra_link::Result<()>> {
        let (pairing, locator, peer) = (Arc::clone(&self.0), locator.clone(), peer.clone());
        let now = Instant::now();
        async move {
            let record = blocking(move || {
                pairing
                    .invitations
                    .blocking_lock()
                    .redeem(&locator, now, |grant| {
                        pairing.registry.trust(&peer, now_ms(), grant)
                    })
            })
            .await??;
            tracing::info!(node = %record.id, "paired a node");
            Ok(())
        }
        .boxed()
    }

    fn authorize<'a>(&'a self, peer: &'a PublicIdentity) -> BoxFuture<'a, caudra_link::Result<()>> {
        let (pairing, peer) = (Arc::clone(&self.0), peer.clone());
        async move { blocking(move || pairing.registry.authorize(&peer, now_ms()).map(drop)).await? }
            .boxed()
    }
}

/// Runs `work`, which reads or writes a link file, on a blocking thread, to
/// its end even when its caller is dropped: a slow disk holds a write for
/// as long as its fsync takes.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, LinkError> {
    task::spawn_blocking(work)
        .await
        .map_err(|error| LinkError::Io(io::Error::other(error)))
}

/// One process of a node with a link open.
struct Attached {
    inventoried: bool,
    instance: Locator,
    process_kind: ProcessKind,
    pid: u32,
    app_version: String,
    linked_at: u64,
    epoch: u64,
    link: HubLink,
    policy: PolicyView,
    /// The revision of `policy`, for the answers that wait for one.
    revision: watch::Sender<u64>,
    carries: Carries,
    /// What the process last said of how often the node's lists changed.
    heard: Option<Heard>,
}

impl Attached {
    fn node(&self, auth: &Arc<Auth>, gate: MachineGate) -> LinkedNode {
        LinkedNode::new(
            self.link.clone(),
            Arc::clone(auth),
            self.revision.subscribe(),
            gate,
        )
    }

    /// Whether it lends the server its folders: a TUI, which links only on
    /// the hub's own machine, while its link carries channels.
    fn lends(&self) -> bool {
        self.process_kind == ProcessKind::Tui && self.carries == Carries::Channels
    }
}

/// What a process's link carries besides its control channel. Only a link
/// that carries channels lists the process, routes to it, or shows its node
/// online.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carries {
    Channels,
    /// What the process holds and Moves, as a link it opens while its normal
    /// links are off.
    Control,
    /// Its one `mail` channel, as a process that messages and serves the hub
    /// nothing else opens.
    Mail,
}

/// A session a node announced, as it last told it.
struct Announced {
    /// What the node calls it, `Untitled` where it told no name.
    name: SessionName,
    holder: Holder,
    pid: u32,
    state: Option<PaneState>,
    /// What the session runs, `None` from a node too old to tell it.
    activity: Option<StatusActivity>,
    offline: bool,
    /// The node's own store saved it, as the node told.
    saved: bool,
    /// The holder's tenure of it, which a Move names.
    epoch: Counter,
    /// The space the node told it works in, `Some(None)` while nobody decided
    /// it and for one this build cannot read.
    space: Option<Option<SpaceId>>,
}

/// A node with the processes it has linked, newest last, and the sessions
/// they announced, which stay, offline, once the process that holds them
/// goes, unless it was a process of this machine.
struct Linked {
    kind: NodeKind,
    /// What the hub calls the node, read and changed with `scopes`.
    label: String,
    /// What the hub grants the node, as its record held when a process last
    /// linked, or the owner last changed it: every scope for a process of
    /// this machine.
    scopes: BTreeSet<Scope>,
    instances: Vec<Attached>,
    sessions: BTreeMap<SessionId, Announced>,
    watched: Watched,
    /// Whether the node lets this hub manage it, as its record held once
    /// what it last told was saved: always for a process of this machine.
    management: Management,
    spaces: MachineSpaces,
}

/// Why a server links no process. It opens its key and its paired nodes
/// once, as it starts, so this lasts until it restarts.
#[derive(Debug, thiserror::Error)]
#[error("{} {}. {}", LINKING_OFF, .0, RESTART_TO_LINK)]
pub(crate) struct LinkingUnavailable(#[from] LinkError);

/// The server's side of every link: the handshake with its key, the nodes
/// it trusts, and the links open now.
pub(crate) struct LinkHub {
    acceptor: Acceptor<Trust>,
    pairing: Arc<Pairing>,
    hello: Hello,
    addresses: watch::Sender<Vec<HubAddress>>,
    /// Where the server's direct endpoint takes connections, which connect
    /// publishes, and remote nodes are told of.
    direct: watch::Sender<Vec<DirectCandidate>>,
    /// What punches from the direct endpoint's socket toward remote nodes
    /// that ask.
    punches: Arc<Punches>,
    epoch: AtomicU64,
    linked: Mutex<HashMap<String, Linked>>,
    /// Held while one change of a node's grants is checked, saved and
    /// published, so changes publish in the order they were saved, and
    /// while a revocation or removal takes them back, so no grant checked
    /// before lands after.
    granting: Mutex<()>,
    /// Counts the grants published, each under `linked`, so a link that read
    /// its node's scopes before one was reads them again.
    grants: AtomicU64,
    /// Each node that linked, unlinked, or was revoked since the server
    /// started, as it last did.
    presences: Mutex<BTreeMap<String, NodePresence>>,
    changed: Changes,
    auth: Arc<Auth>,
    stop: CancellationToken,
    /// The remote nodes whose links the stop ended, with when, saved by
    /// [`Self::note_seen_at_stop`] once the server's runtime stopped.
    seen_at_stop: Mutex<Vec<(String, u64)>>,
    /// Numbers each fetch of a node's lists.
    fetches: AtomicU64,
    /// The server's own host, which joins native channels to its sessions.
    own: OnceLock<NativeHost>,
    /// The server's own projects, which list the folders the TUIs of this
    /// machine lend it while they link.
    own_projects: OnceLock<Arc<Projects>>,
    /// What routes mail once the server routes it, or why it cannot.
    mail: OnceLock<Result<HubRouter, String>>,
    /// What keeps the global memory collections it shares in step with its
    /// nodes, while the server shares them.
    memory: OnceLock<Arc<memory::HubMemory>>,
    /// Moves each time what the hub's inbox lists may have changed.
    inbox: watch::Sender<u64>,
    budgets: Arc<SpentBudgets>,
    /// The Moves asked of linked processes, by operation, until answered.
    moves: Mutex<HashMap<Locator, moves::Pending>>,
    /// Where the server's own sessions, and those of the processes sharing its state, are
    /// saved.
    store: StateDir,
    /// Which of the hub's provider accounts each node may use.
    hub_provider_accounts: Arc<HubProviderAccountsStore>,
    /// The shell variables the hub lends, and which its own shell commands
    /// use.
    lent_env: Arc<LentEnvStore>,
    /// The skills, profiles and commands the hub keeps to assign.
    hub_library: Arc<HubLibrary>,
    /// Tells the library's subscribers each change of the hub's own
    /// entries this process hears of, while it lives.
    _own_library: LibraryListener,
    /// The library channels of the nodes it manages, and what each node
    /// last said of the entries it holds.
    library_sync: library_sync::HubLibrarySync,
    /// The firewall profiles the hub keeps to assign, and the firewall
    /// channels of the nodes it manages.
    #[cfg(caudra_computers)]
    firewall: HubFirewall,
    /// The hub's project registry, and the projects channel of each node it
    /// manages that syncs now.
    project_sync: projects::HubProjectSync,
    /// The hub's spaces, which its nodes have to apply.
    spaces: Arc<HubSpaces>,
    /// The lease requests and quota readings the hub works on for its
    /// nodes, and the lends they share.
    lease_work: LeaseWork,
    /// What the hub knows of its own sign-ins to the MCP servers it lends.
    mcp_sign_ins: McpSignIns,
    /// Whether the hub marked the model calls an earlier server left open as
    /// unresolved. It funds no computer until then.
    #[cfg(caudra_computers)]
    inference_recovered: AtomicBool,
    /// The turns the owner runs in computers, and the last ones that ended.
    #[cfg(caudra_computers)]
    computer_turns: Mutex<computer::LiveTurns>,
    /// Starts the hub's end of each link on a clock that stands still.
    #[cfg(test)]
    still_clocks: AtomicBool,
    /// What a test has the hub say of itself in place of `hello`.
    #[cfg(test)]
    said: OnceLock<Hello>,
}

impl LinkHub {
    /// The hub of the state whose persistent root is `persistent`, keyed
    /// by that state's own key, so a process sharing the state links as
    /// itself. The root is resolved first: the key and the registry refuse
    /// a path through a link, and a home reached through one is common. It
    /// takes back what it lent the nodes removed before it could. Its
    /// library lists the hub's own entries under `own_library`.
    pub(crate) fn open(
        persistent: &Path,
        auth: Arc<Auth>,
        stop: CancellationToken,
        own_library: LibraryRoots,
    ) -> Result<Self, LinkingUnavailable> {
        let root = persistent.canonicalize().map_err(LinkError::Io)?;
        let identity = NodeIdentity::load_or_create(&root)?;
        let public = identity.public().clone();
        let hub_provider_accounts =
            Arc::new(HubProviderAccountsStore::open(&root.join(SERVE_DIRECTORY))?);
        hub_provider_accounts::serve_renames(&root.join(SERVE_DIRECTORY), &hub_provider_accounts);
        let lent_env = Arc::new(LentEnvStore::open(
            &root.join(SERVE_DIRECTORY),
            StateDir::from_path(root.clone()),
        )?);
        lent_env.sweep();
        let hub_library = Arc::new(HubLibrary::open(&root.join(SERVE_DIRECTORY), own_library)?);
        if let Err(error) = reconciled(&hub_library, &hub_provider_accounts, Watch::Opening) {
            tracing::warn!(%error, "could not reconcile who holds the hub's own library entries");
        }
        keep_own_grants(&hub_library, &hub_provider_accounts);
        #[cfg(caudra_computers)]
        let firewall = HubFirewall::open(&root.join(SERVE_DIRECTORY))?;
        let announcing = Arc::clone(&hub_library);
        let own_library = listen(move |_| announcing.own_files_changed());
        let pairing = Arc::new(Pairing {
            registry: NodeRegistry::open(&root.join(SERVE_DIRECTORY))?,
            invitations: AsyncMutex::default(),
        });
        let store = StateDir::from_path(root);
        let spaces = Arc::new(HubSpaces::new(store.clone()));
        let inbox = watch::Sender::new(0);
        let hub = Self {
            acceptor: Acceptor::new(identity, Trust(Arc::clone(&pairing))),
            pairing,
            hello: hello(&public, random_id()?, ProcessKind::Server),
            addresses: watch::channel(Vec::new()).0,
            direct: watch::Sender::new(Vec::new()),
            punches: Arc::default(),
            epoch: AtomicU64::default(),
            linked: Mutex::default(),
            granting: Mutex::default(),
            grants: AtomicU64::default(),
            presences: Mutex::default(),
            changed: Changes::default(),
            auth,
            stop,
            seen_at_stop: Mutex::default(),
            fetches: AtomicU64::default(),
            own: OnceLock::new(),
            own_projects: OnceLock::new(),
            mail: OnceLock::new(),
            memory: OnceLock::new(),
            budgets: Arc::new(SpentBudgets::new(store.clone(), inbox.clone())),
            inbox,
            moves: Mutex::default(),
            store,
            hub_provider_accounts,
            lent_env,
            hub_library,
            _own_library: own_library,
            library_sync: library_sync::HubLibrarySync::new(),
            #[cfg(caudra_computers)]
            firewall,
            project_sync: projects::HubProjectSync::default(),
            spaces,
            lease_work: LeaseWork::default(),
            mcp_sign_ins: McpSignIns::default(),
            #[cfg(caudra_computers)]
            inference_recovered: AtomicBool::default(),
            #[cfg(caudra_computers)]
            computer_turns: Mutex::default(),
            #[cfg(test)]
            still_clocks: AtomicBool::default(),
            #[cfg(test)]
            said: OnceLock::new(),
        };
        hub.take_back_removed();
        hub.mirror_own_library();
        Ok(hub)
    }

    /// Mints an invitation that pairs one node, once, within `ttl`, with a
    /// URL for each of `addresses` the node may dial, and grants that node
    /// `grant`, noted as paired with this invitation.
    pub(crate) async fn invite(
        &self,
        addresses: &[Url],
        ttl: Duration,
        grant: Grant,
    ) -> Result<NodeInvitation, LinkError> {
        self.set_addresses(addresses)?;
        let addresses = self.addresses.borrow().clone();
        let first = addresses.first().ok_or(LinkError::Invitation)?;
        let invitation = Invitation::generate(
            Url::parse(&first.url).map_err(|_| LinkError::Invitation)?,
            self.acceptor.identity().fingerprint(),
        )?;
        let invitation_id = invitation.locator.to_string();
        let grant = Grant {
            invitation_id: Some(invitation_id.clone()),
            ..grant
        };
        self.pairing
            .invitations
            .lock()
            .await
            .grant(&invitation, Instant::now(), ttl, grant)?;
        let pairing_url = invitation.pairing_url();
        let (_, fragment) = pairing_url
            .split_once(FRAGMENT)
            .ok_or(LinkError::Invitation)?;
        let urls = addresses
            .iter()
            .map(|address| {
                let via = if address.kind == AddressKind::Connect {
                    "&via=connect"
                } else {
                    ""
                };
                Invitation::parse(&format!("{}{FRAGMENT}{fragment}{via}", address.url))
                    .map(|invitation| invitation.pairing_url())
            })
            .collect::<Result<_, _>>()?;
        Ok(NodeInvitation {
            urls,
            expires_at: now_ms() + duration_ms(ttl),
            invitation_id,
        })
    }

    pub(crate) fn set_addresses(&self, addresses: &[Url]) -> Result<(), LinkError> {
        let direct = addresses
            .iter()
            .map(|url| {
                let kind = match url.host() {
                    Some(Host::Ipv4(ip)) if is_tailscale(ip.into()) => AddressKind::Tailnet,
                    Some(Host::Ipv6(ip)) if is_tailscale(ip.into()) => AddressKind::Tailnet,
                    _ => AddressKind::Direct,
                };
                HubAddress::new(url.clone(), kind)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.addresses.send_if_modified(|current| {
            let mut next = direct;
            next.extend(
                current
                    .iter()
                    .filter(|address| address.kind == AddressKind::Connect)
                    .cloned(),
            );
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
        Ok(())
    }

    pub(crate) fn set_connect_address(&self, address: Option<Url>) -> Result<(), LinkError> {
        let connect = address
            .map(|url| HubAddress::new(url, AddressKind::Connect))
            .transpose()?;
        self.addresses.send_if_modified(|current| {
            let mut next: Vec<_> = current
                .iter()
                .filter(|address| address.kind != AddressKind::Connect)
                .cloned()
                .collect();
            next.extend(connect);
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
        Ok(())
    }

    /// Where connect publishes the direct endpoint's candidates, for the
    /// hub to tell remote nodes.
    pub(crate) fn direct_candidates(&self) -> &watch::Sender<Vec<DirectCandidate>> {
        &self.direct
    }

    /// What punches from the direct endpoint's socket, which connect keeps.
    pub(crate) fn punches(&self) -> &Arc<Punches> {
        &self.punches
    }

    /// The connect address linked nodes are told of, if any.
    #[cfg(test)]
    pub(crate) fn connect_address(&self) -> Option<String> {
        self.addresses
            .borrow()
            .iter()
            .find(|address| address.kind == AddressKind::Connect)
            .map(|address| address.url.clone())
    }

    pub(crate) async fn accept(&self, frames: Frames) -> Result<Session, LinkError> {
        self.acceptor.accept(frames).await
    }

    #[cfg(any(unix, test))]
    pub(crate) async fn accept_local(
        &self,
        frames: VerifiedLocalFrames,
    ) -> Result<Session, LinkError> {
        self.acceptor.accept_local(frames, true).await
    }

    /// Starts the hub's end of each later link on a clock that stands still,
    /// so no deadline such a link sets passes by itself.
    #[cfg(test)]
    pub(crate) fn hold_link_clocks(&self) {
        self.still_clocks.store(true, Ordering::Relaxed);
    }

    /// What the hub says of itself as a link opens.
    fn hello(&self) -> &Hello {
        #[cfg(test)]
        if let Some(said) = self.said.get() {
            return said;
        }
        &self.hello
    }

    /// Has the hub say `change` of itself on each later link.
    #[cfg(test)]
    pub(crate) fn say(&self, change: impl FnOnce(&mut Hello)) {
        let mut said = self.hello.clone();
        change(&mut said);
        self.said
            .set(said)
            .expect("a hub changes what it says once");
    }

    fn start_link(
        &self,
        session: Session,
        options: LinkOptions,
    ) -> caudra_link::Result<(Link, Driver)> {
        #[cfg(test)]
        if self.still_clocks.load(Ordering::Relaxed) {
            return caudra_link::testing::start_with_still_clock(session, options);
        }
        Link::start(session, options)
    }

    /// Serves the link `session` opened until it ends or the server stops.
    /// The sessions a remote node announced stay, offline, once it goes. `route` is how
    /// the link reaches the hub, and `seen` the address it arrives from when
    /// it runs over QUIC through the relay, which a punch toward the node
    /// aims at.
    pub(crate) async fn serve(
        self: Arc<Self>,
        session: Session,
        route: Route,
        seen: Option<SocketAddr>,
    ) {
        let peer = session.peer_identity().clone();
        let id = peer.node_id().to_string();
        let kind = if peer == *self.acceptor.identity() {
            NodeKind::Local
        } else {
            NodeKind::Remote
        };
        let epoch = self.epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let mut addresses = self.addresses.subscribe();
        let options = LinkOptions {
            addresses: advertised_addresses(&addresses.borrow_and_update(), kind),
            hello: self.hello().clone(),
            link_epoch: Counter(epoch),
            authorize: Arc::new(relay::admit_kind),
        };
        let (link, driver) = match self.start_link(session, options) {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(node = %id, %error, "a link did not start");
                return;
            }
        };
        let driven = tokio::spawn(driver);
        let link = HubLink::new(link, route);
        let instance = match link.link.ready().await {
            Ok(negotiated) => {
                let instance = negotiated.peer.instance.clone();
                let carries = if negotiated.selected.is_local_control() {
                    Carries::Control
                } else if mail_only(&negotiated.peer.policy) {
                    Carries::Mail
                } else {
                    Carries::Channels
                };
                if carries == Carries::Control && kind != NodeKind::Local {
                    tracing::warn!(node = %id, "refused a local-control link from another state");
                    link.close(CloseCode::PolicyDenied);
                } else if kind == NodeKind::Remote
                    && negotiated.peer.process_kind == ProcessKind::Tui
                {
                    tracing::warn!(node = %id, pid = negotiated.peer.pid, "{REMOTE_TUI_REFUSED}");
                    link.close(CloseCode::PolicyDenied);
                } else if self
                    .attach(&id, kind, epoch, &negotiated.peer, &link, carries)
                    .await
                {
                    if kind == NodeKind::Remote {
                        self.forget_stale_provider_accounts(&id).await;
                    }
                    let seen = seen.filter(|_| {
                        carries == Carries::Channels
                            && kind == NodeKind::Remote
                            && negotiated.peer.features.contains(PUNCH_FEATURE)
                    });
                    tokio::select! {
                        () = self.listen(&id, &instance, &link, seen) => {}
                        () = self.open_channels(&id, kind, &instance, &link, carries == Carries::Mail), if carries != Carries::Control => {}
                        () = async {
                            loop {
                                if addresses.changed().await.is_err() { return; }
                                let message = Message::Addresses { addresses: advertised_addresses(&addresses.borrow_and_update(), kind) };
                                if let Err(error) = link.link.control().send(message) {
                                    link.close(error.close_code());
                                    return;
                                }
                            }
                        }, if carries == Carries::Channels && negotiated.peer.features.contains(ADDRESSES_FEATURE) => {}
                        () = self.offer_direct(&link), if carries == Carries::Channels && kind == NodeKind::Remote && negotiated.peer.features.contains(DIRECT_FEATURE) => {}
                        () = self.tell_signed_in(&link), if carries == Carries::Channels => {}
                        () = self.tell_hub_provider_accounts(&id, &link), if carries == Carries::Channels && kind == NodeKind::Remote => {}
                    }
                }
                Some(instance)
            }
            Err(LinkError::Closed(CloseCode::VersionMismatch)) if kind == NodeKind::Remote => {
                self.note_incompatible(&id);
                None
            }
            Err(error) => {
                tracing::debug!(node = %id, %error, "a link ended before its hello");
                None
            }
        };
        let code = match driven.await {
            Ok(Ok(())) => CloseCode::Normal,
            Ok(Err(error)) => error.close_code(),
            Err(_) => CloseCode::LinkLost,
        };
        link.close(code.clone());
        if let Some(instance) = instance {
            self.detach(&id, &instance, epoch);
        }
        if kind == NodeKind::Remote {
            self.note_link_ended(&id).await;
        }
        tracing::info!(node = %id, ?code, "a node's link ended");
    }

    /// Tells the node at the other end of `link` where the server's direct
    /// endpoint takes connections, under the connect host a dial there names,
    /// each time that changes, and no candidates once they are withdrawn.
    /// Ends once the link refused a message.
    async fn offer_direct(&self, link: &HubLink) {
        let (mut addresses, mut direct) = (self.addresses.subscribe(), self.direct.subscribe());
        let mut told = (String::new(), Vec::new());
        loop {
            let offer = direct_offer(&addresses.borrow_and_update(), &direct.borrow_and_update())
                .unwrap_or_else(|| (told.0.clone(), Vec::new()));
            if offer != told {
                let (server_name, candidates) = offer.clone();
                let message = Message::DirectCandidates {
                    server_name,
                    candidates,
                };
                if let Err(error) = link.link.control().send(message) {
                    link.close(error.close_code());
                    return;
                }
                told = offer;
            }
            let changed = tokio::select! {
                changed = addresses.changed() => changed,
                changed = direct.changed() => changed,
            };
            if changed.is_err() {
                return;
            }
        }
    }

    /// Tells the node at the other end of `link` which devices are signed
    /// in, and again each time that changes, so what a device opened there
    /// ends once it is signed out. Ends once the link refused a message.
    async fn tell_signed_in(&self, link: &HubLink) {
        let devices = self.auth.devices();
        let mut changes = devices.changes();
        let mut told = None;
        loop {
            changes.borrow_and_update();
            let signed_in = devices.signed_in_ids(Timestamp::now());
            if told.as_ref() != Some(&signed_in) {
                let message = Message::SignedIn {
                    devices: signed_in.iter().cloned().collect(),
                };
                if let Err(error) = link.link.control().send(message) {
                    link.close(error.close_code());
                    return;
                }
                told = Some(signed_in);
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Tells the node at the other end of `link` which of the hub's
    /// provider accounts it may use, and again each time that changes, withdrawing
    /// first the lease of each provider account it lost and of each key the hub
    /// replaced. Reads the hub's provider accounts again every [`VAULT_REREAD_EVERY`]
    /// too, as another process may change them. Ends once the link refused
    /// a message.
    pub(crate) fn hub_provider_accounts(&self) -> &Arc<HubProviderAccountsStore> {
        &self.hub_provider_accounts
    }

    /// The id the hub's link key names it by.
    pub(crate) fn own_id(&self) -> NodeId {
        self.acceptor.identity().node_id()
    }

    /// The shell variables the hub lends, whose choices its own shell
    /// commands take.
    pub(crate) fn lent_env(&self) -> &Arc<LentEnvStore> {
        &self.lent_env
    }

    /// Tells each subscriber the library or its holders changed, and brings
    /// the hub's own hub-managed directory to what it holds now. Runs off
    /// the runtime's workers.
    pub(crate) fn library_changed(&self) {
        self.hub_library.announce();
        self.mirror_own_library();
    }

    /// Brings the hub's own hub-managed directory to the library entries
    /// the hub holds itself, unless another hub manages this machine, which
    /// it checks with the directory held, right before anything lands.
    fn mirror_own_library(&self) {
        let root = hub_managed_dir(self.store.persistent_path());
        let hub = self.own_id().to_string();
        let managers = match HubTrust::open(self.store.persistent_path()) {
            Ok(managers) => managers,
            Err(error) => {
                tracing::warn!(%error, "left the hub's own library as it was: which hub manages this machine did not read");
                return;
            }
        };
        let unmanaged = || match Enrollments::managing(&managers) {
            Ok(None) => Ok(()),
            Ok(Some((managing, _))) => {
                tracing::warn!(%managing, root = %root.display(), "left the hub-managed library alone: another hub manages this machine");
                Err(OTHER_HUB_MANAGES.to_owned())
            }
            Err(error) => Err(error.to_string()),
        };
        if unmanaged().is_err() {
            return;
        }
        let desired = match self
            .hub_provider_accounts
            .hub_library()
            .map_err(|error| error.to_string())
            .and_then(|ids| {
                let catalog = Catalog::stored_only(
                    self.hub_library.read().map_err(|error| error.to_string())?,
                );
                self.hub_library
                    .manifest(&hub, &catalog, &ids)
                    .map_err(|error| error.to_string())
            }) {
            Ok(desired) => desired,
            Err(error) => {
                tracing::warn!(%error, "left the hub's own library as it was: what it holds did not read");
                return;
            }
        };
        let mut read: Option<(String, Vec<EntryFile>)> = None;
        let applied = MirrorLock::take(&root)
            .map_err(MirrorError::from)
            .and_then(|lock| {
                mirror::apply(
                    &lock,
                    &root,
                    &desired,
                    |entry, file| {
                        if read.as_ref().is_none_or(|(id, _)| *id != entry.id) {
                            read = Some((entry.id.clone(), self.hub_library.entry_files(entry)?));
                        }
                        read.iter()
                            .flat_map(|(_, files)| files)
                            .find(|held| held.path == file.path)
                            .map(|held| held.bytes.clone())
                            .ok_or_else(|| ErrorKind::NotFound.into())
                    },
                    unmanaged,
                )
            });
        if let Err(error) = applied {
            tracing::warn!(%error, root = %root.display(), "the hub's own library did not take what it holds");
        }
    }

    async fn tell_hub_provider_accounts(self: &Arc<Self>, id: &str, link: &HubLink) {
        let mut changes = self.hub_provider_accounts.changes();
        let mut rereads = time::interval(VAULT_REREAD_EVERY);
        rereads.reset();
        rereads.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut told: Option<Lending> = None;
        loop {
            changes.borrow_and_update();
            let (links, node) = (Arc::clone(self), id.to_owned());
            let lending = match blocking(move || hub_provider_accounts::lent_to(&links, &node))
                .await
            {
                Ok(Ok(lending)) => Some(lending),
                Ok(Err(_)) | Err(_) => {
                    tracing::warn!(node = %id, "could not read which hub provider accounts a node may use");
                    self.mcp_alone(id, told.as_ref()).await
                }
            };
            if let Some(lending) = lending
                && told.as_ref() != Some(&lending)
            {
                let before = told.take().unwrap_or_default();
                if lending.providers.is_empty()
                    && lending.endpoints.is_empty()
                    && lending.mcp.is_empty()
                    && lending.variables.is_empty()
                {
                    self.hub_provider_accounts
                        .note_refused(id, Refusals::default());
                }
                for message in lending_changes(&before, &lending) {
                    if let Err(error) = link.link.control().send(message) {
                        link.close(error.close_code());
                        return;
                    }
                }
                told = Some(lending);
            }
            tokio::select! {
                changed = changes.changed() => if changed.is_err() {
                    return;
                },
                _ = rereads.tick() => {}
            }
        }
    }

    /// What node `id` was `told` it may use with the hub's MCP servers read
    /// again alone, for when the rest of what the hub lends cannot be read.
    async fn mcp_alone(self: &Arc<Self>, id: &str, told: Option<&Lending>) -> Option<Lending> {
        let told = told?;
        let tenure = told.tenure.clone()?;
        let (links, node) = (Arc::clone(self), id.to_owned());
        let mcp = blocking(move || hub_provider_accounts::lent_mcp_alone(&links, &node, &tenure))
            .await
            .ok()?
            .ok()?;
        Some(Lending {
            mcp,
            ..told.clone()
        })
    }

    /// Keeps what node `id` read of the quota of a hub provider account it may use,
    /// under `in_flight`, the place a bound let it in.
    fn note_quota_reading(
        self: &Arc<Self>,
        id: &str,
        in_flight: InFlight,
        provider: String,
        provider_account: String,
        observed_at_ms: u64,
        windows: Vec<QuotaWindowReading>,
    ) {
        let (links, node) = (Arc::clone(self), id.to_owned());
        tokio::spawn(blocking(move || {
            let _in_flight = in_flight;
            let Ok(provider_account) = ProviderAccountName::new(provider_account) else {
                return;
            };
            let allowed = hub_provider_accounts::managed_in(&links, &node)
                .ok()
                .flatten()
                .is_some_and(|tenure| {
                    links.hub_provider_accounts.allows(
                        &node,
                        &tenure,
                        &provider,
                        provider_account.as_str(),
                    )
                });
            if !allowed {
                return;
            }
            let reading = NodeReading {
                node: node.clone(),
                observed_at_ms,
                windows,
            };
            links.hub_provider_accounts.note_reading(
                &node,
                Assignment {
                    provider,
                    provider_account,
                    keyless: false,
                },
                reading,
            );
        }));
    }

    /// Offers the node at the other end of `link` punch round `round` and
    /// punches toward `seen` and the first of `local` from the direct
    /// endpoint's socket, counting each address a punch of the node's
    /// verifies from as punched. Refuses nothing aloud: a round that cannot
    /// run, while another runs, without the direct endpoint, or under a
    /// round number another link took, is never answered, which the node
    /// takes as a failed punch.
    fn punch_toward(
        &self,
        id: &str,
        link: &HubLink,
        seen: SocketAddr,
        round: Counter,
        local: Vec<SocketAddr>,
        punching: &mut Punching,
    ) -> caudra_link::Result<()> {
        while punching.tasks.try_join_next().is_some() {}
        if punching.rounds >= MAX_PUNCH_ROUNDS {
            tracing::debug!(node = %id, rounds = punching.rounds, "a node asked for more punch rounds than a link gets");
            return Ok(());
        }
        let direct = self.direct.borrow().clone();
        let candidates = offered_candidates(&direct);
        if candidates.is_empty() || !punching.tasks.is_empty() {
            tracing::debug!(node = %id, "no punch round for a node now");
            return Ok(());
        }
        let gathered = self.punches.round_gathers.take(&round.0, Instant::now());
        let targets = round_targets(&direct, seen, &gathered, local);
        let key = PunchKey::generate()?;
        let Some(punched) = self.punches.listen(round.0, &key, targets, id.to_owned()) else {
            tracing::debug!(node = %id, "no direct endpoint, or a punch round's number is taken");
            return Ok(());
        };
        punching.rounds += 1;
        link.link.control().send(Message::PunchOffer {
            round,
            key,
            seen: Some(seen),
            candidates,
            in_ms: Counter(PUNCH_IN.as_millis().try_into().unwrap_or(u64::MAX)),
        })?;
        punching.tasks.spawn(punched);
        Ok(())
    }

    /// [`Self::note_seen`] for a link that ended now, off the runtime's
    /// workers.
    async fn note_link_ended(self: &Arc<Self>, id: &str) {
        let (hub, id, at) = (Arc::clone(self), id.to_owned(), now_ms());
        let _ = blocking(move || hub.note_seen(&id, at)).await;
    }

    /// Saves that node `id` was linked until `at`. A link the stop ended is
    /// saved after the runtime stopped, so a slow disk never holds the stop.
    fn note_seen(&self, id: &str, at: u64) {
        if self.stop.is_cancelled() {
            self.seen_at_stop
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((id.to_owned(), at));
        } else {
            self.save_seen(id, at);
        }
    }

    /// Saves when each link the stop ended was last linked.
    pub(crate) fn note_seen_at_stop(&self) {
        let seen = mem::take(
            &mut *self
                .seen_at_stop
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for (id, at) in seen {
            self.save_seen(&id, at);
        }
    }

    fn save_seen(&self, id: &str, at: u64) {
        if let Err(error) = self.pairing.registry.seen(id, at) {
            tracing::warn!(node = %id, %error, "could not note when a node was last seen");
        }
    }

    /// `Some` while `id` names a node of this machine, which shares the hub's state directory, with
    /// at least one serving process, and the hub's own node serves `selection` for it, as
    /// [`Selection::served_by_hub`] says. It refuses an `instance` that names none of those
    /// processes.
    pub(crate) fn local(
        &self,
        id: &str,
        selection: &Selection,
    ) -> Option<Result<(), RoutingRefusal>> {
        let linked = self.linked();
        let node = linked
            .get(id)
            .filter(|node| node.kind == NodeKind::Local && node.serving().next().is_some())?;
        let only_tuis = node
            .serving()
            .all(|attached| attached.process_kind == ProcessKind::Tui);
        selection.served_by_hub(only_tuis).then(|| {
            selection
                .instance
                .as_deref()
                .map_or(Ok(()), |instance| node.serving_instance(instance).map(drop))
        })
    }

    /// The node by `id`, while one of its processes has a link open.
    pub(crate) async fn lookup(&self, id: &str, selection: &Selection) -> NodeLookup {
        if let Some(linked) = self
            .linked()
            .get(id)
            .filter(|linked| linked.serving().next().is_some())
        {
            let attached = match linked.select(selection) {
                Ok(attached) => attached,
                Err(refusal) => return NodeLookup::Refused(refusal),
            };
            let node: Arc<dyn Node> = Arc::new(attached.node(&self.auth, self.gate(linked)));
            let managed = linked.management == Management::Managing;
            return NodeLookup::Found(node, Scope::held(linked.scopes.clone(), managed));
        }
        let pairing = Arc::clone(&self.pairing);
        match blocking(move || pairing.registry.list()).await {
            Ok(Ok(nodes))
                if nodes
                    .iter()
                    .any(|node| node.id == id && node.revoked_at.is_none()) =>
            {
                NodeLookup::Offline
            }
            _ => NodeLookup::Unknown,
        }
    }

    /// Revokes node `id`: once that is saved, or denied in memory when it
    /// cannot be, every link of the node closes, and none opens again.
    /// False when no node has that id. It runs to its end even when its
    /// caller is dropped.
    pub(crate) async fn revoke(self: &Arc<Self>, id: &str) -> Result<bool, LinkError> {
        let (hub, id) = (Arc::clone(self), id.to_owned());
        blocking(move || hub.revoke_now(&id)).await?
    }

    fn revoke_now(&self, id: &str) -> Result<bool, LinkError> {
        let _turn = self.granting();
        let revoked = self.pairing.registry.revoke(id, now_ms());
        if !matches!(revoked, Ok(false)) {
            let mut linked = self.linked();
            if let Some(node) = linked.remove(id) {
                for attached in node.instances {
                    attached.link.close(CloseCode::Revoked);
                }
            }
            self.note_presence(id, None, true);
            drop(linked);
            if let Err(error) = self.take_back(id) {
                tracing::warn!(node = %id, %error, "could not take back all a revoked node was lent");
            }
        }
        revoked
    }

    /// Removes node `id`: once that is saved, every link of the node closes,
    /// and once the hub took back all it lent the node, it answers. The node
    /// is told it was removed until a new invitation pairs it again, which
    /// no invitation does while the hub has yet to take back its lends: a
    /// removal that fails to tries again on the next one and on the next
    /// start. A revoked node stays revoked. It runs to its end even when its
    /// caller is dropped.
    pub(crate) async fn remove(self: &Arc<Self>, id: &str) -> Result<Removal, LinkError> {
        let (hub, id) = (Arc::clone(self), id.to_owned());
        blocking(move || hub.remove_now(&id)).await?
    }

    /// A link that read the node's record before the removal was saved sees
    /// `grants` move under `linked`, and reads it again. A grant waits for
    /// the removal's turn to end, so none lands after the take back.
    fn remove_now(&self, id: &str) -> Result<Removal, LinkError> {
        #[cfg(test)]
        self.hub_provider_accounts.paused(Pause::Removing);
        let _turn = self.granting();
        let removal = self.pairing.registry.remove(id, now_ms())?;
        if removal == Removal::Removed {
            let mut linked = self.linked();
            self.grants.fetch_add(1, Ordering::Relaxed);
            if let Some(node) = linked.remove(id) {
                for attached in node.instances {
                    attached.link.close(CloseCode::Removed);
                }
            }
            self.note_removed(id);
            drop(linked);
            self.take_back(id)?;
            self.pairing.registry.taken_back(id)?;
            tracing::info!(node = %id, "removed a node");
        }
        Ok(removal)
    }

    /// Takes back what the hub lent each node it removed and has yet to,
    /// as a removal that failed to, or one a stop cut short, left it.
    fn take_back_removed(&self) {
        let pending = match self.pairing.registry.taking_back() {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, "could not read which removed nodes the hub has yet to take lends back from");
                return;
            }
        };
        let _turn = self.granting();
        for id in pending {
            match self
                .take_back(&id)
                .and_then(|()| self.pairing.registry.taken_back(&id))
            {
                Ok(()) => tracing::info!(node = %id, "took back what a removed node was lent"),
                Err(error) => {
                    tracing::warn!(node = %id, %error, "could not take back what a removed node was lent")
                }
            }
        }
    }

    /// Takes node `id`'s memory memberships, the folders it reported, and
    /// every hub provider account, custom provider, model endpoint, and MCP server
    /// it was given off it, which withdraws each lease, once the node was
    /// revoked or removed. Tries each, and fails when any did.
    fn take_back(&self, id: &str) -> Result<(), LinkError> {
        let memory = self.drop_memory_node(id);
        let projects = self.drop_projects_node(id);
        let provider_accounts = self.hub_provider_accounts.forget(id);
        self.changed.notify_one();
        memory.map_err(io::Error::other)?;
        projects.map_err(io::Error::other)?;
        provider_accounts.map_err(io::Error::other)?;
        Ok(())
    }

    /// Held while one change of a node's grants, or a revocation or removal
    /// that takes them back, checks the node and saves, and while an edit
    /// or removal of a provider the hub lends checks who holds it and saves.
    pub(crate) fn granting(&self) -> MutexGuard<'_, ()> {
        self.granting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Names node `id` `label` and grants it `scopes`, each when given, and
    /// answers it as listed, or `None` when no node has that id. Scopes
    /// granted hold for every request from then on, and a grant that takes
    /// any scope away, or adds `mail:control`, closes the node's links, and
    /// with them every channel and socket opened under the old scopes, so the
    /// node links again under the new ones. It runs to its end even when its
    /// caller is dropped.
    pub(crate) async fn change(
        self: &Arc<Self>,
        id: &str,
        label: Option<String>,
        scopes: Option<BTreeSet<Scope>>,
    ) -> Result<Option<NodeView>, LinkError> {
        let (hub, id) = (Arc::clone(self), id.to_owned());
        blocking(move || hub.change_now(&id, label.as_deref(), scopes.as_ref())).await?
    }

    fn change_now(
        &self,
        id: &str,
        label: Option<&str>,
        scopes: Option<&BTreeSet<Scope>>,
    ) -> Result<Option<NodeView>, LinkError> {
        let _turn = self.granting();
        let Some(record) = self.pairing.registry.change(id, label, scopes)? else {
            return Ok(None);
        };
        let mut linked = self.linked();
        self.grants.fetch_add(1, Ordering::Relaxed);
        if let Some(node) = linked.get_mut(id) {
            let narrowed = !node.scopes.is_subset(&record.scopes);
            let controlled = !node.scopes.contains(&Scope::MailControl)
                && record.scopes.contains(&Scope::MailControl);
            node.scopes.clone_from(&record.scopes);
            record.label().clone_into(&mut node.label);
            if narrowed || controlled {
                for attached in &node.instances {
                    attached.link.close(CloseCode::LinkLost);
                }
            }
            tracing::info!(node = %id, label = record.label(), scopes = ?record.scopes, narrowed, "changed a linked node");
        } else {
            tracing::info!(node = %id, label = record.label(), scopes = ?record.scopes, "changed a node");
        }
        let node = linked.get(id);
        Ok(Some(NodeView {
            spaces: self.spaces_on(node),
            ..paired_view(record, node)
        }))
    }

    /// Every node this hub paired, and each process of this machine linked
    /// now.
    pub(crate) async fn views(&self) -> Result<Vec<NodeView>, LinkError> {
        let pairing = Arc::clone(&self.pairing);
        let records = blocking(move || pairing.registry.list()).await??;
        let linked = self.linked();
        let mut views: Vec<NodeView> = linked
            .iter()
            .filter(|(_, node)| node.kind == NodeKind::Local && node.serving().next().is_some())
            .map(|(id, node)| local_view(id.clone(), node))
            .collect();
        views.extend(records.into_iter().map(|record| {
            let (node, incompatible) =
                (linked.get(&record.id), self.noted_incompatible(&record.id));
            NodeView {
                incompatible,
                spaces: self.spaces_on(node),
                ..paired_view(record, node)
            }
        }));
        Ok(views)
    }

    /// The best path of each remote node online now, across the processes
    /// it linked, read from memory alone.
    pub(crate) fn remote_paths(&self) -> Vec<RoutePath> {
        self.linked()
            .values()
            .filter(|node| node.kind == NodeKind::Remote)
            .filter_map(|node| {
                node.serving()
                    .map(|attached| attached.link.route.path)
                    .min()
            })
            .collect()
    }

    /// What each session a node announced does, offline once the remote
    /// process that holds it went. A process linked for local control only serves
    /// the server nothing, so its sessions are told as the server's own
    /// node's, held by a terminal.
    pub(crate) fn statuses(&self) -> Vec<SessionStatus> {
        self.linked()
            .iter()
            .flat_map(|(id, node)| {
                node.sessions.iter().map(|(&session, announced)| {
                    let status = SessionStatus {
                        saved: announced.saved,
                        space: announced.space,
                        ..SessionStatus::held(
                            session,
                            HeldBy {
                                node: id.clone(),
                                instance: announced.holder.instance.to_string(),
                                kind: announced.holder.kind.clone(),
                                pid: announced.pid,
                                tenure: announced.epoch.0,
                            },
                            announced.state,
                            announced.offline,
                        )
                    };
                    let status = match announced.activity.as_ref().filter(|_| !announced.offline) {
                        Some(activity) => SessionStatus {
                            request: activity.request.clone(),
                            stall: activity.stall.clone().map(listed_stall),
                            ..status.running(
                                activity.subagents.iter().map(pane_subagent).collect(),
                                activity.more,
                                activity.shells,
                                activity.running_shells.iter().map(pane_shell).collect(),
                                activity.todos.clone(),
                                activity.mode,
                            )
                        },
                        None => status,
                    };
                    if node.controls_only(&announced.holder.instance) {
                        status.in_local_terminal()
                    } else {
                        status
                    }
                })
            })
            .collect()
    }

    /// What the session `session` does on node `node`, the hub's own or a
    /// linked one's, while a live process holds it. Blocks.
    pub(crate) fn session_state(&self, node: &str, session: SessionId) -> Option<PaneState> {
        if node == self.own_id().to_string() {
            return self
                .own
                .get()?
                .sessions
                .sessions()
                .into_iter()
                .find(|shown| shown.id == session)?
                .activity
                .map(|activity| activity.state);
        }
        let linked = self.linked();
        let announced = linked.get(node)?.sessions.get(&session)?;
        (!announced.offline).then_some(announced.state).flatten()
    }

    /// Whether every process on node `node` that tells its sessions told
    /// them and none of them holds `session` any more. A mail-only link
    /// tells none.
    pub(crate) fn session_closed(&self, node: &str, session: SessionId) -> bool {
        self.linked().get(node).is_some_and(|node| {
            let mut listing = node
                .instances
                .iter()
                .filter(|instance| instance.carries != Carries::Mail)
                .peekable();
            !node.sessions.contains_key(&session)
                && listing.peek().is_some()
                && listing.all(|instance| instance.inventoried)
        })
    }

    /// The sessions announced by processes that share the server's state,
    /// so that they save them in the server's own store.
    pub(crate) fn sharing_state(&self) -> Vec<SessionId> {
        self.linked()
            .values()
            .filter(|node| node.kind == NodeKind::Local)
            .flat_map(|node| node.sessions.keys().copied())
            .collect()
    }

    pub(crate) fn presences(&self) -> BTreeMap<String, NodePresence> {
        let linked = self.linked();
        let mut presences = self.noted_presences().clone();
        for (id, presence) in &mut presences {
            presence.spaces = self.spaces_on(linked.get(id));
        }
        presences
    }

    /// Wakes as a node's sessions, links or lists change.
    pub(crate) async fn changed(&self) {
        self.changed.streams().await;
    }

    /// Wakes as links, their sessions, or their states change, for the
    /// push notifier, which then compares the states it saw.
    pub(crate) async fn alerted(&self) {
        self.changed.alerts().await;
    }

    /// Wakes as links, their sessions, or their states change, for the
    /// live notifier.
    pub(crate) async fn live_changed(&self) {
        self.changed.live().await;
    }

    /// Adds the process `hello` names to node `id`, in place of a link it
    /// had open before, and names a paired node as its hello does when it
    /// has no name yet. A paired node serves through one process, its
    /// `caudra node`, so a process whose link carries channels takes the
    /// place of the one before it there too. Its initial policy is
    /// registered with the process, and `carries` says what its link
    /// carries. What the hello says of the node counts only over a link that
    /// carries channels: a process that links for mail alone never says that
    /// the hub manages the node. False when the node was revoked meanwhile: a
    /// revoke that lands after [`Self::admit`] is seen under `linked`, the
    /// lock it closes links in. False too when a later link took its place
    /// while it was admitted.
    async fn attach(
        &self,
        id: &str,
        kind: NodeKind,
        epoch: u64,
        hello: &Hello,
        link: &HubLink,
        carries: Carries,
    ) -> bool {
        let (admitted, mut linked) = loop {
            let grants = self.grants.load(Ordering::Relaxed);
            let admitted = match kind {
                NodeKind::Local => Ok((LOCAL_LABEL.to_owned(), Scope::all(), Management::Managing)),
                NodeKind::Remote => self
                    .admit(id, (carries == Carries::Channels).then(|| hello.clone()))
                    .await
                    .map(|record| (record.label().to_owned(), record.scopes, record.management)),
            };
            let linked = self.linked();
            if self.grants.load(Ordering::Relaxed) == grants {
                break (admitted, linked);
            }
        };
        let admitted = admitted.and_then(|admitted| {
            if self.noted_revoked(id) {
                Err(CloseCode::Revoked)
            } else {
                Ok(admitted)
            }
        });
        let (label, scopes, management) = match admitted {
            Ok(admitted) => admitted,
            Err(code) => {
                link.close(code);
                return false;
            }
        };
        let single = kind == NodeKind::Remote && carries == Carries::Channels;
        let same_place = |attached: &Attached| {
            attached.instance == hello.instance || (single && attached.carries == Carries::Channels)
        };
        let later = |attached: &Attached| attached.epoch > epoch && same_place(attached);
        let replaced = linked
            .get(id)
            .is_some_and(|node| node.instances.iter().any(later));
        if replaced {
            link.close(CloseCode::Superseded);
            return false;
        }
        let node = linked.entry(id.to_owned()).or_insert_with(|| Linked {
            kind,
            label: String::new(),
            scopes: BTreeSet::new(),
            instances: Vec::new(),
            sessions: BTreeMap::new(),
            watched: Watched::default(),
            management,
            spaces: MachineSpaces::default(),
        });
        node.label = label;
        node.scopes = scopes;
        let knows_spaces = hello.features.contains(SPACES_FEATURE);
        if carries == Carries::Channels {
            node.management = management;
            node.spaces.relinked(knows_spaces);
        } else if node.serving().next().is_none() {
            node.spaces.introduced(knows_spaces);
        }
        node.spaces.settle(node.management);
        node.instances.retain(|attached| {
            let superseded = same_place(attached);
            if superseded {
                attached.link.close(CloseCode::Superseded);
            }
            !superseded
        });
        let attached = Attached {
            inventoried: false,
            instance: hello.instance.clone(),
            process_kind: hello.process_kind.clone(),
            pid: hello.pid,
            app_version: hello.app_version.clone(),
            linked_at: now_ms(),
            epoch,
            link: link.clone(),
            policy: hello.policy.clone().into(),
            revision: watch::channel(hello.policy.revision.0).0,
            carries,
            heard: None,
        };
        let lends = attached.lends();
        node.instances.push(attached);
        self.note_presence(id, Some(node), false);
        self.note_compatibility(id, false);
        drop(linked);
        if lends {
            self.lend_roots(epoch, &hello.policy.roots);
        }
        tracing::info!(node = %id, ?kind, process = ?hello.process_kind, "a node linked");
        self.changed.notify_one();
        if carries == Carries::Channels {
            self.offer_waiting_mail(id);
        }
        true
    }

    /// Offers the agents of node `id` the mail that waits for them again.
    fn offer_waiting_mail(&self, id: &str) {
        let Some(router) = self.mail_router() else {
            return;
        };
        let id = id.to_owned();
        tokio::spawn(async move {
            if let Ok(Some(waking)) = blocking(move || router.wake_node(&id)).await {
                waking.await;
            }
        });
    }

    /// [`Pairing::admit`], off the runtime's workers. Looks at the spaces
    /// first, so that a machine is held to them from its first link on.
    async fn admit(&self, id: &str, hello: Option<Hello>) -> Result<NodeRecord, CloseCode> {
        let (pairing, spaces) = (Arc::clone(&self.pairing), Arc::clone(&self.spaces));
        let id = id.to_owned();
        blocking(move || {
            spaces.look();
            pairing.admit(&id, hello.as_ref())
        })
        .await
        .unwrap_or(Err(CloseCode::Revoked))
    }

    /// Takes the link of `epoch` off node `id`. Unless a later link of the
    /// same process superseded it, marks the sessions its process held
    /// offline, or forgets them for a process of this machine, whose
    /// sessions the server sees held or free itself, and fetches the
    /// projects of the processes left.
    fn detach(self: &Arc<Self>, id: &str, instance: &Locator, epoch: u64) {
        let mut linked = self.linked();
        let Some(node) = linked.get_mut(id) else {
            return;
        };
        node.instances.retain(|attached| attached.epoch != epoch);
        let online = !node.instances.is_empty();
        let left = !node
            .instances
            .iter()
            .any(|attached| attached.instance == *instance);
        if left {
            let held_by_it = |announced: &Announced| announced.holder.instance == *instance;
            match node.kind {
                NodeKind::Local => node.sessions.retain(|_, announced| !held_by_it(announced)),
                NodeKind::Remote => {
                    for announced in node.sessions.values_mut() {
                        announced.offline |= held_by_it(announced);
                    }
                }
            }
            self.forget_moves(id, instance);
        }
        let fetch = if online && left {
            node.watched.process_left();
            node.watched.start(self)
        } else {
            None
        };
        if node.kind == NodeKind::Local && !online {
            linked.remove(id);
        }
        self.note_presence(id, linked.get(id), false);
        drop(linked);
        if let Some(projects) = self.own_projects.get() {
            projects.withdraw_roots(epoch);
        }
        self.fetch(id, fetch);
        self.changed.notify_one();
    }

    /// Hears what node `id`'s process `instance` announces until its link
    /// ends or the server stops, and punches toward the node at `seen` and
    /// the addresses it names when it asks, one round at a time.
    async fn listen(
        self: &Arc<Self>,
        id: &str,
        instance: &Locator,
        link: &HubLink,
        seen: Option<SocketAddr>,
    ) {
        let mut control = link.link.control();
        let mut inventory = Inventory::default();
        let mut punching = Punching::default();
        let link_work = LinkWork::default();
        loop {
            let message = tokio::select! {
                message = control.recv() => message,
                () = self.stop.cancelled() => {
                    link.close(CloseCode::Normal);
                    return;
                }
            };
            let heard = match message {
                Ok(message @ Message::Inventory { .. }) => {
                    inventory.push(&message).map(|complete| {
                        if let Some((_, sessions)) = complete {
                            self.announce(id, instance, sessions);
                        }
                    })
                }
                Ok(Message::Status {
                    session,
                    state,
                    activity,
                    ..
                }) => {
                    self.tell(id, instance, &session, |announced| {
                        announced.state = parse_state(&state);
                        announced.activity = activity.map(|mut activity| {
                            activity.todos = activity.todos.map(TodoSummary::bounded);
                            activity
                        });
                    });
                    Ok(())
                }
                Ok(Message::Saved { session }) => {
                    self.tell(id, instance, &session, |announced| announced.saved = true);
                    Ok(())
                }
                Ok(Message::Changed {
                    revision,
                    projects,
                    sessions,
                    terminals,
                    browsers,
                    browser_projects,
                    computers,
                }) => {
                    let heard = Heard {
                        revision,
                        projects,
                        sessions,
                        terminals,
                        browsers,
                        computers,
                    };
                    self.hear_changed(id, instance, heard, browser_projects);
                    Ok(())
                }
                Ok(Message::Policy(policy)) => {
                    let revision = policy.revision;
                    self.note_policy(id, instance, policy.into());
                    control.send(Message::PolicyAck { revision })
                }
                Ok(Message::Unlink { .. }) => {
                    link.close(CloseCode::LinkDisabled);
                    return;
                }
                Ok(Message::Management { management, tenure }) => {
                    self.note_management(id, management, tenure).await;
                    Ok(())
                }
                Ok(Message::LeaseRequest {
                    request,
                    resource,
                    provider,
                    name: provider_account,
                    rejected,
                    definition,
                }) => {
                    let Some(in_flight) = self.lease_work.lease(&link_work) else {
                        tracing::debug!(node = %id, "refused a lease request over the bound");
                        let outcome = LeaseOutcome::Refused {
                            code: hub_provider_accounts::LEASE_BUSY.to_owned(),
                        };
                        if let Err(error) = control.send(Message::Lease { request, outcome }) {
                            link.close(error.close_code());
                            return;
                        }
                        continue;
                    };
                    let (links, node, control) =
                        (Arc::clone(self), id.to_owned(), link.link.control());
                    tokio::spawn(async move {
                        let _in_flight = in_flight;
                        let outcome = blocking(move || match resource {
                            LeaseResource::McpServer => hub_mcp::lend(
                                &links,
                                &node,
                                &provider_account,
                                rejected.as_ref(),
                                definition.as_deref(),
                            ),
                            LeaseResource::ShellVariable => hub_env::lend(
                                &links,
                                &node,
                                &provider_account,
                                definition.as_deref(),
                            ),
                            LeaseResource::ProviderAccount => hub_provider_accounts::lend(
                                &links,
                                &node,
                                &provider,
                                &provider_account,
                                rejected.as_ref(),
                                definition.as_deref(),
                            ),
                        })
                        .await
                        .unwrap_or_else(|_| LeaseOutcome::Refused {
                            code: hub_provider_accounts::LEASE_FAILED.to_owned(),
                        });
                        if let Err(error) = control.send(Message::Lease { request, outcome }) {
                            tracing::debug!(%error, "could not answer a lease request");
                        }
                    });
                    Ok(())
                }
                Ok(Message::HubProvidersRefused {
                    refused,
                    endpoints,
                    mcp,
                    variables,
                }) => {
                    self.hub_provider_accounts.note_refused(
                        id,
                        Refusals {
                            providers: refused,
                            endpoints,
                            mcp,
                            variables,
                        },
                    );
                    Ok(())
                }
                Ok(Message::QuotaReading {
                    provider,
                    provider_account,
                    observed_at_ms,
                    windows,
                }) => {
                    match self.lease_work.reading(&link_work) {
                        Some(in_flight) => self.note_quota_reading(
                            id,
                            in_flight,
                            provider,
                            provider_account,
                            observed_at_ms,
                            windows,
                        ),
                        None => {
                            tracing::debug!(node = %id, "dropped a quota reading over the bound")
                        }
                    }
                    Ok(())
                }
                Ok(Message::PunchRequest { round, local }) => match seen {
                    Some(seen) => self.punch_toward(id, link, seen, round, local, &mut punching),
                    None => {
                        tracing::debug!(node = %id, "ignored a punch request off relayed QUIC");
                        Ok(())
                    }
                },
                Ok(message @ Message::Result { .. }) => message.move_outcome().map(|outcome| {
                    if let Some(outcome) = outcome
                        && let Message::Result { op_id, .. } = message
                    {
                        self.moved(id, instance, op_id, outcome);
                    }
                }),
                Ok(message) => {
                    tracing::debug!(node = %id, ?message, "ignored a control message");
                    Ok(())
                }
                Err(error) => {
                    tracing::debug!(node = %id, %error, "a node's control channel ended");
                    return;
                }
            };
            if let Err(error) = heard {
                tracing::warn!(node = %id, %error, "closed a link that broke its protocol");
                link.close(error.close_code());
                return;
            }
        }
    }

    /// Replaces what `instance` of node `id` announced with `sessions`, and
    /// forgets what processes of the node that are gone announced. What it
    /// told a session does stays only while its tenure of it does. The
    /// node's projects, which embed its sessions, are fetched again when
    /// what the session lists show of them changed.
    fn announce(self: &Arc<Self>, id: &str, instance: &Locator, sessions: Vec<InventorySession>) {
        let mut linked = self.linked();
        let Some(node) = linked.get_mut(id) else {
            return;
        };
        let Some(attached) = node
            .instances
            .iter_mut()
            .find(|attached| attached.instance == *instance)
            .filter(|attached| attached.carries != Carries::Mail)
        else {
            return;
        };
        attached.inventoried = true;
        let pid = attached.pid;
        let listed_before = listed(&node.sessions);
        let mut kept = BTreeMap::new();
        let instances = &node.instances;
        node.sessions.retain(|session, announced| {
            let theirs = announced.holder.instance == *instance;
            if theirs {
                kept.insert(
                    *session,
                    (
                        announced.epoch,
                        announced.state,
                        announced.activity.take(),
                        announced.saved,
                    ),
                );
            }
            let gone = !instances
                .iter()
                .any(|attached| attached.instance == announced.holder.instance);
            !theirs && !gone
        });
        for announced in sessions {
            if announced.holder.instance != *instance {
                continue;
            }
            let Ok(session) = announced.session.parse::<SessionId>() else {
                continue;
            };
            let (state, activity, saved) = match kept.remove(&session) {
                Some((tenure, state, activity, saved)) if tenure == announced.epoch => {
                    (state, activity, saved)
                }
                Some((.., saved)) => (None, None, saved),
                None => (None, None, false),
            };
            node.sessions.insert(
                session,
                Announced {
                    name: announced_name(announced.title, announced.prompt),
                    holder: announced.holder,
                    pid,
                    state,
                    activity,
                    offline: false,
                    saved,
                    epoch: announced.epoch,
                    space: announced
                        .space
                        .map(|space| space.and_then(|space| space.parse().ok())),
                },
            );
        }
        let fetch = if listed(&node.sessions) != listed_before {
            node.watched.sessions_moved();
            node.watched.start(self)
        } else {
            None
        };
        drop(linked);
        self.fetch(id, fetch);
        self.changed.notify_one();
    }

    /// Notes what `instance` of node `id` told of a session it announced.
    fn tell(&self, id: &str, instance: &Locator, session: &str, told: impl FnOnce(&mut Announced)) {
        let Ok(session) = session.parse::<SessionId>() else {
            return;
        };
        if let Some(announced) = self
            .linked()
            .get_mut(id)
            .and_then(|node| node.sessions.get_mut(&session))
            .filter(|session| session.holder.instance == *instance)
        {
            told(announced);
        }
        self.changed.notify_one();
    }

    /// Notes how node `id` stands, as `node` holds it while the hub keeps
    /// one, for the streams to tell. Called with `linked` held, so a newer
    /// presence never lands before an older one. Keeps the node
    /// incompatible until it is revoked or a process of it links.
    fn note_presence(&self, id: &str, node: Option<&Linked>, revoked: bool) {
        let mut presences = self.noted_presences();
        let incompatible = !revoked
            && presences
                .get(id)
                .is_some_and(|presence| presence.incompatible);
        let presence = NodePresence {
            node: id.to_owned(),
            online: node.is_some_and(|node| node.serving().next().is_some()),
            revoked,
            removed: false,
            instances: instance_views(node),
            management: node.map(|node| node.management),
            incompatible,
            spaces: None,
        };
        presences.insert(presence.node.clone(), presence);
    }

    /// Notes that node `id` was removed, for the streams to tell. Called
    /// with `linked` held, as [`Self::note_presence`] is.
    fn note_removed(&self, id: &str) {
        let presence = NodePresence {
            node: id.to_owned(),
            online: false,
            revoked: false,
            removed: true,
            instances: Vec::new(),
            management: None,
            incompatible: false,
            spaces: None,
        };
        self.noted_presences()
            .insert(presence.node.clone(), presence);
    }

    /// Notes whether a process of remote node `id` last tried to link
    /// speaking another link wire version than this hub.
    fn note_compatibility(&self, id: &str, incompatible: bool) {
        if let Some(presence) = self.noted_presences().get_mut(id) {
            presence.incompatible = incompatible;
        }
    }

    /// Notes that a process of remote node `id` tried to link speaking
    /// another link wire version, for the streams to tell.
    fn note_incompatible(&self, id: &str) {
        if self.noted_revoked(id) {
            return;
        }
        let linked = self.linked();
        self.note_presence(id, linked.get(id), false);
        self.note_compatibility(id, true);
        drop(linked);
        tracing::warn!(node = %id, "a node speaks another link wire version than this hub");
        self.changed.notify_one();
    }

    /// Whether a process of node `id` last tried to link speaking another
    /// link wire version.
    fn noted_incompatible(&self, id: &str) -> bool {
        self.noted_presences()
            .get(id)
            .is_some_and(|presence| presence.incompatible)
    }

    /// Whether this hub revoked node `id` since it started. Revoking notes
    /// it with `linked` held, and nothing notes the node again after.
    fn noted_revoked(&self, id: &str) -> bool {
        self.noted_presences()
            .get(id)
            .is_some_and(|presence| presence.revoked)
    }

    /// Notes that remote node `id` lets this hub manage it, in `tenure`, or
    /// no longer does, once that is saved, so the node's listing never
    /// changes back. The streams tell it. A save that fails changes nothing
    /// here either.
    async fn note_management(
        self: &Arc<Self>,
        id: &str,
        management: Management,
        tenure: Option<Locator>,
    ) {
        let remote = self
            .linked()
            .get(id)
            .is_some_and(|node| node.kind == NodeKind::Remote);
        if !remote {
            return;
        }
        let pairing = Arc::clone(&self.pairing);
        let saving = id.to_owned();
        let saved = blocking(move || {
            pairing
                .registry
                .told(&saving, None, management, tenure.as_ref())
        })
        .await;
        if let Err(error) = saved.and_then(|saved| saved) {
            tracing::warn!(node = %id, %error, "could not save whether a node lets this hub manage it");
            return;
        }
        self.forget_stale_provider_accounts(id).await;
        let mut linked = self.linked();
        let Some(node) = linked.get_mut(id) else {
            return;
        };
        node.management = management;
        node.spaces.settle(management);
        self.note_presence(id, Some(node), false);
        if management != Management::Managing {
            self.close_projects(id);
        }
        drop(linked);
        tracing::info!(node = %id, ?management, "a node changed whether this hub manages it");
        self.changed.notify_one();
        self.hub_library.announce();
        #[cfg(caudra_computers)]
        self.firewall_changed();
    }

    /// Takes every hub provider account off node `id` unless it was given them in
    /// the tenure in which it lets this hub manage it now, as its record
    /// says, which withdraws each lease over its links. A node that hands
    /// management back, or away and back, starts with none.
    async fn forget_stale_provider_accounts(self: &Arc<Self>, id: &str) {
        let (links, node) = (Arc::clone(self), id.to_owned());
        let forgotten = blocking(move || {
            let tenure = hub_provider_accounts::managed_in(&links, &node)
                .map_err(|error| error.to_string())?;
            links
                .hub_provider_accounts
                .forget_unless(&node, tenure.as_ref())
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|forgotten| forgotten);
        if let Err(error) = forgotten {
            tracing::warn!(node = %id, %error, "could not take hub provider accounts off a node outside their tenure");
        }
    }

    fn note_policy(&self, id: &str, instance: &Locator, policy: PolicyView) {
        let mut linked = self.linked();
        let Some(node) = linked.get_mut(id) else {
            return;
        };
        let Some(attached) = node
            .instances
            .iter_mut()
            .find(|attached| attached.instance == *instance)
        else {
            return;
        };
        if policy.revision <= attached.policy.revision {
            return;
        }
        let lent = attached
            .lends()
            .then(|| (attached.epoch, policy.roots.clone()));
        attached.revision.send_replace(policy.revision);
        attached.policy = policy;
        self.note_presence(id, Some(node), false);
        drop(linked);
        if let Some((lender, roots)) = lent {
            self.lend_roots(lender, &roots);
        }
        self.changed.notify_one();
    }

    /// Has the server's own projects list the folders among `roots` that
    /// exist, in place of what the link of `lender` lent before.
    fn lend_roots(&self, lender: u64, roots: &[String]) {
        if let Some(projects) = self.own_projects.get() {
            projects.lend_roots(lender, canonical_roots(roots));
        }
    }

    /// Lists the folders the TUIs of this machine lend while they link
    /// among `projects`, the server's own.
    pub(crate) fn lend_local_roots_to(&self, projects: Arc<Projects>) {
        if self.own_projects.set(projects).is_err() {
            tracing::warn!("the server's own projects were handed to its link hub twice");
        }
    }

    fn linked(&self) -> MutexGuard<'_, HashMap<String, Linked>> {
        self.linked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether node `id` is linked and lets this hub manage it.
    fn manages(&self, id: &str) -> bool {
        self.linked()
            .get(id)
            .is_some_and(|node| node.management == Management::Managing)
    }

    fn noted_presences(&self) -> MutexGuard<'_, BTreeMap<String, NodePresence>> {
        self.presences
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn advertised_addresses(addresses: &[HubAddress], kind: NodeKind) -> Vec<HubAddress> {
    addresses
        .iter()
        .filter(|address| {
            kind == NodeKind::Local
                || Url::parse(&address.url).is_ok_and(|url| match url.host() {
                    Some(Host::Ipv4(ip)) => !ip.is_loopback(),
                    Some(Host::Ipv6(ip)) => {
                        !ip.is_loopback() && !ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
                    }
                    Some(Host::Domain(host)) => !host.eq_ignore_ascii_case("localhost"),
                    None => false,
                })
        })
        .cloned()
        .collect()
}

/// The connect host among `addresses` and the first of `candidates` a node
/// may dial, `None` while there is no host or no such candidate.
fn direct_offer(
    addresses: &[HubAddress],
    candidates: &[DirectCandidate],
) -> Option<(String, Vec<OfferedCandidate>)> {
    let server_name = addresses
        .iter()
        .find(|address| address.kind == AddressKind::Connect)
        .and_then(|address| Url::parse(&address.url).ok())?
        .host_str()?
        .to_owned();
    let told = told_candidates(candidates);
    (!told.is_empty()).then_some((server_name, told))
}

/// A paired node as listed, and as it is linked now if it is.
fn paired_view(record: NodeRecord, linked: Option<&Linked>) -> NodeView {
    let label = record.label().to_owned();
    NodeView {
        created_at: Some(record.created_at),
        last_seen: Some(record.last_seen),
        revoked_at: record.revoked_at,
        scopes: record.scopes,
        invitation_id: record.invitation_id,
        ..linked_view(
            record.id,
            label,
            NodeKind::Remote,
            linked,
            record.management,
        )
    }
}

/// A process of this machine linked now, which pairs with nothing.
fn local_view(id: String, linked: &Linked) -> NodeView {
    NodeView {
        scopes: Scope::all(),
        ..linked_view(
            id,
            LOCAL_LABEL.to_owned(),
            NodeKind::Local,
            Some(linked),
            Management::Managing,
        )
    }
}

/// A node as listed, linked now when `linked` holds it, which lets this hub
/// manage it as `saved` says, or as `linked` does while it holds the node.
fn linked_view(
    id: String,
    label: String,
    kind: NodeKind,
    linked: Option<&Linked>,
    saved: Management,
) -> NodeView {
    let instances = instance_views(linked);
    let management = linked.map_or(saved, |node| node.management);
    let sessions = linked.map_or_else(SessionCounts::default, |node| SessionCounts {
        total: node.sessions.len(),
        offline: node
            .sessions
            .values()
            .filter(|session| session.offline)
            .count(),
    });
    NodeView {
        id,
        label,
        kind,
        online: !instances.is_empty(),
        instances,
        sessions,
        scopes: BTreeSet::new(),
        created_at: None,
        last_seen: None,
        revoked_at: None,
        managed: management == Management::Managing,
        no_manage: management == Management::OptedOut,
        incompatible: false,
        invitation_id: None,
        spaces: None,
    }
}

fn instance_views(linked: Option<&Linked>) -> Vec<InstanceView> {
    linked.map_or_else(Vec::new, |node| {
        node.serving()
            .map(|attached| InstanceView {
                instance: attached.instance.to_string(),
                process_kind: attached.process_kind.clone(),
                pid: attached.pid,
                app_version: attached.app_version.clone(),
                linked_at: attached.linked_at,
                policy: attached.policy.clone(),
                route: Some(attached.link.route.clone()),
            })
            .collect()
    })
}

pub(crate) fn hello(identity: &PublicIdentity, instance: Locator, kind: ProcessKind) -> Hello {
    Hello {
        node_key: identity.ed25519_public.clone(),
        noise_key: identity.x25519_public.clone(),
        instance,
        process_kind: kind,
        pid: process::id(),
        app_version: VERSION.to_owned(),
        link_versions: BTreeSet::from([WIRE_VERSION]),
        native_version: Some(NATIVE_PROTOCOL_VERSION),
        features: BTreeSet::from([
            ChannelKind::Native.as_str().to_owned(),
            ADDRESSES_FEATURE.to_owned(),
            DIRECT_FEATURE.to_owned(),
            PUNCH_FEATURE.to_owned(),
            MEMORY_FEATURE.to_owned(),
            LIBRARY_FEATURE.to_owned(),
            PROJECTS_FEATURE.to_owned(),
            SPACES_FEATURE.to_owned(),
            #[cfg(caudra_computers)]
            FIREWALL_FEATURE.to_owned(),
            MAIL_ACTOR_FEATURE.to_owned(),
            ChannelKind::ComputerRevocations.as_str().to_owned(),
            #[cfg(caudra_computers)]
            ChannelKind::ComputerTunnel.as_str().to_owned(),
            #[cfg(caudra_computers)]
            ChannelKind::ComputerEnrollment.as_str().to_owned(),
            #[cfg(caudra_computers)]
            ChannelKind::ComputerWork.as_str().to_owned(),
        ]),
        required_features: BTreeSet::new(),
        computer: None,
        computer_protocol: None,
        policy: Policy::default(),
        label: None,
        management: Management::Operational,
        tenure: None,
    }
}

fn pane_subagent(subagent: &StatusSubagent) -> PaneSubagent {
    PaneSubagent {
        id: subagent.id.clone(),
        name: subagent.name.clone(),
        started_at_ms: subagent.started_at_ms.0,
        background: subagent.background,
    }
}

fn pane_shell(shell: &StatusShell) -> PaneShell {
    PaneShell {
        call_id: shell.call_id.clone(),
        subagent: shell.subagent.clone(),
        task: shell.task.clone(),
        started_at_ms: shell.started_at_ms.map_or(0, |started| started.0),
    }
}

fn parse_state(name: &str) -> Option<PaneState> {
    Some(match name {
        IDLE => PaneState::Idle,
        WORKING => PaneState::Working,
        BLOCKED => PaneState::Blocked(None),
        BLOCKED_ON_PERMISSION => PaneState::Blocked(Some(BlockKind::Permission)),
        BLOCKED_ON_QUESTION => PaneState::Blocked(Some(BlockKind::Question)),
        BLOCKED_ON_AUTH => PaneState::Blocked(Some(BlockKind::Auth)),
        BLOCKED_ON_PLAN => PaneState::Blocked(Some(BlockKind::Plan)),
        BLOCKED_ON_SECRET => PaneState::Blocked(Some(BlockKind::Secret)),
        BLOCKED_ON_PROVIDER => PaneState::Blocked(Some(BlockKind::Provider)),
        DONE => PaneState::Done,
        ERROR => PaneState::Error,
        _ => return None,
    })
}

pub(crate) fn now_ms() -> u64 {
    u64::try_from(Timestamp::now().as_millisecond()).unwrap_or_default()
}

pub(crate) fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// What a node hears as what the hub lends it moves from `before` to
/// `after`: first the withdrawal of each lease of a provider account or endpoint
/// key it lost or whose key the hub replaced, then the new list when it
/// changed. A provider account renamed with its key kept, one of a renamed
/// provider, or a renamed endpoint with its key kept, stays lent, as the
/// node takes its lease over to the new name.
fn lending_changes(before: &Lending, after: &Lending) -> Vec<Message> {
    let key_of = |held: &HubProviderAccount| (held.provider.clone(), held.provider_account.clone());
    let renamed = HubProviderAccount::renames(&before.provider_accounts, &after.provider_accounts);
    let (origins_before, origins_after) = (
        HubProvider::origins(&before.providers),
        HubProvider::origins(&after.providers),
    );
    let providers_renamed = origin_renames(&origins_before, &origins_after);
    let moved = |held: &HubProviderAccount| {
        if let Some((_, to)) = renamed.iter().find(|(from, _)| *from == held) {
            return Some(*to);
        }
        let (_, provider) = providers_renamed
            .iter()
            .find(|(from, _)| *from == held.provider)?;
        after.provider_accounts.iter().find(|to| {
            to.provider == *provider
                && to.provider_account == held.provider_account
                && to.kind == held.kind
        })
    };
    let provider_accounts = before.provider_accounts.iter().filter_map(|held| {
        let key = key_of(held);
        let kept = match moved(held) {
            Some(to) => after.keys.get(&key_of(to)) == before.keys.get(&key),
            None => {
                after.provider_accounts.contains(held)
                    && after.keys.get(&key) == before.keys.get(&key)
            }
        };
        (!kept).then_some(key)
    });
    let endpoints_renamed = HubEndpoint::renames(&before.endpoints, &after.endpoints);
    let endpoints = before.endpoints.iter().filter_map(|held| {
        let key_of = |name: &str| (held.class.as_str().to_owned(), name.to_owned());
        let key = key_of(&held.name);
        let now = endpoints_renamed
            .iter()
            .find(|(class, from, _)| *class == held.class && *from == held.name)
            .map_or(held.name.as_str(), |(_, _, to)| to);
        let kept = after
            .endpoints
            .iter()
            .any(|lent| lent.class == held.class && lent.name == now && held.renamed_as(lent))
            && after.keys.get(&key_of(now)) == before.keys.get(&key);
        (held.keyed && !kept).then_some(key)
    });
    provider_accounts
        .chain(endpoints)
        .map(|(provider, provider_account)| Message::LeaseRevoked {
            resource: LeaseResource::ProviderAccount,
            provider,
            name: provider_account,
        })
        .chain(
            (before.provider_accounts != after.provider_accounts
                || before.tenure != after.tenure
                || before.providers != after.providers
                || before.endpoints != after.endpoints
                || before.mcp != after.mcp
                || before.variables != after.variables)
                .then(|| after.told()),
        )
        .collect()
}
