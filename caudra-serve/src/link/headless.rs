//! `caudra node`, a process with no server of its own that serves its
//! sessions, files, terminals and browser to the hubs it links to, and the
//! `caudra link` commands that pair this machine with a hub, forget one, and
//! replace its key.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(unix))]
use std::env;
use std::io;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use caudra_agent::mcp::McpCommand;
use caudra_agent::peers::PeerHost;
use caudra_agent::session::persist::SessionWriter;
#[cfg(all(test, unix))]
use caudra_agent::tools::native::browser::BrowserReach;
use caudra_config::link_limits::LimitsError;
use caudra_config::{ComputersConfig, LinkService};
use caudra_link::control::{Hello, Holder, NodeLabel, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::{
    HubPin, HubTrust, Invitation, LinkError, Management, NodeIdentity, PublicIdentity, TrustState,
};
use caudra_providers::provider_accounts::hub::{HubLeases, install_hub_leases};
use caudra_storage::StateDir;
use caudra_storage::backups::back_up_link;
use caudra_storage::id::{Node as NodeKind, canonical_id};
use caudra_storage::private_file::PrivateFileError;
use caudra_storage::sessions::PermissionMode;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use jiff::Timestamp;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::task;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::channels::{HostedSessions, Relayed, Served};
use super::command::timestamp;
use super::controls::{DialTasks, LinkActivity, LinkedControl};
use super::dial::{self, Dialer, Hub, HubEnd, LinkStore};
#[cfg(caudra_computers)]
use super::firewall_sync::settle_firewalls_always;
#[cfg(unix)]
use super::lending_relay::LendingRelay;
use super::lent_env::install_node_side;
use super::limits::{LimitDefaults, NodeLimits};
use super::mail::NodeMail;
use super::memory::NodeMemory;
use super::moves::{Moves, Releases};
use super::node_controls::{NodeControls, follow_hubs, hub_rows};
use super::policy::LiveNodePolicy;
use super::registry::{NODES_FILE_NAME, NodeRecord, NodeRegistry};
#[cfg(unix)]
use super::tui_links::TuiLinks;
use super::{hello, now_ms};
use crate::acp_socket::{SOCKET_LIMITS, Sockets};
use crate::auth::{Auth, Secret};
use crate::browser::{self, Browsers};
#[cfg(caudra_computers)]
use crate::computer_reach;
#[cfg(caudra_computers)]
use crate::computers::ComputerService;
use crate::console::{self, Look, NodeScreen};
use crate::devices::Devices;
use crate::instance::SERVE_DIRECTORY;
#[cfg(unix)]
use crate::instance::{SOCKET_DIRECTORY, SOCKET_FILE};
use crate::manage::library;
use crate::manage::mcp::McpSignIns;
use crate::manage::provider_accounts::{self, ProviderAccountPools};
use crate::node::{ChangeCounts, FRAMES_PREFIX, LocalNode, Node, NodeState};
use crate::node_instance::NodeClaim;
use crate::projects::Changing;
use crate::restart::Restarts;
use crate::roots::Roots;
use crate::take_over::TakeOvers;
use crate::terminal::Terminals;
use crate::{
    AcpConnector, Projects, ServeError, StatusFeed, StopCause, StopSignals,
    finish_worktree_changes, hear_stop_requests, print_line, sessions_stopped, stop_runtime,
    stop_sessions,
};

/// The line a started node prints before the hubs it links to. Scripts
/// wait for it.
pub const NODE_READY_LINE: &str = "Caudra node ready";
pub const NO_PAIRED_HUB_LINE: &str = "No hub is paired with this machine. On the hub, run caudra serve pair --node, then run the caudra link command it prints here.";
const THREAD_NAME: &str = "caudra-node";
const WORKER_THREADS: usize = 2;
const REVOKED_LINE: &str = "revoked this machine, so caudra node no longer dials it";
const REMOVED_LINE: &str = "removed this machine, so caudra node no longer dials it. A new invitation from it pairs it again";
const FORGOTTEN_LINE: &str = "was removed with caudra link remove, so its link closed";
const PAIRED: &str = "paired";
const PENDING: &str = "pending";
const REVOKED: &str = "revoked";
const REMOVED: &str = "removed";
const HUBS_FILE_NAME: &str = "hubs.json";
const NEW_KEY_LINE: &str = "Made a new link key for this machine.";
const KEY_RESET_LINE: &str = "This makes a new link key for this machine and deletes the old one.";
const NO_HUBS_TO_FORGET_LINE: &str = "No hub is paired with this machine.";
const FORGETS_LINE: &str =
    "This machine forgets these hubs. To link to one again, pair with a new invitation from it:";
const OLD_KEY_LINE: &str = "These hubs still trust the old key. If it may be compromised, revoke this machine on each one.";
const NEEDS_INVITATION: &str = "needs a new invitation";
const BACKUP_LINE: &str = "The list of hubs it forgot is saved at";
const SERVER_SHARES_KEY: &str = "This machine's server uses the same key, so";
const EXPIRED: &str = "expired";
const MANAGING: &str = "manages this machine";
const OPERATIONAL: &str = "does not manage this machine";
const NO_MANAGE: &str = "may not manage this machine (--no-manage)";
const MANAGES_LINE: &str =
    "It manages this machine: its owner may change this machine's settings and provider accounts.";
const NOT_MANAGING_LINE: &str =
    "It does not manage this machine. Hand it management with caudra link manage.";
const NO_MANAGE_LINE: &str = "It may not manage this machine.";
const NO_MANAGING_HUB_LINE: &str = "No hub manages this machine.";
pub(crate) const ALREADY_PAIRED_LINE: &str = "This machine is already paired with hub";
pub(crate) const NODE_RUNNING: &str = "caudra node already runs for this state directory";
const SPENT_LINE: &str =
    "The hub refused this invitation because it expired or another node used it.";
#[cfg(not(unix))]
const HOST_NAME_VAR: &str = "COMPUTERNAME";
#[cfg(unix)]
const NOT_A_NODE: &str = "only caudra node takes the links of the TUIs of its state";

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("this machine's link storage refused: {0}")]
    Storage(LinkError),
    #[error(transparent)]
    Link(LinkError),
    #[error("{NO_PAIRED_HUB_LINE}")]
    NoHubs,
    #[error(
        "no hub named {0} is paired with this machine. caudra link list shows the ones that are"
    )]
    NoSuchHub(String),
    #[error("more than one hub is labelled {0}. Name one by the id caudra link list shows")]
    AmbiguousHub(String),
    #[error(
        "hub {0} revoked this machine. Run caudra link remove {0}, then pair again with a new invitation"
    )]
    RevokedHub(String),
    #[error(
        "hub {0} removed this machine. Pair again with a new invitation: on the hub, run caudra serve pair --node"
    )]
    RemovedHub(String),
    #[error(
        "a Caudra process on this machine uses its link key: caudra serve, caudra node, or a TUI. Stop it, then run caudra link reset-key again"
    )]
    KeyInUse,
    #[error(
        "this machine has no link key yet. caudra link with an invitation URL, or caudra node, makes one"
    )]
    NoKey,
    #[error(
        "could not pair with the hub at {0}: {1}. Check that the hub runs and that this machine reaches its address"
    )]
    NotPaired(String, LinkError),
    #[error(
        "the hub at {0} refused the invitation because it expired or another node used it. For a new one, run caudra serve pair --node on the hub"
    )]
    InvitationRefused(String),
    #[error(
        "hub {0} manages this machine and sets its link limits. Change them on the hub, or run caudra link manage --none first"
    )]
    ManagedLimits(String),
    #[error("{NODE_RUNNING}{}", holder(.0))]
    NodeRunning(Option<u32>),
    #[error("the Caudra node{} was asked to stop but still runs after {budget:?}", holder(.pid))]
    StillRunning { pid: Option<u32>, budget: Duration },
    #[error(
        "the Caudra node (PID {pid}) stopped to restart but did not answer again within {budget:?}; check its terminal or log, or start it with caudra node"
    )]
    NotBack { pid: u32, budget: Duration },
    #[error(transparent)]
    Limits(#[from] LimitsError),
    #[error(transparent)]
    Serve(#[from] ServeError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<LinkError> for NodeError {
    fn from(error: LinkError) -> Self {
        if error.is_storage_refusal() {
            Self::Storage(error)
        } else {
            Self::Link(error)
        }
    }
}

impl NodeError {
    /// Whether [`HeadlessNode::wait`] stopped with sessions that may still
    /// run, as a server's stop can.
    pub fn sessions_may_run(&self) -> bool {
        matches!(self, Self::Serve(_))
    }
}

/// How [`NodeError::NodeRunning`] and [`NodeError::StillRunning`] name the
/// node, when its lock says.
fn holder(pid: &Option<u32>) -> String {
    pid.map(|pid| format!(" (PID {pid})")).unwrap_or_default()
}

/// Pairs this machine with the hub the invitation `url` names, labelled
/// `label` or else by its address, and answers what `caudra link` prints.
/// With `manage`, a hub paired for the first time manages this machine
/// unless another hub already does, and a hub paired before keeps what it
/// had. Without it, the hub may not manage it. A hub this machine may still
/// link to needs no invitation, so its refusing a spent one says so and
/// succeeds.
pub fn pair_hub(
    store: &LinkStore,
    url: &str,
    label: Option<&str>,
    manage: bool,
) -> Result<String, NodeError> {
    let invitation = Invitation::parse(url)?;
    let pin = match pair_pin(store, &invitation, label, manage) {
        Ok(pin) => pin,
        Err(refused @ NodeError::InvitationRefused(_)) => {
            return match linkable_pin(store, &invitation)? {
                Some(pin) => Ok(format!(
                    "{ALREADY_PAIRED_LINE} {}, so it needs no invitation. {SPENT_LINE}",
                    pin.label
                )),
                None => Err(refused),
            };
        }
        Err(error) => return Err(error),
    };
    let management = match pin.management {
        Management::Managing => MANAGES_LINE,
        Management::Operational => NOT_MANAGING_LINE,
        Management::OptedOut => NO_MANAGE_LINE,
    };
    Ok(format!(
        "Paired with hub {} ({}). {management}",
        pin.label, pin.id
    ))
}

/// Pairs with the hub `invitation` names. A failure of the link itself
/// names the hub's address.
pub(super) fn pair_pin(
    store: &LinkStore,
    invitation: &Invitation,
    label: Option<&str>,
    manage: bool,
) -> Result<HubPin, NodeError> {
    if let Some(pin) = store.pin(&invitation.hub_id().to_string())?
        && pin.revoked_at.is_some()
    {
        return Err(NodeError::RevokedHub(pin.label));
    }
    let hub_address = address(invitation.dial_address());
    let label = label.map_or_else(|| hub_address.clone(), str::to_owned);
    let asked = if manage {
        Management::Managing
    } else {
        Management::OptedOut
    };
    let enrolled = Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(dial::enroll(store, invitation, &label, asked));
    let mut pin = enrolled.map_err(|error| match NodeError::from(error) {
        NodeError::Link(LinkError::InvitationRefused) => NodeError::InvitationRefused(hub_address),
        NodeError::Link(error) => NodeError::NotPaired(hub_address, error),
        error => error,
    })?;
    if !manage && pin.management != Management::OptedOut {
        store.set_management(&pin.id, Management::OptedOut)?;
        pin.management = Management::OptedOut;
    }
    Ok(pin)
}

/// The pin of the hub `invitation` names, when this machine paired with it
/// and may still link to it.
fn linkable_pin(store: &LinkStore, invitation: &Invitation) -> Result<Option<HubPin>, NodeError> {
    Ok(store.pin(&invitation.hub_id().to_string())?.filter(|pin| {
        pin.identity.fingerprint() == invitation.hub && pin.authorize(now_ms()).is_ok()
    }))
}

/// Pairs this machine with the hub the invitation `url` names, as `caudra
/// link` does, unless it paired with that hub before and may still link to
/// it. Answers what `caudra node` prints once it paired, `None` when it
/// did not need to.
pub fn pair_unless_paired(store: &LinkStore, url: &str) -> Result<Option<String>, NodeError> {
    let invitation = Invitation::parse(url)?;
    if linkable_pin(store, &invitation)?.is_some() {
        return Ok(None);
    }
    let pin = pair_pin(store, &invitation, None, true)?;
    Ok(Some(format!("Paired with hub {} ({}).", pin.label, pin.id)))
}

/// This machine's node id, as its hubs list it, which its link key names.
/// Makes no key.
pub fn own_node_id(state_dir: &StateDir) -> Result<String, NodeError> {
    let root = match state_dir.persistent_path().canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(NodeError::NoKey),
        Err(error) => return Err(error.into()),
    };
    let identity = NodeIdentity::existing(&root)?.ok_or(NodeError::NoKey)?;
    Ok(identity.node_id().to_string())
}

/// What this machine calls each machine that paired with its server, by node id.
pub fn linked_labels(state_dir: &StateDir) -> Result<BTreeMap<String, String>, NodeError> {
    Ok(paired_nodes(state_dir)?
        .into_iter()
        .filter_map(|node| Some((node.id, node.label?)))
        .collect())
}

/// Whether a machine is linked to this machine's server.
pub fn has_linked_machine(state_dir: &StateDir) -> Result<bool, NodeError> {
    Ok(paired_nodes(state_dir)?
        .iter()
        .any(|node| node.revoked_at.is_none()))
}

/// Every machine that paired with this machine's server, also one it revoked.
/// Without a file of them there is none, and the registry stays closed: it
/// refuses a state directory below a folder that a group may write.
fn paired_nodes(state_dir: &StateDir) -> Result<Vec<NodeRecord>, NodeError> {
    let state = state_dir.persistent_path();
    match state.join(NODES_FILE_NAME).symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        _ => Ok(NodeRegistry::open(&state.canonicalize()?.join(SERVE_DIRECTORY))?.list()?),
    }
}

/// Hands management of this machine to hub `name`, or with `None` stops
/// every hub managing it, and answers what `caudra link manage` prints.
pub fn manage_hub(store: &LinkStore, name: Option<&str>) -> Result<String, NodeError> {
    let pins = store.pins()?;
    let Some(name) = name else {
        let Some(managing) = pins
            .iter()
            .find(|pin| pin.management == Management::Managing)
        else {
            return Ok(NO_MANAGING_HUB_LINE.to_owned());
        };
        store.set_management(&managing.id, Management::OptedOut)?;
        return Ok(format!(
            "Hub {} ({}) no longer manages this machine. No hub does.",
            managing.label, managing.id
        ));
    };
    let pin = named(&pins, name)?;
    if pin.authorize(now_ms()).is_err() {
        return Err(refusal(pin));
    }
    if !store.set_management(&pin.id, Management::Managing)? {
        return Err(NodeError::NoSuchHub(name.to_owned()));
    }
    Ok(format!(
        "Hub {} ({}) manages this machine now. Other hubs keep reaching its sessions, files, and terminals.",
        pin.label, pin.id
    ))
}

/// What `caudra link list` prints: the id, label, and address of each hub
/// this machine paired with, and whether it manages this machine.
pub fn hub_lines(store: &LinkStore) -> Result<String, NodeError> {
    lines(store.pins()?, |pin| {
        format!(
            "{}  {}  {}  {}",
            pin.id,
            pin.label,
            pin.url,
            management_name(pin.management)
        )
    })
}

fn management_name(management: Management) -> &'static str {
    match management {
        Management::Managing => MANAGING,
        Management::Operational => OPERATIONAL,
        Management::OptedOut => NO_MANAGE,
    }
}

/// What `caudra link status` prints for hub `name`, or for every hub: its
/// label and whether this machine still links to it.
pub fn hub_status(store: &LinkStore, name: Option<&str>) -> Result<String, NodeError> {
    let pins = store.pins()?;
    let pins = match name {
        Some(name) => vec![named(&pins, name)?.clone()],
        None => pins,
    };
    let now = now_ms();
    lines(pins, |pin| {
        format!(
            "{}  {}, {}",
            pin.label,
            trust_state(pin, now),
            management_name(pin.management)
        )
    })
}

/// Forgets hub `name` here, so `caudra node` closes its link to it and never
/// dials it again, and a new invitation pairs it again. Answers what `caudra
/// link remove` prints.
pub fn remove_hub(store: &LinkStore, name: &str) -> Result<String, NodeError> {
    let pin = named(&store.pins()?, name)?.clone();
    if !store.remove(&pin.id)? {
        return Err(NodeError::NoSuchHub(name.to_owned()));
    }
    Ok(format!(
        "Removed hub {} ({}). caudra node no longer links to it, and a new invitation pairs it again.",
        pin.label, pin.id
    ))
}

/// What `caudra link reset-key` tells before it asks: what a new key
/// changes here.
pub fn reset_key_preview(state_dir: &StateDir) -> Result<String, NodeError> {
    let root = state_dir.persistent_path().canonicalize()?;
    if NodeIdentity::in_use(&root)? {
        return Err(NodeError::KeyInUse);
    }
    let pins = HubTrust::open(&root)?.list()?;
    let mut lines = vec![KEY_RESET_LINE.to_owned()];
    if pins.is_empty() {
        lines.push(NO_HUBS_TO_FORGET_LINE.to_owned());
    } else {
        lines.push(FORGETS_LINE.to_owned());
        lines.extend(
            pins.iter()
                .map(|pin| format!("  {}  {}", pin.label, pin.url)),
        );
        lines.push(OLD_KEY_LINE.to_owned());
    }
    lines.extend(served_nodes_line(&root, None)?);
    Ok(lines.join("\n"))
}

/// Replaces this machine's link key with a new one and forgets every hub
/// it paired with, which knows only the old key: a copy of their list
/// first, then the key, then the pins, while no process may open the key,
/// so a failure before the key is written leaves both as they were.
/// Refuses while a process uses the key. Answers what `caudra link
/// reset-key` prints.
pub fn reset_key(state_dir: &StateDir) -> Result<String, NodeError> {
    let root = state_dir.persistent_path().canonicalize()?;
    let held = NodeIdentity::hold_for_replacement(&root).map_err(|error| match error {
        LinkError::Storage(PrivateFileError::Busy) => NodeError::KeyInUse,
        error => error.into(),
    })?;
    let (mut backup, mut old) = (None, None);
    let forgotten = HubTrust::open(&root)?.forget_all(|data| {
        if let Some(data) = data {
            let path = back_up_link(state_dir, HUBS_FILE_NAME, data, Timestamp::now())
                .map_err(|error| LinkError::Io(io::Error::other(error)))?;
            backup = Some(path);
        }
        if old.is_none() {
            old = Some(held.replace()?);
        }
        Ok(())
    })?;
    drop(held);
    let old = old.flatten();
    let mut lines = vec![NEW_KEY_LINE.to_owned()];
    lines.extend(
        forgotten
            .iter()
            .map(|pin| format!("  {}  {}  {NEEDS_INVITATION}", pin.label, pin.url)),
    );
    if let Some(backup) = backup {
        lines.push(format!("{BACKUP_LINE} {}", backup.display()));
    }
    lines.extend(served_nodes_line(&root, old.as_ref())?);
    Ok(lines.join("\n"))
}

/// What the nodes paired with this machine's own server must do once its
/// key, which they pinned, changes, `None` while none is paired. `old`, the
/// key replaced, names the hub they must forget.
fn served_nodes_line(
    root: &Path,
    old: Option<&PublicIdentity>,
) -> Result<Option<String>, NodeError> {
    let served = NodeRegistry::open(&root.join(SERVE_DIRECTORY))?
        .list()?
        .iter()
        .filter(|node| node.revoked_at.is_none())
        .count();
    Ok((served > 0).then(|| {
        let nodes = if served == 1 {
            "the node paired with it needs".to_owned()
        } else {
            format!("the {served} nodes paired with it need")
        };
        let told = format!("{SERVER_SHARES_KEY} {nodes} a new invitation too.");
        match old {
            Some(old) => format!(
                "{told} On each, run caudra link remove {}, then pair it again with caudra serve pair --node.",
                old.node_id()
            ),
            None => told,
        }
    }))
}

fn lines(pins: Vec<HubPin>, line: impl Fn(&HubPin) -> String) -> Result<String, NodeError> {
    if pins.is_empty() {
        return Ok(NO_PAIRED_HUB_LINE.to_owned());
    }
    Ok(pins.iter().map(line).collect::<Vec<_>>().join("\n"))
}

/// The pin `name` names, by id or else by its one label.
pub(super) fn named<'a>(pins: &'a [HubPin], name: &str) -> Result<&'a HubPin, NodeError> {
    named_among(pins, name, |pin| Some((&pin.id, &pin.label))).map_err(|unnamed| match unnamed {
        Unnamed::Unknown => NodeError::NoSuchHub(name.to_owned()),
        Unnamed::Ambiguous => NodeError::AmbiguousHub(name.to_owned()),
    })
}

/// Why a hub's name, as a user gives it, names none of the hubs looked at.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unnamed {
    Unknown,
    Ambiguous,
}

/// The hub of `hubs` that `name` names: the one whose id it is, in either
/// form, else the only one it labels. `id_and_label` answers a hub's id and
/// label, `None` for one that no name names.
pub(super) fn named_among<'a, T>(
    hubs: &'a [T],
    name: &str,
    id_and_label: impl Fn(&T) -> Option<(&str, &str)>,
) -> Result<&'a T, Unnamed> {
    let id = canonical_id::<NodeKind>(name);
    if let Some(hub) = hubs
        .iter()
        .find(|hub| id_and_label(hub).is_some_and(|(hub_id, _)| hub_id == id))
    {
        return Ok(hub);
    }
    let mut labelled = hubs
        .iter()
        .filter(|hub| id_and_label(hub).is_some_and(|(_, label)| label == name));
    match (labelled.next(), labelled.next()) {
        (Some(hub), None) => Ok(hub),
        (Some(_), Some(_)) => Err(Unnamed::Ambiguous),
        (None, _) => Err(Unnamed::Unknown),
    }
}

/// Why hub `pin`, which no longer allows a link, refuses one.
fn refusal(pin: &HubPin) -> NodeError {
    if pin.revoked_at.is_none() && pin.removed_at.is_some() {
        NodeError::RemovedHub(pin.label.clone())
    } else {
        NodeError::RevokedHub(pin.label.clone())
    }
}

fn trust_state(pin: &HubPin, now: u64) -> String {
    if let (None, Some(removed)) = (pin.revoked_at, pin.removed_at) {
        return format!("{REMOVED} {}", timestamp(removed));
    }
    match (pin.revoked_at, pin.expires_at, &pin.state) {
        (Some(revoked), _, _) => format!("{REVOKED} {}", timestamp(revoked)),
        (None, Some(expiry), _) if expiry <= now => format!("{EXPIRED} {}", timestamp(expiry)),
        (None, _, TrustState::Pending) => PENDING.to_owned(),
        (None, _, TrustState::Active) => format!("{PAIRED} {}", timestamp(pin.created_at)),
    }
}

/// How a pin is labelled when pairing names no label: the host and port it
/// dials.
fn address(url: &Url) -> String {
    match (url.host_str(), url.port_or_known_default()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        _ => url.to_string(),
    }
}

/// What a node lets the hubs it links to do.
#[derive(Clone, Debug)]
pub struct NodePolicy {
    /// Where a hub's sessions, files, searches, terminals, and browser file
    /// URLs must stay.
    pub roots: Arc<Roots>,
    pub allow_new_sessions: bool,
    pub max_permission_mode: PermissionMode,
    pub services: BTreeSet<LinkService>,
}

/// The sessions, services, policy, and hub selection of a linked process.
pub struct NodeParts {
    pub state_dir: StateDir,
    pub acp: Arc<dyn AcpConnector>,
    pub projects: Projects,
    pub status: StatusFeed,
    pub policy: LiveNodePolicy,
    /// The paired hubs a `caudra node` links to, by id or label; every one
    /// not revoked when empty. A TUI links to none.
    pub hubs: Vec<String>,
    /// Links to the server of this state on this machine too.
    pub auto_local: bool,
    /// What the node calls itself to a hub that has no name for it yet,
    /// else this machine's host name.
    pub label: Option<NodeLabel>,
    /// The process's messaging sessions, which send and take mail through
    /// the hub that holds it while the host takes messages.
    pub peer_host: Option<PeerHost>,
    /// The hub that holds this machine's mail, by id or label.
    pub mail_hub: Option<String>,
    /// Keeps `policy` at the machine's link limits in force, filling what
    /// they leave unset from these. `None` holds `policy` as it is.
    pub limits: Option<LimitDefaults>,
    /// What the computers a `caudra node` runs for its hubs are made with.
    pub computers: ComputersConfig,
}

/// A process serving its host to hubs on a runtime of its own. Disconnecting
/// it closes remote services but leaves the host's sessions running.
pub struct LinkedProcess {
    runtime: Runtime,
    stop: CancellationToken,
    /// Empty but for a headless node, which alone hears signals.
    cause: StopCause,
    control: LinkedControl,
    roots: Arc<Roots>,
    acp: Arc<dyn AcpConnector>,
    terminals: Arc<Terminals>,
    changing: Arc<Changing>,
    browsers: Arc<Browsers>,
    policy: LiveNodePolicy,
    /// What takes the links of the TUIs of a node's state.
    #[cfg(unix)]
    tui_links: Option<Arc<TuiLinks>>,
}

impl LinkedProcess {
    /// Serves a TUI's adopted host without taking ownership of its sessions
    /// or process signals. Having no selected hubs is allowed.
    pub fn tui(store: LinkStore, parts: NodeParts) -> Result<Self, NodeError> {
        Self::start(store, parts, ProcessKind::Tui).map(|(process, _)| process)
    }

    /// Serves the paired hubs `parts` selects as a `caudra node` does,
    /// without the claim on its state directory or the TUIs' socket.
    #[cfg(test)]
    pub(crate) fn headless(store: LinkStore, parts: NodeParts) -> Result<Self, NodeError> {
        Self::start(store, parts, ProcessKind::Headless).map(|(process, _)| process)
    }

    /// Starts serving, and answers what the process's node services share.
    fn start(
        store: LinkStore,
        parts: NodeParts,
        kind: ProcessKind,
    ) -> Result<(Self, Arc<NodeState>), NodeError> {
        let NodeParts {
            state_dir,
            acp,
            projects,
            status,
            policy,
            hubs,
            auto_local,
            label,
            peer_host,
            mail_hub,
            limits,
            #[cfg_attr(not(caudra_computers), expect(unused_variables))]
            computers,
        } = parts;
        let hubs = match kind {
            ProcessKind::Tui => tui_hubs(auto_local, &state_dir),
            _ => {
                let hubs = chosen(&store, &hubs, auto_local, &state_dir)?;
                if hubs.is_empty() {
                    return Err(NodeError::NoHubs);
                }
                hubs
            }
        };
        let runtime = Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .thread_name(THREAD_NAME)
            .enable_all()
            .build()?;
        let stop = CancellationToken::new();
        let roots = Arc::new(Roots::live(policy.clone()));
        let projects = Arc::new(projects.within(Arc::clone(&roots)));
        let project_changes = projects.changes().subscribe();
        if let Err(error) = projects.admit_checkouts() {
            tracing::warn!(%error, "hubs may not reach this node's own worktrees");
        }
        runtime.spawn(admit_checkouts(
            Arc::clone(&projects),
            project_changes,
            stop.clone(),
        ));
        let (terminals, changing, browsers) = (
            projects.terminals(),
            projects.changing(),
            projects.browsers(),
        );
        #[cfg(unix)]
        terminals.adopt();
        let cause = StopCause::default();
        if kind == ProcessKind::Headless {
            let _context = runtime.enter();
            let signals = StopSignals::register()?;
            runtime.spawn(hear_stop_requests(
                signals,
                stop.clone(),
                Arc::clone(&changing),
                cause.clone(),
            ));
        }
        runtime.spawn(Arc::clone(&browsers).stop_when_idle(stop.clone()));
        browser::serve_linked_sessions(
            Arc::clone(&browsers),
            runtime.handle().clone(),
            state_dir.clone(),
            kind == ProcessKind::Headless,
            stop.clone(),
        );
        let limits = limits
            .map(|defaults| {
                store.limits().map(|limits| {
                    NodeLimits::new(
                        limits,
                        store.managers(),
                        defaults,
                        policy.clone(),
                        store.pins_path(),
                    )
                })
            })
            .transpose()?;
        if let Some(limits) = limits.clone() {
            runtime.spawn(limits.follow(stop.clone()));
        }
        let devices = Devices::load(
            &state_dir.persistent_path().join(SERVE_DIRECTORY),
            stop.clone(),
            Timestamp::now(),
        )?;
        let identity = store.identity().public().clone();
        let sessions = Arc::new(HostedSessions::new(
            Arc::clone(&acp),
            status,
            state_dir.clone(),
        ));
        let holder = Holder {
            instance: random_id()?,
            kind: kind.clone(),
        };
        let moves = Moves {
            instance: holder.instance.clone(),
            tenures: Arc::default(),
            releases: peer_host
                .clone()
                .map(|host| Arc::new(host) as Arc<dyn Releases>),
        };
        install_hub_leases(Arc::clone(store.hub_leases()) as Arc<dyn HubLeases>);
        install_node_side(Arc::clone(store.hub_leases()));
        runtime.spawn(reread_lent_mcp(
            store.hub_leases().mcp_changes(),
            Arc::clone(&acp),
            stop.clone(),
        ));
        let headless = kind == ProcessKind::Headless;
        let hello = Hello {
            label: label.or_else(host_label),
            policy: policy.snapshot().wire(),
            ..hello(&identity, holder.instance.clone(), kind.clone())
        };
        let messaging = peer_host.filter(PeerHost::messaging);
        let mail = (headless || messaging.is_some())
            .then(|| Arc::new(NodeMail::new(messaging, mail_hub, runtime.handle().clone())));
        #[cfg(unix)]
        let tui_links = mail
            .as_ref()
            .filter(|_| headless)
            .map(|mail| {
                let lending = Arc::new(LendingRelay::new(Arc::clone(store.hub_leases())));
                store.load_identity().map(|identity| {
                    let tuis = TuiLinks::new(
                        identity,
                        hello.clone(),
                        policy.clone(),
                        Arc::clone(mail),
                        Arc::clone(&lending),
                        stop.clone(),
                    );
                    (Arc::new(tuis), lending)
                })
            })
            .transpose()?;
        #[cfg(unix)]
        let relayed = tui_links.as_ref().map(|(tuis, lending)| Relayed {
            tuis: Arc::clone(tuis) as _,
            tenures: Arc::default(),
            lending: Arc::clone(lending),
        });
        #[cfg(unix)]
        let tui_links = tui_links.map(|(tuis, _)| tuis);
        #[cfg(not(unix))]
        let relayed: Option<Relayed> = None;
        let store = Arc::new(store);
        #[cfg(caudra_computers)]
        let computers = headless.then(|| {
            let computers = Arc::new(ComputerService::new(
                state_dir.clone(),
                computers,
                projects.changes().clone(),
                stop.clone(),
            ));
            runtime.spawn(Arc::clone(&computers).reconcile());
            runtime.spawn(Arc::clone(&computers).stop_idle(Arc::clone(&terminals)));
            let (settling, stopping) = (Arc::clone(&store), stop.clone());
            let settled = Arc::clone(&computers);
            runtime.spawn(async move {
                tokio::select! {
                    () = settle_firewalls_always(settling, settled) => {}
                    () = stopping.cancelled() => {}
                }
            });
            computers
        });
        let node_state = Arc::new(NodeState {
            auth: Arc::new(Auth::new(Secret::generate()?, devices)),
            stop: stop.clone(),
            sockets: Arc::new(Sockets::new(SOCKET_LIMITS)),
            host: Arc::clone(&acp),
            terminals: Arc::clone(&terminals),
            state_dir: state_dir.clone(),
            take_overs: TakeOvers::new(None),
            projects: Arc::clone(&projects),
            frame_prefix: format!("{FRAMES_PREFIX}{}", identity.node_id()),
            policy: Some(policy.clone()),
            kind,
            diffs: Arc::default(),
            pages: Default::default(),
            merges: Arc::default(),
            provider_accounts: Arc::new(ProviderAccountPools::new(provider_accounts::registry())),
            config_path: caudra_config::global_config_path(),
            managers: Some(store.managers()),
            limits,
            model_tests: Arc::default(),
            speed_fits: Arc::default(),
            mcp_sign_ins: McpSignIns::default(),
            hub_lending: None,
            hub_links: None,
            tuis: relayed.as_ref().map(|relayed| Arc::clone(&relayed.tuis)),
            library: library::own_roots(&state_dir),
            #[cfg(caudra_computers)]
            computers,
        });
        #[cfg(caudra_computers)]
        if headless {
            computer_reach::serve_linked_sessions(
                &node_state,
                runtime.handle().clone(),
                stop.clone(),
            );
        }
        let node: Arc<dyn Node> = Arc::new(LocalNode::new(Arc::clone(&node_state)));
        let dialer = Arc::new(Dialer {
            hello,
            store,
            policy: policy.clone(),
            activity: LinkActivity::default(),
            served: Box::new(move || Served {
                node: Arc::clone(&node),
                sessions: Arc::clone(&sessions) as _,
                holder: holder.clone(),
                projects: Arc::clone(&projects),
                node_key: identity.node_id(),
                moves: moves.clone(),
                relayed: relayed.clone(),
            }),
            mail,
            memory: Some(NodeMemory::new(state_dir.clone())),
            stop: stop.clone(),
        });
        #[cfg(unix)]
        runtime.spawn(Arc::clone(&dialer).control(local_socket(&state_dir), auto_local));
        let control = LinkedControl {
            dialer,
            runtime: runtime.handle().clone(),
            tasks: Arc::new(Mutex::new(Vec::new())),
            state_dir,
        };
        control.start(hubs);
        let process = Self {
            runtime,
            stop,
            cause,
            control,
            roots,
            acp,
            terminals,
            changing,
            browsers,
            policy,
            #[cfg(unix)]
            tui_links,
        };
        Ok((process, node_state))
    }

    pub fn policy(&self) -> LiveNodePolicy {
        self.policy.clone()
    }

    /// The reach a TUI's sessions have to a browser, as [`browser::serve_linked_sessions`]
    /// installs it.
    #[cfg(all(test, unix))]
    pub(crate) fn tui_browser_reach(&self) -> Arc<dyn BrowserReach> {
        browser::linked_reach(
            Arc::clone(&self.browsers),
            self.runtime.handle().clone(),
            self.control.state_dir.clone(),
            false,
        )
    }

    pub fn control(&self) -> LinkedControl {
        self.control.clone()
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), NodeError> {
        self.control.set_enabled(enabled)
    }

    pub fn update_policy(&self, policy: NodePolicy, paused: bool) -> Result<(), NodeError> {
        self.policy.update(policy, paused)?;
        Ok(())
    }

    /// Closes every link and remote service without shutting down the host.
    pub fn disconnect(self) -> Result<(), NodeError> {
        self.stop.cancel();
        let links = self.control.take_tasks();
        let refused = self.runtime.block_on(async move {
            let mut refused = Ok(());
            for (hub, linking) in links {
                match linking.await {
                    Ok(Err(error)) => refused = Err(error),
                    Err(error) => tracing::error!(%hub, %error, "the dial to a hub panicked"),
                    Ok(Ok(_)) => {}
                }
            }
            refused
        });
        self.runtime.block_on(self.browsers.stop_all());
        self.finish()?;
        Ok(refused?)
    }

    fn finish(self) -> Result<(), ServeError> {
        self.terminals.close_every();
        match finish_worktree_changes(&self.changing) {
            Ok(()) => stop_runtime(self.runtime),
            Err(unfinished) => {
                self.runtime.shutdown_background();
                Err(unfinished)
            }
        }
    }
}

/// A headless process that owns its sessions and stops them when its links
/// end, and the claim it holds on its state directory meanwhile.
pub struct HeadlessNode {
    process: LinkedProcess,
    claim: NodeClaim,
    controls: NodeControls,
    #[cfg(all(unix, test))]
    tui_links: Arc<TuiLinks>,
}

impl HeadlessNode {
    /// Dials the selected hubs and serves them within `parts.policy`, and on
    /// Unix serves this user's agent browser calls, restart and stop
    /// requests, and the links of the TUIs of its state on the socket of
    /// `claim`. It restarts in place as `restarts` says. Fails before
    /// dialing if a named hub is unknown or revoked, or none is selected.
    pub fn start(
        store: LinkStore,
        parts: NodeParts,
        claim: NodeClaim,
        restarts: Option<Restarts>,
    ) -> Result<Self, NodeError> {
        #[cfg(unix)]
        let mut claim = claim;
        #[cfg(unix)]
        let listener = claim.local.listen()?;
        let (process, node_state) = LinkedProcess::start(store, parts, ProcessKind::Headless)?;
        let controls = NodeControls::new(
            process.control.clone(),
            process.stop.clone(),
            process.cause.clone(),
            restarts,
        );
        #[cfg(unix)]
        let served = match process.tui_links.clone() {
            Some(tui_links) => claim
                .local
                .serve(
                    listener,
                    node_state,
                    Arc::clone(&tui_links),
                    controls.clone(),
                    process.runtime.handle(),
                    process.stop.clone(),
                )
                .map(|()| tui_links)
                .map_err(NodeError::from),
            None => Err(io::Error::other(NOT_A_NODE).into()),
        };
        #[cfg(unix)]
        let tui_links = match served {
            Ok(tui_links) => tui_links,
            Err(error) => {
                if let Err(unclean) = process.disconnect() {
                    tracing::error!(%unclean, "a node that could not publish its record stopped unclean");
                }
                return Err(error);
            }
        };
        #[cfg(not(unix))]
        drop(node_state);
        #[cfg(all(unix, not(test)))]
        drop(tui_links);
        Ok(Self {
            process,
            claim,
            controls,
            #[cfg(all(unix, test))]
            tui_links,
        })
    }

    /// The TUIs linked to the node.
    #[cfg(all(unix, test))]
    pub(crate) fn tui_links(&self) -> Arc<TuiLinks> {
        Arc::clone(&self.tui_links)
    }

    /// What a started node prints: [`NODE_READY_LINE`], then the hubs it
    /// links to and the directories those hubs reach, aligned.
    pub fn ready_lines(&self) -> String {
        self.ready_screen(Look::Plain).render()
    }

    /// Prints the started node's block in `look`. A styled block redraws
    /// its hub rows as each link comes up, drops, or pauses, until the stop.
    pub fn show_ready(&self, look: Look) {
        let control = &self.process.control;
        let changes = control.watch();
        console::show_node(self.ready_screen(look));
        if look != Look::Plain {
            self.process.runtime.spawn(follow_hubs(
                control.clone(),
                control.hubs(),
                changes,
                self.process.stop.clone(),
            ));
        }
    }

    fn ready_screen(&self, look: Look) -> NodeScreen {
        let control = &self.process.control;
        let roots = self
            .process
            .roots
            .paths()
            .iter()
            .map(|root| root.display().to_string())
            .collect();
        NodeScreen::new(
            control
                .dialer
                .hello
                .label
                .as_ref()
                .map(|label| label.as_str().to_owned()),
            hub_rows(control, &control.hubs()),
            roots,
            look,
        )
    }

    /// What the node's own terminal drives it with.
    pub fn controls(&self) -> NodeControls {
        self.controls.clone()
    }

    /// Blocks until a stop is requested, every hub it paired with revoked
    /// it or was removed, or its link storage refused, then stops its
    /// sessions, terminals, and browsers.
    pub fn wait(self) -> Result<(), NodeError> {
        let outcome = Self::stopped(self.process);
        if outcome.as_ref().is_err_and(NodeError::sessions_may_run) {
            self.claim.hold_until_exit();
        }
        outcome
    }

    fn stopped(process: LinkedProcess) -> Result<(), NodeError> {
        let links = process.control.take_tasks();
        let refused = process.runtime.block_on(ended(links, process.stop.clone()));
        process.runtime.block_on(process.browsers.stop_all());
        let writer = SessionWriter::running(&process.control.state_dir);
        let sessions = stop_sessions(Arc::clone(&process.acp));
        let runtime_stopped = process.finish();
        let stopped =
            sessions_stopped(sessions, SOCKET_LIMITS.stop_deadline, writer).and(runtime_stopped);
        match (refused, stopped) {
            (Err(refusal), Ok(())) => Err(refusal.into()),
            (Err(refusal), Err(unclean)) => {
                tracing::error!(%refusal, "the link storage refused, and the stop was unclean");
                Err(unclean.into())
            }
            (Ok(()), stopped) => Ok(stopped?),
        }
    }

    /// Requests the stop [`Self::wait`] waits for.
    pub fn stopper(&self) -> CancellationToken {
        self.process.stop.clone()
    }

    /// What tells, once [`Self::wait`] returned, the signal that stopped
    /// the node.
    pub fn stop_cause(&self) -> StopCause {
        self.process.cause.clone()
    }
}

/// The hubs a node links to: those `names` name, or every one not revoked,
/// and with `auto_local` the server of `state_dir` on this machine.
pub(super) fn chosen(
    store: &LinkStore,
    names: &[String],
    auto_local: bool,
    state_dir: &StateDir,
) -> Result<Vec<Hub>, NodeError> {
    let pins = store.pins()?;
    let now = now_ms();
    let paired: BTreeMap<String, String> = if names.is_empty() {
        pins.iter()
            .filter(|pin| pin.authorize(now).is_ok())
            .map(|pin| (pin.id.clone(), pin.label.clone()))
            .collect()
    } else {
        names
            .iter()
            .map(|name| {
                let pin = named(&pins, name)?;
                if pin.authorize(now).is_err() {
                    return Err(refusal(pin));
                }
                Ok((pin.id.clone(), pin.label.clone()))
            })
            .collect::<Result<_, _>>()?
    };
    let hubs = paired
        .into_iter()
        .map(|(id, label)| Hub::Paired { id, label });
    #[cfg(unix)]
    let hubs = hubs.chain(auto_local.then(|| Hub::Local(local_socket(state_dir))));
    #[cfg(not(unix))]
    let _ = (auto_local, state_dir);
    Ok(hubs.collect())
}

/// The hubs a TUI links to: with `auto_local` the server of `state_dir` on
/// this machine, and the `caudra node` of `state_dir`, which carries its
/// sessions to the paired hubs. A TUI never dials a paired hub itself, so on
/// Windows, where neither has a socket, it links to none.
#[cfg(unix)]
fn tui_hubs(auto_local: bool, state_dir: &StateDir) -> Vec<Hub> {
    let local = auto_local.then(|| Hub::Local(local_socket(state_dir)));
    local
        .into_iter()
        .chain([Hub::Node(state_dir.clone())])
        .collect()
}

#[cfg(not(unix))]
fn tui_hubs(_: bool, _: &StateDir) -> Vec<Hub> {
    Vec::new()
}

/// The socket of the server of `state_dir` on this machine.
#[cfg(unix)]
pub(super) fn local_socket(state_dir: &StateDir) -> PathBuf {
    state_dir
        .persistent_path()
        .join(SOCKET_DIRECTORY)
        .join(SOCKET_FILE)
}

/// This machine's host name, unless the system gives none in UTF-8.
pub(crate) fn machine_name() -> Option<String> {
    #[cfg(unix)]
    let host = rustix::system::uname().nodename().to_str().ok()?.to_owned();
    #[cfg(not(unix))]
    let host = env::var(HOST_NAME_VAR).ok()?;
    Some(host).filter(|host| !host.is_empty())
}

/// This machine's host name as a node's name, unless it makes no valid one.
pub(crate) fn host_label() -> Option<NodeLabel> {
    machine_name()?.parse().ok()
}

/// Tells every running session to read its MCP servers again each time the
/// servers the managing hub lends change, until `stop`.
pub(super) async fn reread_lent_mcp(
    mut changes: watch::Receiver<()>,
    host: Arc<dyn AcpConnector>,
    stop: CancellationToken,
) {
    loop {
        tokio::select! {
            changed = changes.changed() => if changed.is_err() {
                return;
            },
            () = stop.cancelled() => return,
        }
        let sets = host.mcp_servers().await;
        let told = sets
            .iter()
            .filter(|set| set.handle.send(McpCommand::Reread))
            .count();
        tracing::info!(
            server_sets = told,
            "told running sessions to read the MCP servers the hub lends again"
        );
    }
}

/// Lets hubs reach the node's own worktrees again each time the projects
/// change, until `stop`.
async fn admit_checkouts(
    projects: Arc<Projects>,
    mut changes: watch::Receiver<ChangeCounts>,
    stop: CancellationToken,
) {
    let mut seen = changes.borrow_and_update().projects;
    loop {
        tokio::select! {
            changed = changes.changed() => if changed.is_err() {
                return;
            },
            () = stop.cancelled() => return,
        }
        let told = changes.borrow_and_update().projects;
        if told == seen {
            continue;
        }
        seen = told;
        let projects = Arc::clone(&projects);
        if let Ok(Err(error)) = task::spawn_blocking(move || projects.admit_checkouts()).await {
            tracing::warn!(%error, "hubs may not reach this node's own worktrees");
        }
    }
}

/// Waits for every dial to end, printing how each hub's ended, and stops
/// the rest once each paired hub's did. A refusal of the link storage stops
/// them all at once.
async fn ended(links: DialTasks, stop: CancellationToken) -> Result<(), LinkError> {
    let mut paired = links
        .iter()
        .filter(|(hub, _)| matches!(hub, Hub::Paired { .. }))
        .count();
    let mut linking: FuturesUnordered<_> = links
        .into_iter()
        .map(|(hub, linking)| async move { (hub, linking.await) })
        .collect();
    let mut refused = Ok(());
    while let Some((hub, end)) = linking.next().await {
        match end {
            Ok(Ok(HubEnd::Revoked)) => print_line(format!("{hub} {REVOKED_LINE}")),
            Ok(Ok(HubEnd::Removed)) => print_line(format!("{hub} {REMOVED_LINE}")),
            Ok(Ok(HubEnd::Forgotten)) => print_line(format!("{hub} {FORGOTTEN_LINE}")),
            Ok(Ok(HubEnd::Stopped)) => {}
            Ok(Err(refusal)) => {
                stop.cancel();
                refused = Err(refusal);
            }
            Err(error) => tracing::error!(%hub, %error, "the dial to a hub panicked"),
        }
        if matches!(hub, Hub::Paired { .. }) {
            paired -= 1;
            if paired == 0 {
                stop.cancel();
            }
        }
    }
    refused
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use caudra_link::{HubPin, HubTrust, NodeIdentity, TrustState};
    use caudra_storage::StateDir;
    use test_case::test_case;

    use super::{Hub, LinkStore, NodeError, chosen};
    use crate::test_server::private_dir;

    const FIRST_HUB: &str = "first";
    const SECOND_HUB: &str = "second";
    const REVOKED_HUB: &str = "revoked";
    const HUB_URL: &str = "http://127.0.0.1:1";

    fn pin(label: &str) -> HubPin {
        let identity = NodeIdentity::generate().unwrap();
        HubPin {
            id: identity.public().node_id().to_string(),
            identity: identity.public().clone(),
            label: label.to_owned(),
            url: HUB_URL.to_owned(),
            url_kind: Default::default(),
            addresses: Vec::new(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: (label == REVOKED_HUB).then_some(0),
            removed_at: None,
            management: Default::default(),
        }
    }

    #[test_case(false, false; "empty_hubs_selects_all_non_revoked_pins")]
    #[test_case(true, false; "explicit_hub_label_narrows_selection")]
    #[test_case(true, true; "explicit_hub_id_narrows_selection")]
    fn startup_selects_only_the_configured_paired_hubs(explicit: bool, by_id: bool) {
        let temp = private_dir();
        let state = StateDir::from_path(temp.path().to_owned());
        let trust = HubTrust::open(temp.path()).unwrap();
        let first = pin(FIRST_HUB);
        for pin in [&first, &pin(SECOND_HUB), &pin(REVOKED_HUB)] {
            trust.pair(pin).unwrap();
        }
        let store = LinkStore::open(temp.path()).unwrap();
        let names = if explicit {
            vec![if by_id { first.id } else { first.label }]
        } else {
            Vec::new()
        };

        let hubs = chosen(&store, &names, false, &state).unwrap();

        let labels: BTreeSet<_> = hubs
            .into_iter()
            .map(|hub| match hub {
                Hub::Paired { label, .. } => label,
                #[cfg(unix)]
                Hub::Local(_) | Hub::Node(_) => panic!("auto_local is disabled"),
            })
            .collect();
        let expected = if explicit {
            vec![FIRST_HUB]
        } else {
            vec![FIRST_HUB, SECOND_HUB]
        };
        assert_eq!(labels, expected.into_iter().map(str::to_owned).collect());
        assert!(matches!(
            chosen(&store, &[REVOKED_HUB.to_owned()], false, &state),
            Err(NodeError::RevokedHub(label)) if label == REVOKED_HUB
        ));
    }
}
