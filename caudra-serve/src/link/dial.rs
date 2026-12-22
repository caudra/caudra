//! A node's side of linking: it pairs once with an invitation, then dials
//! each hub it links to whenever its link is down, waiting longer after
//! each try, until it stops, a hub's pin is removed here, or a hub tells it
//! that it revoked or removed the node. A handshake that fails in any other way is
//! dialed again, however often it fails. A refusal of the node's own link
//! storage ends every dial at once, since waiting never clears it.

#[cfg(unix)]
use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, IsTerminal};
use std::net::{IpAddr, SocketAddr};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use caudra_config::LinkService;
use caudra_config::link_limits::{LimitsError, LimitsStore};
#[cfg(test)]
use caudra_h3::nat::Nat;
use caudra_h3::{Families, PUNCH_WITHIN, PunchKey, PunchRole, punch};
use caudra_link::control::{Counter, Hello, MAX_PUNCH_ROUNDS, Message, PUNCH_FEATURE, ProcessKind};
#[cfg(unix)]
use caudra_link::control::{LOCAL_CONTROL_SERVICE, Policy};
use caudra_link::identity::{Locator, random_id};
use caudra_link::transport::Frames;
use caudra_link::{
    AddressKind, CloseCode, Enrollment, HANDSHAKE_DEADLINE, HubAddress, HubPin, HubPins, HubTrust,
    Invitation, Link, LinkError, LinkOptions, Management, NodeIdentity, OpenHeader, PublicIdentity,
    Session,
};
#[cfg(unix)]
use caudra_storage::StateDir;
use caudra_storage::id::{ComputerId, NodeId};
use caudra_storage::private_file::PrivateFileError;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

#[cfg(unix)]
use super::channels::serve_control;
use super::channels::{Served, admit_from_hub, admit_from_node, serve_link};
use super::controls::{LinkActivity, LinkPath, LinkPhase, Opened};
use super::hub_leases::HubLeases;
use super::library_sync::{changing_management, settle_library};
use super::mail::NodeMail;
use super::memory::NodeMemory;
use super::policy::LiveNodePolicy;
use super::probe::{self, DirectOffers, FIRST_PROBE, ProbeSchedule, Probing, Target};
use super::quic::{self, Cycle, Dialed, LinkEndpoint, LinkTransport, QuicHandshake, Raced, Races};
use super::{blocking, now_ms};
use crate::manage::{Enrollments, Managers};
#[cfg(unix)]
use crate::node_instance::read_node_record;
use crate::print_line;

const FIRST_RETRY: Duration = Duration::from_millis(500);
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// A handshake over QUIC gets this part of what a try's connect deadline
/// has left once QUIC opened, however late, so a dial over TCP after it
/// stalls still fits in the rest.
const QUIC_HANDSHAKE_SHARE: u32 = 2;
const LAST_RETRY: Duration = Duration::from_secs(30);
/// How long a link holds before losing it starts the backoff over. A hub
/// closes a remote node's link when another process with the same identity
/// links, which the closed side sees as an ordinary loss, so two live copies
/// of one node's state each back off instead of taking the link from each
/// other at once.
const SETTLED_LINK: Duration = Duration::from_secs(10);
/// How often a linked node reads its pins, so a `caudra link remove` ends
/// the link soon after.
const PINS_READ_EVERY: Duration = Duration::from_secs(1);
/// Another process changes a link file for moments, so a write it holds
/// up is tried again this often, this long apart, before it fails.
const BUSY_TRIES: u32 = 20;
const BUSY_WAIT: Duration = Duration::from_millis(50);
#[cfg(unix)]
const LOCAL_HUB: &str = "the Caudra server of this machine";
#[cfg(unix)]
const NODE_HUB: &str = "the caudra node of this state";
/// The shortest time between two looks of a TUI for the `caudra node` of
/// its state, so it finds one that starts later within this. Each look reads
/// one small record.
const NODE_LOOK_EVERY: Duration = Duration::from_secs(2);
#[cfg(unix)]
const NO_NODE: &str = "no caudra node runs on this state";
pub(crate) const LINKED_LINE: &str = "Linked to";
const LOST_LINE: &str = "Lost the link to";
const DIALING_AGAIN: &str = "dialing it again";
const HUB_DOES_NOT_PUNCH: &str = "the hub does not punch";
const ROUND_TAKEN: &str = "a punch round's number is taken";

/// This machine's link key and the hubs it trusts.
pub struct LinkStore {
    identity: NodeIdentity,
    pub(super) forwarding: BTreeSet<(NodeId, ComputerId)>,
    /// The state's persistent root, resolved, which holds the pins and the
    /// link limits.
    root: PathBuf,
    pins: Arc<Pins>,
    races: Races,
    /// How long one try at a connect address gets, from its dial to its
    /// proven handshake.
    connect_deadline: Duration,
    /// How long after a link that probes, as one through a connect address
    /// does, the first probe runs.
    first_probe: Duration,
    /// Told each time a pin is saved, as when a hub tells its addresses.
    pins_saved: watch::Sender<()>,
    direct_offers: DirectOffers,
    /// The hub provider accounts this node may use, and what its hubs lend it.
    hub_leases: Arc<HubLeases>,
    /// Moves each time this process sees which hub manages the node change.
    management: watch::Sender<u64>,
    /// Counts each probe that no target took a link at.
    #[cfg(test)]
    failed_probes: watch::Sender<usize>,
    /// Counts each time the node settled which hub's library it keeps.
    #[cfg(test)]
    library_settled: watch::Sender<u64>,
}

/// The hubs a node trusts. Every call reads or writes their file, so async
/// code calls it off the runtime's workers.
struct Pins {
    trust: Arc<HubTrust>,
    /// Runs before every read or write of the file, as a slow disk would
    /// stall it.
    #[cfg(test)]
    stall: OnceLock<Box<dyn Fn() -> Result<(), LinkError> + Send + Sync>>,
}

impl Pins {
    fn trust(&self) -> Result<&HubTrust, LinkError> {
        #[cfg(test)]
        if let Some(stall) = self.stall.get() {
            stall()?;
        }
        Ok(&self.trust)
    }

    fn list(&self) -> Result<Vec<HubPin>, LinkError> {
        self.trust()?.list()
    }

    fn pin(&self, id: &str) -> Result<Option<HubPin>, LinkError> {
        Ok(self.list()?.into_iter().find(|pin| pin.id == id))
    }
}

impl LinkStore {
    pub fn with_computer_forwarding(mut self, grants: Vec<(NodeId, ComputerId)>) -> Self {
        self.forwarding = grants.into_iter().collect();
        self
    }

    /// Opens the link key of the state whose persistent root is
    /// `persistent`, made when missing, and the hubs it trusts, reading them
    /// once, so storage that refuses fails here, before anything dials.
    pub fn open(persistent: &Path) -> Result<Self, LinkError> {
        let root = persistent.canonicalize()?;
        let identity = when_unlocked(|| NodeIdentity::load_or_create(&root))?;
        let trust = Arc::new(HubTrust::open(&root)?);
        trust.list()?;
        let hub_leases = Arc::new(HubLeases::open(&root, Arc::clone(&trust) as Managers)?);
        let store = Self {
            identity,
            forwarding: BTreeSet::new(),
            root,
            pins: Arc::new(Pins {
                trust,
                #[cfg(test)]
                stall: OnceLock::new(),
            }),
            races: Races::default(),
            connect_deadline: HANDSHAKE_DEADLINE,
            first_probe: FIRST_PROBE,
            pins_saved: watch::Sender::new(()),
            direct_offers: DirectOffers::new(),
            hub_leases,
            management: watch::Sender::new(0),
            #[cfg(test)]
            failed_probes: watch::Sender::new(0),
            #[cfg(test)]
            library_settled: watch::Sender::new(0),
        };
        if let Err(error) = settle_library(&store) {
            tracing::warn!(%error, "could not settle the hub-managed library as the link store opened");
        }
        Ok(store)
    }

    /// The state's persistent root, resolved.
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Wakes each time this process sees which hub manages the node change.
    pub(super) fn management_changes(&self) -> watch::Receiver<u64> {
        self.management.subscribe()
    }

    /// Tells each subscriber which hub manages the node may have changed.
    pub(super) fn management_changed(&self) {
        self.management.send_modify(|generation| *generation += 1);
    }

    #[cfg(test)]
    pub(super) fn failed_probes(&self) -> &watch::Sender<usize> {
        &self.failed_probes
    }

    #[cfg(test)]
    pub(super) fn library_settled(&self) -> &watch::Sender<u64> {
        &self.library_settled
    }

    #[cfg(test)]
    pub(super) fn with_first_probe(self, first_probe: Duration) -> Self {
        Self {
            first_probe,
            ..self
        }
    }

    /// Wakes each time a pin is saved.
    pub(super) fn pins_saved(&self) -> watch::Receiver<()> {
        self.pins_saved.subscribe()
    }

    /// Where each hub's direct endpoint takes connections, as its link told.
    pub(super) fn direct_offers(&self) -> &DirectOffers {
        &self.direct_offers
    }

    /// The hub provider accounts this node may use, and what its hubs lend it.
    pub(crate) fn hub_leases(&self) -> &Arc<HubLeases> {
        &self.hub_leases
    }

    /// The store with QUIC dialing alone for `head_start` before TCP joins.
    #[cfg(test)]
    pub(super) fn with_quic_head_start(self, head_start: Duration) -> Self {
        Self {
            races: Races::with_head_start(head_start),
            ..self
        }
    }

    /// The store with each endpoint a dial over QUIC opens behind `nat`.
    #[cfg(test)]
    pub(super) fn behind(self, nat: Nat) -> Self {
        Self {
            races: self.races.behind(nat),
            ..self
        }
    }

    #[cfg(test)]
    pub(super) fn with_connect_deadline(self, connect_deadline: Duration) -> Self {
        Self {
            connect_deadline,
            ..self
        }
    }

    #[cfg(test)]
    pub(super) fn races(&self) -> &Races {
        &self.races
    }

    pub(crate) fn identity(&self) -> &NodeIdentity {
        &self.identity
    }

    /// The key of this state, loaded once more, for a use that takes it.
    #[cfg(unix)]
    pub(crate) fn load_identity(&self) -> Result<NodeIdentity, LinkError> {
        when_unlocked(|| NodeIdentity::load_or_create(&self.root))
    }

    #[cfg(test)]
    pub(super) fn stall(&self) -> &OnceLock<Box<dyn Fn() -> Result<(), LinkError> + Send + Sync>> {
        &self.pins.stall
    }

    pub(crate) fn pins(&self) -> Result<Vec<HubPin>, LinkError> {
        self.pins.list()
    }

    pub(crate) fn pin(&self, id: &str) -> Result<Option<HubPin>, LinkError> {
        self.pins.pin(id)
    }

    /// Forgets hub `id`, so a new invitation pairs it again. False when no
    /// hub has that id.
    pub(crate) fn remove(&self, id: &str) -> Result<bool, LinkError> {
        let removed =
            changing_management(self, || when_unlocked(|| self.pins.trust()?.remove(id)))?;
        self.management_changed();
        Ok(removed)
    }

    /// Sets whether hub `id` manages this node, taking management from any
    /// other hub when it does. False when no hub has that id.
    pub(crate) fn set_management(
        &self,
        id: &str,
        management: Management,
    ) -> Result<bool, LinkError> {
        let set = changing_management(self, || {
            when_unlocked(|| self.pins.trust()?.set_management(id, management))
        })?;
        self.management_changed();
        Ok(set)
    }

    /// Which hub manages this node, as its pins say when asked.
    pub(crate) fn managers(&self) -> Managers {
        Arc::clone(&self.pins.trust) as Managers
    }

    /// The file that holds the node's pins.
    pub(crate) fn pins_path(&self) -> &Path {
        self.pins.trust.path()
    }

    /// The node's link limits, beside its pins.
    pub(crate) fn limits(&self) -> Result<LimitsStore, LimitsError> {
        LimitsStore::open(&self.root)
    }

    /// Notes that hub `id` revoked this node, or removed it from the
    /// pairing made at `paired_at`, as `code` says, so the node no longer
    /// dials it. A removal leaves a pairing made since be, and notes
    /// nothing without `paired_at`: the next dial is told again.
    fn note_ended(
        &self,
        id: &str,
        code: &CloseCode,
        paired_at: Option<u64>,
    ) -> Result<(), LinkError> {
        let Some(pin) = self.pin(id)? else {
            return Ok(());
        };
        let key = &pin.identity.ed25519_public;
        changing_management(self, || {
            when_unlocked(|| {
                let trust = self.pins.trust()?;
                match (code, paired_at) {
                    (CloseCode::Removed, Some(paired_at)) => {
                        trust.mark_removed(key, paired_at, now_ms())
                    }
                    (CloseCode::Removed, None) => Ok(()),
                    _ => trust.revoke(key, now_ms()),
                }
            })
        })
    }
}

/// The pins each handshake reads and saves, off the runtime's workers.
impl HubPins for LinkStore {
    fn load_pin<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<HubPin>, LinkError>> {
        let (pins, id) = (Arc::clone(&self.pins), id.to_owned());
        async move { blocking(move || when_unlocked(|| pins.pin(&id))).await? }.boxed()
    }

    fn save_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
        self.saving(pin.clone(), false)
    }

    fn pair_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
        self.saving(pin.clone(), true)
    }
}

impl LinkStore {
    /// Hub `id`'s pin and how this node stands toward that hub, `None` when
    /// no hub has that id.
    async fn standing(&self, id: &str) -> Result<Option<(HubPin, Standing)>, LinkError> {
        let (pins, id) = (Arc::clone(&self.pins), id.to_owned());
        blocking(move || {
            when_unlocked(|| {
                let Some(pin) = pins.pin(&id)? else {
                    return Ok(None);
                };
                let managing = pins.trust()?.managing_hub(now_ms())?;
                let standing = Standing::toward(&pin, managing);
                Ok(Some((pin, standing)))
            })
        })
        .await?
    }

    /// Saves `pin`, as a new invitation pairs it with `pairing`.
    fn saving(&self, pin: HubPin, pairing: bool) -> BoxFuture<'_, Result<(), LinkError>> {
        let pins = Arc::clone(&self.pins);
        async move {
            blocking(move || {
                when_unlocked(|| {
                    let trust = pins.trust()?;
                    if pairing {
                        trust.pair(&pin)
                    } else {
                        trust.save(&pin)
                    }
                })
            })
            .await??;
            self.pins_saved.send_replace(());
            Ok(())
        }
        .boxed()
    }
}

/// The pins a pairing reads and saves, where a hub new to this node asks
/// to enroll as `management`, which [`HubTrust::save`] settles in the
/// write that adds it.
struct Enrolling<'a> {
    store: &'a LinkStore,
    management: Management,
}

impl HubPins for Enrolling<'_> {
    fn load_pin<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<HubPin>, LinkError>> {
        self.store.load_pin(id)
    }

    fn save_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
        self.store.save_pin(pin)
    }

    fn pair_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
        self.store.saving(
            HubPin {
                management: self.management,
                ..pin.clone()
            },
            true,
        )
    }
}

impl Enrollments for HubTrust {
    fn enrollment(&self, hub: &str) -> Result<Option<Enrollment>, LinkError> {
        when_unlocked(|| HubTrust::enrollment(self, hub, now_ms()))
    }

    fn managing(&self) -> Result<Option<(String, Enrollment)>, LinkError> {
        when_unlocked(|| self.managing_hub(now_ms()))
    }

    fn while_enrolled(
        &self,
        hub: &str,
        enrollment: &Enrollment,
        commit: &mut dyn FnMut(),
    ) -> Result<bool, LinkError> {
        when_unlocked(|| {
            HubTrust::while_enrolled(self, hub, enrollment, now_ms(), &mut *commit)
                .map(|committed| committed.is_some())
        })
    }

    fn while_unmanaged(&self, commit: &mut dyn FnMut()) -> Result<bool, LinkError> {
        when_unlocked(|| {
            HubTrust::while_unmanaged(self, now_ms(), &mut *commit)
                .map(|committed| committed.is_some())
        })
    }
}

/// `write`, tried again while another process holds the file it changes.
pub(super) fn when_unlocked<T>(
    mut write: impl FnMut() -> Result<T, LinkError>,
) -> Result<T, LinkError> {
    let mut tries = 1;
    loop {
        match write() {
            Err(LinkError::Storage(PrivateFileError::Busy)) if tries < BUSY_TRIES => {
                tries += 1;
                thread::sleep(BUSY_WAIT);
            }
            done => return done,
        }
    }
}

/// A hub a node links to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Hub {
    /// One it paired with, by the id and label of its pin.
    Paired { id: String, label: String },
    /// The server that shares the node's state, through that server's
    /// socket at this path.
    #[cfg(unix)]
    Local(PathBuf),
    /// The `caudra node` of the TUI's state, through the socket its record
    /// names when the TUI dials. A TUI links to it whatever it selected, and
    /// looks for it quietly while none runs.
    #[cfg(unix)]
    Node(StateDir),
}

impl Hub {
    /// Whether it serves the state this process shares, so it may ask Moves
    /// of the sessions the process holds. The node of the state does: a
    /// session it moves stays in the state both read.
    fn shares_state(&self) -> bool {
        match self {
            Self::Paired { .. } => false,
            #[cfg(unix)]
            Self::Local(_) | Self::Node(_) => true,
        }
    }

    /// Its label, or for the server or the node of this machine, what names
    /// that.
    pub(super) fn name(&self) -> &str {
        match self {
            Self::Paired { label, .. } => label,
            #[cfg(unix)]
            Self::Local(_) => LOCAL_HUB,
            #[cfg(unix)]
            Self::Node(_) => NODE_HUB,
        }
    }

    /// Whether it is the node of the TUI's state, which the user never
    /// selected, so nothing about it reaches the user.
    pub(super) fn is_node(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::Node(_) => true,
            _ => false,
        }
    }

    /// How long to wait before dialing again after a try that started at
    /// `tried_at`, at `now`: the node of the state at most once every
    /// [`NODE_LOOK_EVERY`], any other hub after `backoff`.
    fn retry_wait(&self, backoff: &mut Backoff, tried_at: Instant, now: Instant) -> Duration {
        if self.is_node() {
            (tried_at + NODE_LOOK_EVERY).saturating_duration_since(now)
        } else {
            backoff.next_wait()
        }
    }
}

impl fmt::Display for Hub {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Paired { label, .. } => write!(formatter, "hub {label}"),
            #[cfg(unix)]
            Self::Local(_) => formatter.write_str(LOCAL_HUB),
            #[cfg(unix)]
            Self::Node(_) => formatter.write_str(NODE_HUB),
        }
    }
}

/// How a node's link to one hub ended for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HubEnd {
    /// The node stopped.
    Stopped,
    /// The hub told the node it revoked it, and the node noted so.
    Revoked,
    /// The hub told the node it removed it, and the node noted so.
    Removed,
    /// `caudra link remove` took the hub's pin away.
    Forgotten,
}

impl HubEnd {
    /// How a link to the hub `pin` names, which no longer allows one, ended.
    fn of(pin: &HubPin) -> Self {
        if pin.revoked_at.is_none() && pin.removed_at.is_some() {
            Self::Removed
        } else {
            Self::Revoked
        }
    }
}

/// [`enroll`], where a hub new to this node does not manage it.
#[cfg(test)]
pub(crate) async fn pair(
    store: &LinkStore,
    invitation: &Invitation,
    label: &str,
) -> Result<HubPin, LinkError> {
    enroll(store, invitation, label, Management::Operational).await
}

/// Pairs with the hub `invitation` names over its WebSocket, and answers
/// the pin saved, labelled `label`. A connect address that no HTTP proxy
/// carries gets the tries [`in_turn`] makes, one after another, so a node
/// that pairs once, as `caudra link pair` does with a store of its own,
/// still gives each transport a whole try; the address's shared cycle of
/// tries alone is left as it was. Any other address gets one try. Over
/// open UDP, an offline hub fails all three tries within about a round
/// trip each. Behind silently dropped UDP, it takes the raced try's
/// refusal grace, about 1.5 s, the whole connect deadline of the try QUIC
/// has alone, 10 s, and a round trip for the try TCP has alone, and still
/// answers the relay's refusal: a refusal over TCP leaves the other tries,
/// as QUIC may need longer than the grace to open. A hub that neither
/// transport completes a handshake with takes up to three connect
/// deadlines. The link the handshake opened ends here: the node links
/// again with the pin. A hub new to this node enrolls as `management`
/// asks, except that it manages the node only when no other hub does. A
/// hub paired before keeps what it had.
pub(crate) async fn enroll(
    store: &LinkStore,
    invitation: &Invitation,
    label: &str,
    management: Management,
) -> Result<HubPin, LinkError> {
    let address = HubAddress {
        url: invitation.dial_address().to_string(),
        kind: invitation.kind().clone(),
    };
    let enrolling = Enrolling { store, management };
    let pairing = |frames| Session::pair(frames, &store.identity, invitation, &enrolling, now_ms());
    let races = quic::races(invitation.dial_address(), invitation.kind());
    let linked = in_turn(races, |cycle| linked(store, &address, cycle, &pairing)).await?;
    let id = linked.session.peer_identity().node_id().to_string();
    linked.session.close().await;
    if let Some(endpoint) = linked.endpoint {
        quic::wind_down(endpoint.endpoint).await;
    }
    let mut pin = store
        .load_pin(&id)
        .await?
        .ok_or(LinkError::Authentication)?;
    label.clone_into(&mut pin.label);
    let pins = Arc::clone(&store.pins);
    blocking(move || when_unlocked(|| pins.trust()?.save(&pin)).map(|()| pin)).await?
}

/// What a node needs to link to its hubs, shared by each hub it dials.
pub(crate) struct Dialer {
    pub store: Arc<LinkStore>,
    pub hello: Hello,
    pub policy: LiveNodePolicy,
    pub activity: LinkActivity,
    /// What it serves each hub, made anew for every link.
    pub served: Box<dyn Fn() -> Served + Send + Sync>,
    /// How its messaging sessions, and a node's TUIs, reach the hub that
    /// holds their mail.
    pub mail: Option<Arc<NodeMail>>,
    /// How it keeps the global memory collections its machine accepted in
    /// step with each paired hub.
    pub memory: Option<NodeMemory>,
    pub stop: CancellationToken,
}

/// A link a handshake proved, what carries it if to a connect address, the
/// endpoint of the QUIC connection that carries it, and the IP address it
/// dialed, when its address named one.
pub(super) struct Linked<S = Session> {
    pub(super) session: S,
    path: LinkPath,
    transport: Option<LinkTransport>,
    endpoint: Option<LinkEndpoint>,
    ip: Option<IpAddr>,
}

/// A link started over a proven session, its driver running.
struct Live {
    link: Link,
    driven: JoinHandle<Result<(), LinkError>>,
    hub_identity: PublicIdentity,
    path: LinkPath,
    /// What carries it, known only for a link to a connect address.
    transport: Option<LinkTransport>,
    /// The endpoint its QUIC connection sends from, if it runs over QUIC.
    endpoint: Option<LinkEndpoint>,
    /// The IP address it dialed, when its address named one.
    ip: Option<IpAddr>,
    /// Notes it as the link open to its hub, once a move made it so.
    opened: Option<Opened>,
    /// What its hello told of the hub's management of the node.
    standing: Standing,
    /// When the pin it linked under was paired, as read once it linked.
    paired_at: Option<u64>,
}

/// How a node stands toward a hub, as it tells the hub: managed by it, in
/// which tenure, managed by another hub (`Operational`), or managed by none
/// (`OptedOut`), so the hub tells its owner which one.
#[derive(Clone, Debug, Default, PartialEq)]
struct Standing {
    management: Management,
    tenure: Option<Locator>,
}

impl Standing {
    /// How the node stands toward the hub `pin` names while `managing`,
    /// the hub that manages it now with its enrollment, does.
    fn toward(pin: &HubPin, managing: Option<(String, Enrollment)>) -> Self {
        match managing {
            Some((hub, enrollment)) if hub == pin.identity.node_id().to_string() => Self {
                management: Management::Managing,
                tenure: Some(enrollment.tenure().clone()),
            },
            Some(_) => Self::default(),
            None => Self {
                management: Management::OptedOut,
                tenure: None,
            },
        }
    }
}

/// How serving a link ended.
enum Serving {
    /// The link ended, for good when it says how.
    Ended(Option<HubEnd>),
    /// A probe proved another link to the hub, which took the old one's place.
    Moved(Box<Live>),
}

/// One try at linking, and what it came to.
pub(super) enum Tried {
    /// Linked across a path, over a network transport if to a connect
    /// address.
    Linked(Box<Linked>),
    /// The hub's pin went, no longer allows a link, or the hub said it
    /// revoked the node.
    Ended(HubEnd),
    /// The transport did not connect, the hub answered it over HTTP, the
    /// node could not read or write its pin for now, or the handshake
    /// failed, as a restart, a network fault, or a hub that does not know
    /// the node makes it fail.
    Unreachable(LinkError),
}

impl Dialer {
    /// Links to `hub` until the node stops, the hub's pin goes, or the hub
    /// tells it that it revoked the node, dialing again with backoff each
    /// time the link drops or a handshake fails. Nothing the link carried is
    /// sent again: each channel ends with it. Fails only when the node's
    /// link storage refuses.
    pub(crate) async fn link(self: Arc<Self>, hub: Hub) -> Result<HubEnd, LinkError> {
        let mut backoff = Backoff::default();
        let mut epoch = 0;
        let mut told = None;
        loop {
            tokio::select! {
                () = self.policy.enabled() => {},
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
            }
            let admitted = self.policy.snapshot().revision;
            self.activity.phase(&hub, LinkPhase::Connecting);
            let tried_at = Instant::now();
            let tried = tokio::select! {
                tried = dial(&self.store, &hub) => tried?,
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
                () = self.policy.disabled_since(admitted) => continue,
            };
            match tried {
                Tried::Ended(end) => return Ok(self.ended(end).await),
                Tried::Linked(linked) => {
                    self.activity.connected(&hub, linked.path, linked.transport);
                    let linked_at = Instant::now();
                    told = None;
                    epoch += 1;
                    self.tell_link(format_args!("{LINKED_LINE} {hub}"));
                    let (standing, paired_at) = self.standing(&hub).await;
                    let mut live = self.start(&hub, *linked, epoch, standing, paired_at);
                    let mut end = None;
                    while let Some(serving) = live.take() {
                        match self.serve(&hub, serving, &mut epoch, admitted).await? {
                            Serving::Ended(ended) => end = ended,
                            Serving::Moved(moved) => {
                                self.activity.connected(&hub, moved.path, moved.transport);
                                live = Some(*moved);
                            }
                        }
                    }
                    if let Some(end) = end {
                        return Ok(self.ended(end).await);
                    }
                    backoff.after_link(linked_at.elapsed());
                    self.activity.phase(&hub, LinkPhase::Connecting);
                    if !self.policy.snapshot().enabled {
                        continue;
                    }
                    self.tell_link(format_args!("{LOST_LINE} {hub}, {DIALING_AGAIN}"));
                }
                Tried::Unreachable(error) => {
                    if let LinkError::Refused { status, said } = &error
                        && !hub.is_node()
                    {
                        tracing::warn!(%hub, status, said, "a hub answered without linking");
                        let line = format!("{error}, {DIALING_AGAIN}");
                        if told.as_ref() != Some(&line) {
                            self.tell(format_args!("{hub}: {line}"));
                            told = Some(line);
                        }
                    } else {
                        tracing::debug!(%hub, %error, "could not reach a hub");
                    }
                }
            }
            tokio::select! {
                () = time::sleep(hub.retry_wait(&mut backoff, tried_at, Instant::now())) => {}
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
                () = self.policy.disabled_since(admitted) => {},
            }
        }
    }

    /// What this process serves `hub` over a link: Moves only to a hub of
    /// its own state, and the sessions of its TUIs only to a paired hub.
    pub(super) fn served_to(&self, hub: &Hub) -> Served {
        let mut served = (self.served)();
        if !hub.shares_state() {
            served.moves.releases = None;
        }
        if !matches!(hub, Hub::Paired { .. }) {
            served.relayed = None;
        }
        served
    }

    /// `end`, once the node emptied its hub-managed library unless the hub
    /// that wrote it still manages it, as a removal or a revocation ends
    /// that, and told that which hub manages it may have changed, as
    /// another process may have forgotten the hub.
    async fn ended(&self, end: HubEnd) -> HubEnd {
        if !matches!(end, HubEnd::Stopped) {
            let store = Arc::clone(&self.store);
            if let Ok(Err(error)) = blocking(move || settle_library(&store)).await {
                tracing::warn!(%error, "could not read which hub manages this node to empty its hub-managed library");
            }
            self.store.management_changed();
        }
        end
    }

    /// Tells that a link came up or dropped, which the hub rows of a node's
    /// block on a terminal show instead.
    fn tell_link(&self, line: fmt::Arguments<'_>) {
        if io::stdout().is_terminal() {
            tracing::info!(message = %line, "link state changed");
        } else {
            self.tell(line);
        }
    }

    fn tell(&self, line: fmt::Arguments<'_>) {
        if self.hello.process_kind == ProcessKind::Headless {
            print_line(line);
        } else {
            tracing::info!(message = %line, "link state changed");
        }
    }

    /// Whether this node lets `hub` manage it, and in which tenure, as its
    /// pins say now, and when its pin was paired. A hub of the node's own
    /// state has no pin, and the hub never asks it.
    async fn standing(&self, hub: &Hub) -> (Standing, Option<u64>) {
        let id = match hub {
            Hub::Paired { id, .. } => id,
            #[cfg(unix)]
            Hub::Local(_) | Hub::Node(_) => return (Standing::default(), None),
        };
        match self.store.standing(id).await {
            Ok(Some((pin, standing))) => (standing, Some(pin.created_at)),
            Ok(None) => (Standing::default(), None),
            Err(error) => {
                tracing::debug!(%hub, %error, "could not read whether a hub manages this node");
                (Standing::default(), None)
            }
        }
    }

    /// Starts link `epoch` to `hub` over the session of `linked`, its hello
    /// telling `standing`, under the pin paired at `paired_at`. `None` when
    /// it did not start.
    fn start(
        &self,
        hub: &Hub,
        linked: Linked,
        epoch: u64,
        standing: Standing,
        paired_at: Option<u64>,
    ) -> Option<Live> {
        let Linked {
            session,
            path,
            transport,
            endpoint,
            ip,
        } = linked;
        let hub_identity = session.peer_identity().clone();
        let admit: fn(&OpenHeader) -> Result<(), LinkError> = if hub.is_node() {
            admit_from_node
        } else {
            admit_from_hub
        };
        let options = LinkOptions {
            addresses: Vec::new(),
            hello: Hello {
                policy: self.policy.snapshot().wire(),
                management: standing.management,
                tenure: standing.tenure.clone(),
                ..self.hello.clone()
            },
            link_epoch: Counter(epoch),
            authorize: Arc::new(admit),
        };
        match Link::start(session, options) {
            Ok((link, driver)) => Some(Live {
                link,
                driven: tokio::spawn(driver),
                hub_identity,
                path,
                transport,
                endpoint,
                ip,
                opened: None,
                standing,
                paired_at,
            }),
            Err(error) => {
                tracing::warn!(%hub, %error, "a link to a hub did not start");
                None
            }
        }
    }

    /// Serves `hub` over `live` until the link drops, until the node stops,
    /// the hub's pin goes, or the hub closes the link because it revoked the
    /// node, or until a probe moved the link off a connect address or off TCP
    /// to a nearby address. `epoch` counts the links to `hub`, the one a
    /// move starts too.
    async fn serve(
        &self,
        hub: &Hub,
        live: Live,
        epoch: &mut u64,
        admitted: Counter,
    ) -> Result<Serving, LinkError> {
        let Live {
            link,
            mut driven,
            hub_identity,
            path,
            transport,
            endpoint,
            ip,
            opened,
            standing,
            paired_at,
        } = live;
        let _opened = opened.unwrap_or_else(|| self.activity.linked(hub, link.clone()));
        let mailing = self
            .mail
            .as_ref()
            .filter(|_| {
                self.policy
                    .snapshot()
                    .policy
                    .services
                    .contains(&LinkService::Mail)
            })
            .map(|mail| mail.open(hub, &link, self.hello.instance.to_string()));
        let syncing = self.memory.as_ref().and_then(|memory| {
            memory.open(hub, &link, self.hello.instance.to_string(), &self.policy)
        });
        let served = self.served_to(hub);
        let mut serving = tokio::spawn({
            let link = link.clone();
            let policy = self.policy.clone();
            let activity = (self.activity.clone(), hub.clone());
            let pins = matches!(hub, Hub::Paired { .. }).then(|| Arc::clone(&self.store));
            let through_node = hub.is_node().then(|| Arc::clone(self.store.hub_leases()));
            async move {
                serve_link(
                    link,
                    &hub_identity,
                    served,
                    Some((policy, admitted)),
                    Some(activity),
                    pins,
                    through_node,
                )
                .await
            }
        });
        let probing = match hub {
            Hub::Paired { id, .. } => {
                Probing::of(path, transport, ip).map(|probing| (id.as_str(), probing))
            }
            #[cfg(unix)]
            Hub::Local(_) | Hub::Node(_) => None,
        };
        let punching = endpoint
            .as_ref()
            .filter(|_| {
                transport == Some(LinkTransport::Quic)
                    && matches!(probing, Some((_, Probing::Relay)))
            })
            .map(|endpoint| (&link, endpoint));
        let mut punches = if punching.is_some() {
            MAX_PUNCH_ROUNDS
        } else {
            0
        };
        let mut schedule = ProbeSchedule::new(self.store.first_probe);
        let end = loop {
            tokio::select! {
                ended = &mut driven => break match (ended, hub) {
                    (Ok(Err(LinkError::Closed(code @ (CloseCode::Revoked | CloseCode::Removed)))), Hub::Paired { id, .. }) => {
                        ended_by(&self.store, id, &code, paired_at).await.map(|end| Serving::Ended(Some(end)))
                    }
                    _ => Ok(Serving::Ended(None)),
                },
                () = self.stop.cancelled() => break Ok(Serving::Ended(Some(HubEnd::Stopped))),
                removed = self.removed(hub, &link, standing.clone()) => break removed.map(|end| Serving::Ended(Some(end))),
                served = &mut serving => {
                    if matches!(served, Ok(CloseCode::LinkDisabled)) {
                        link.control().send(Message::Unlink {
                            op_id: random_id()?,
                            reason: CloseCode::LinkDisabled.websocket_reason().to_owned(),
                        })?;
                        let _ = time::timeout(HANDSHAKE_DEADLINE, &mut driven).await;
                    }
                    break Ok(Serving::Ended(None));
                },
                proven = self.probed(probing.as_ref(), &mut schedule, punching, &mut punches) => {
                    if let Some(moved) = self.switch(hub, proven, *epoch + 1, &mut driven).await {
                        *epoch += 1;
                        break Ok(Serving::Moved(Box::new(moved)));
                    }
                    schedule.failed();
                },
            }
        };
        if !driven.is_finished() {
            link.close(CloseCode::Normal);
            let _ = driven.await;
        }
        serving.abort();
        drop(mailing);
        if let Some(syncing) = syncing {
            syncing.abort();
        }
        end
    }

    /// A link to paired hub `id` that a probe from a link `probing` runs
    /// over proved as `schedule` says, and the target, punching over
    /// `punching`, the link and the endpoint it sends from, while `punches`
    /// has rounds left. Without `probing`, as for a link that probes for
    /// nothing, it never resolves.
    async fn probed(
        &self,
        probing: Option<&(&str, Probing)>,
        schedule: &mut ProbeSchedule,
        punching: Option<(&Link, &LinkEndpoint)>,
        punches: &mut u32,
    ) -> (Linked, Target) {
        let Some((id, probing)) = probing else {
            return std::future::pending().await;
        };
        let (store, id) = (&self.store, *id);
        probe::probe(
            store,
            id,
            probing,
            schedule,
            punches,
            caudra_config::proxy_route,
            |target| async move {
                let handshake =
                    |frames| Session::reconnect(frames, &store.identity, &**store, id, now_ms());
                match target {
                    Target::Listed(address) => {
                        linked(store, &address, Cycle::Shared, handshake).await
                    }
                    Target::Direct { url, address } => {
                        linked_direct(store, &url, address, LinkPath::Direct, handshake).await
                    }
                    Target::Nearby { url, address, path } => {
                        linked_direct(store, &url, address, path, handshake).await
                    }
                    Target::Punch { url, relay } => match punching {
                        Some(punching) => {
                            linked_punched(store, (&url, &relay), punching, handshake).await
                        }
                        None => Err(LinkError::Protocol(HUB_DOES_NOT_PUNCH)),
                    },
                }
            },
        )
        .await
    }

    /// Moves the link to `hub` onto `proven`, the link a probe proved at a
    /// target: starts it as link `epoch` and, once the hub took its hello,
    /// notes it as the link open to `hub`, keeps a listed address as the one
    /// to dial first, and waits for the hub to close `old`, as it does the
    /// link a process had before. Make before break, so the hub never sees the
    /// process gone and never marks its sessions offline. `None` when the
    /// new link did not start, which leaves `old` as it was.
    async fn switch(
        &self,
        hub: &Hub,
        (proven, target): (Linked, Target),
        epoch: u64,
        old: &mut JoinHandle<Result<(), LinkError>>,
    ) -> Option<Live> {
        let (standing, paired_at) = self.standing(hub).await;
        let mut live = self.start(hub, proven, epoch, standing, paired_at)?;
        let ready = tokio::select! {
            ready = time::timeout(HANDSHAKE_DEADLINE, live.link.ready()) => {
                ready.unwrap_or(Err(LinkError::Timeout)).map(drop)
            }
            () = self.stop.cancelled() => Err(LinkError::Closed(CloseCode::Normal)),
        };
        if let Err(error) = ready {
            tracing::debug!(%hub, ?target, %error, "a probed link to a hub did not start");
            live.link.close(CloseCode::Normal);
            let _ = live.driven.await;
            return None;
        }
        live.opened = Some(self.activity.linked(hub, live.link.clone()));
        tracing::info!(
            %hub,
            ?target,
            path = live.path.label(),
            transport = live.transport.unwrap_or(LinkTransport::Tcp).label(),
            "a probe moved a link to a hub"
        );
        if let (Hub::Paired { id, .. }, Target::Listed(address)) = (hub, target)
            && let Err(error) = dial_first(&self.store, id, address).await
        {
            tracing::warn!(%hub, %error, "could not keep the address a probe linked at");
        }
        tokio::select! {
            superseded = time::timeout(HANDSHAKE_DEADLINE, old) => {
                if superseded.is_err() {
                    tracing::debug!(%hub, "the hub kept the link a probe replaced open");
                }
            }
            () = self.stop.cancelled() => {}
        }
        Some(live)
    }

    /// Resolves once `hub`'s pin went or no longer allows a link, telling
    /// the hub over `link` each time the pins change whether it manages
    /// this node, or in which tenure, from `told`. A hub of the node's own
    /// state has no pin, so it never resolves. Fails only when the node's
    /// link storage refuses.
    async fn removed(
        &self,
        hub: &Hub,
        link: &Link,
        mut told: Standing,
    ) -> Result<HubEnd, LinkError> {
        let id = match hub {
            Hub::Paired { id, .. } => id,
            #[cfg(unix)]
            Hub::Local(_) | Hub::Node(_) => return std::future::pending().await,
        };
        let mut reads = time::interval(PINS_READ_EVERY);
        loop {
            reads.tick().await;
            let leases = Arc::clone(self.store.hub_leases());
            if leases.keeps_any() {
                let _ = blocking(move || leases.recheck_management()).await;
            }
            match self.store.standing(id).await {
                Ok(Some((pin, standing))) if pin.authorize(now_ms()).is_ok() => {
                    if standing == told {
                        continue;
                    }
                    let message = Message::Management {
                        management: standing.management,
                        tenure: standing.tenure.clone(),
                    };
                    match link.control().send(message) {
                        Ok(()) => told = standing,
                        Err(error) => {
                            tracing::debug!(%hub, %error, "could not tell a hub whether it manages this node");
                        }
                    }
                    self.store.management_changed();
                }
                Ok(Some((pin, _))) => return Ok(HubEnd::of(&pin)),
                Ok(None) => return Ok(HubEnd::Forgotten),
                Err(error) if error.is_storage_refusal() => return Err(error),
                Err(error) => tracing::debug!(%hub, %error, "could not read a hub's pin"),
            }
        }
    }

    /// Keeps a local-control link to the server whose socket is at `path`,
    /// which shares this process's state, while no normal link to it may
    /// open: always, unless `normal` says the process links to it, and then
    /// while linking is off. Dials again with backoff while no server
    /// answers, and never starts one.
    #[cfg(unix)]
    pub(crate) async fn control(self: Arc<Self>, path: PathBuf, normal: bool) {
        let resumed = || async {
            if normal {
                self.policy.enabled().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let mut backoff = Backoff::default();
        let mut epoch = 0;
        loop {
            if normal {
                tokio::select! {
                    () = self.policy.disabled() => {}
                    () = self.stop.cancelled() => return,
                }
            }
            epoch += 1;
            let linked = tokio::select! {
                linked = self.serve_control(&path, epoch) => linked,
                () = self.stop.cancelled() => return,
                () = resumed() => continue,
            };
            if linked {
                backoff = Backoff::default();
            }
            tokio::select! {
                () = time::sleep(backoff.next_wait()) => {}
                () = self.stop.cancelled() => return,
                () = resumed() => {}
            }
        }
    }

    /// Links to the server at `path` once over a local-control link, and
    /// serves it until the link ends. Whether it linked.
    #[cfg(unix)]
    async fn serve_control(&self, path: &Path, epoch: u64) -> bool {
        let session = match socket::dial(path).await {
            Ok(frames) => Session::local(frames, &self.store.identity, true).await,
            Err(error) => Err(error),
        };
        let session = match session {
            Ok(session) => session,
            Err(error) => {
                tracing::debug!(%error, "no server of this state took a local-control link");
                return false;
            }
        };
        let options = LinkOptions {
            addresses: Vec::new(),
            hello: Hello {
                policy: Policy {
                    services: BTreeSet::from([LOCAL_CONTROL_SERVICE.to_owned()]),
                    ..Policy::default()
                },
                ..self.hello.clone()
            },
            link_epoch: Counter(epoch),
            authorize: Arc::new(|_| Err(LinkError::Closed(CloseCode::PolicyDenied))),
        };
        let (link, driver) = match Link::start(session, options) {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(%error, "a local-control link did not start");
                return false;
            }
        };
        let mut driven = tokio::spawn(driver);
        let served = self.served_to(&Hub::Local(path.to_owned()));
        tokio::select! {
            _ = &mut driven => {}
            error = serve_control(&link, &served) => {
                tracing::debug!(%error, "stopped serving a local-control link");
            }
        }
        if !driven.is_finished() {
            link.close(CloseCode::Normal);
            let _ = driven.await;
        }
        true
    }
}

/// Dials `hub` once, the server of this state over its socket only once that
/// server proves it runs as this user. Fails only when the node's link
/// storage refuses.
pub(super) async fn dial(store: &Arc<LinkStore>, hub: &Hub) -> Result<Tried, LinkError> {
    match hub {
        Hub::Paired { id, .. } => dial_paired(store, id).await,
        #[cfg(unix)]
        Hub::Local(path) => dial_local(store, path, hub).await,
        #[cfg(unix)]
        Hub::Node(state_dir) => match read_node_record(state_dir) {
            Ok(Some(record)) => dial_local(store, &record.socket, hub).await,
            Ok(None) => unreachable(LinkError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                NO_NODE,
            ))),
            Err(error) => unreachable(LinkError::Io(io::Error::other(error))),
        },
    }
}

/// Dials the process of this state whose socket is at `path` once, over a
/// link of the state's own key, once it proves it runs as this user.
#[cfg(unix)]
async fn dial_local(store: &LinkStore, path: &Path, hub: &Hub) -> Result<Tried, LinkError> {
    let session = match socket::dial(path).await {
        Ok(frames) => Session::local(frames, &store.identity, true).await,
        Err(error) => return unreachable(error),
    };
    handshaken(
        session.map(|session| Linked {
            session,
            path: LinkPath::Local,
            transport: None,
            endpoint: None,
            ip: None,
        }),
        hub,
    )
}

/// Dials paired hub `id` once, at each address it has in turn until one
/// takes the handshake, and keeps that address as the one to dial first.
/// Fails only when the node's link storage refuses.
pub(super) async fn dial_paired(store: &Arc<LinkStore>, id: &str) -> Result<Tried, LinkError> {
    let pin = match store.load_pin(id).await {
        Ok(Some(pin)) => pin,
        Ok(None) => return Ok(Tried::Ended(HubEnd::Forgotten)),
        Err(error) => return unreachable(error),
    };
    if pin.authorize(now_ms()).is_err() {
        return Ok(Tried::Ended(HubEnd::of(&pin)));
    }
    let mut result = Err(LinkError::Closed(CloseCode::LinkLost));
    for address in dial_order(&pin) {
        result = linked(store, &address, Cycle::Shared, |frames| {
            Session::reconnect(frames, &store.identity, &**store, id, now_ms())
        })
        .await;
        match &result {
            Ok(_) => match dial_first(store, id, address).await {
                Ok(true) => break,
                Ok(false) => return Ok(Tried::Ended(HubEnd::Forgotten)),
                Err(error) => return unreachable(error),
            },
            Err(error) if ends_the_dial(error) => break,
            Err(_) => {}
        }
    }
    match result {
        Err(LinkError::Closed(code @ (CloseCode::Revoked | CloseCode::Removed))) => {
            ended_by(store, id, &code, Some(pin.created_at))
                .await
                .map(Tried::Ended)
        }
        result => handshaken(
            result,
            &Hub::Paired {
                id: id.to_owned(),
                label: pin.label,
            },
        ),
    }
}

/// Keeps `address` as the one to dial paired hub `id` at first. False when
/// the hub's pin went.
async fn dial_first(store: &LinkStore, id: &str, address: HubAddress) -> Result<bool, LinkError> {
    let Some(mut current) = store.load_pin(id).await? else {
        return Ok(false);
    };
    if current.url != address.url || current.url_kind != address.kind {
        current.url = address.url;
        current.url_kind = address.kind;
        store.save_pin(&current).await?;
    }
    Ok(true)
}

/// Whether `error` ends a dial rather than leaving the next address or
/// transport to try: the node's own storage refused, or the hub said it
/// revoked or removed the node.
fn ends_the_dial(error: &LinkError) -> bool {
    error.is_storage_refusal()
        || matches!(
            error,
            LinkError::Closed(CloseCode::Revoked | CloseCode::Removed)
        )
}

/// Whether `error` ends a pairing rather than leaving it another try: it
/// ends any dial, or the invitation or the hub's proof decided it. A hub
/// that refused an invitation it never issued, or one already used or
/// expired, only ends the socket, which says no more than a lost link.
fn ends_the_pairing(error: &LinkError) -> bool {
    ends_the_dial(error)
        || matches!(
            error,
            LinkError::Invitation
                | LinkError::Authentication
                | LinkError::Closed(CloseCode::PolicyDenied)
        )
}

/// What ends a try in `cycle` at once, with no TCP redial after a handshake
/// over QUIC: [`ends_the_pairing`] in a pairing's, [`ends_the_dial`] in the
/// address's own.
fn ends_a_try_in(cycle: Cycle) -> fn(&LinkError) -> bool {
    match cycle {
        Cycle::Shared => ends_the_dial,
        Cycle::Pairing(_) => ends_the_pairing,
    }
}

/// What `attempt` links in the [`Cycle`] of a pairing, tried one after
/// another, never alongside, so an invitation is never redeemed twice at
/// once: raced, then QUIC alone, then TCP alone, as [`quic::alone_after`]
/// says, each within its own connect deadline, until one links or fails as
/// [`ends_the_pairing`] says. An address whose transports do not `race`
/// gets the first try only. When all fail, the most telling of their
/// errors.
async fn in_turn<T, F>(races: bool, mut attempt: impl FnMut(Cycle) -> F) -> Result<T, LinkError>
where
    F: Future<Output = Result<T, LinkError>>,
{
    let (mut alone, mut failed) = (None, None);
    loop {
        let error = match attempt(Cycle::Pairing(alone)).await {
            Err(error) if !ends_the_pairing(&error) => error,
            ended => return ended,
        };
        tracing::debug!(%error, ?alone, "a pairing try failed");
        let error = match failed {
            Some(earlier) => quic::telling(earlier, error),
            None => error,
        };
        alone = quic::alone_after(alone);
        if !races || alone.is_none() {
            return Err(error);
        }
        failed = Some(error);
    }
}

/// A link to `address` that `handshake` proves, and what carries it there
/// if a connect address, within the store's connect deadline, the try
/// taking its turn in `cycle`. A direct
/// address has no race or second try to add up, so its dial timeout and the
/// handshake's own deadline bound it. A handshake over QUIC that fails
/// other than as [`ends_a_try_in`] `cycle` says runs again over TCP, never
/// alongside, as does one that outlasts its share of the deadline. Once
/// the one over TCP proves the link, TCP stays ahead of QUIC at the address
/// for a spell. A handshake over QUIC in a try that dialed QUIC alone, or
/// in which TCP failed in the race, gets all the deadline has left, and is
/// the try's last chance.
async fn linked<F>(
    store: &LinkStore,
    address: &HubAddress,
    cycle: Cycle,
    handshake: impl Fn(Frames) -> F,
) -> Result<Linked, LinkError>
where
    F: Future<Output = Result<Session, LinkError>>,
{
    linked_through(
        store,
        address,
        handshake,
        ends_a_try_in(cycle),
        |until| store.races.dial(address, cycle, until),
        || Races::dial_tcp(address),
    )
    .await
}

/// [`linked`], with `ends` telling what ends the try at once, `dial`
/// dialing the address within the deadline it gets, and `redial_tcp`
/// dialing it over TCP once a handshake over QUIC failed.
async fn linked_through<S, F, D, R>(
    store: &LinkStore,
    address: &HubAddress,
    handshake: impl Fn(Frames) -> F,
    ends: fn(&LinkError) -> bool,
    dial: impl FnOnce(Instant) -> D,
    redial_tcp: impl FnOnce() -> R,
) -> Result<Linked<S>, LinkError>
where
    F: Future<Output = Result<S, LinkError>>,
    D: Future<Output = Result<Raced<Dialed>, LinkError>>,
    R: Future<Output = Result<Frames, LinkError>>,
{
    let connect = address.kind == AddressKind::Connect;
    let path = LinkPath::of(address);
    let ip = dialed_ip(address);
    let until = Instant::now() + store.connect_deadline;
    let linking = async {
        let dialing = dial(until);
        let Raced { dialed, quic_whole } = if connect {
            dialing.await?
        } else {
            time::timeout(DIRECT_CONNECT_TIMEOUT, dialing)
                .await
                .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)))?
        };
        if dialed.transport != Some(LinkTransport::Quic) {
            let session = handshake(dialed.frames).await?;
            if let Some(transport) = dialed.transport {
                store.races.remember(&address.url, transport);
            }
            return Ok(Linked {
                session,
                path,
                transport: dialed.transport,
                endpoint: dialed.endpoint,
                ip,
            });
        }
        let remaining = until.saturating_duration_since(Instant::now());
        let share = if quic_whole {
            remaining
        } else {
            remaining / QUIC_HANDSHAKE_SHARE
        };
        let over_quic = time::timeout(share, handshake(dialed.frames))
            .await
            .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)));
        let failed = match over_quic {
            Err(error) if !quic_whole && !ends(&error) => error,
            over_quic => {
                let session = over_quic?;
                store.races.remember(&address.url, LinkTransport::Quic);
                return Ok(Linked {
                    session,
                    path,
                    transport: dialed.transport,
                    endpoint: dialed.endpoint,
                    ip,
                });
            }
        };
        tracing::debug!(url = address.url, error = %failed, "a handshake over QUIC failed, dialing over TCP");
        drop(dialed.endpoint);
        let over_tcp = async { handshake(redial_tcp().await?).await };
        let session = over_tcp
            .await
            .map_err(|over_tcp| quic::telling(failed, over_tcp))?;
        store.races.fell_back_to_tcp(&address.url);
        Ok(Linked {
            session,
            path,
            transport: Some(LinkTransport::Tcp),
            endpoint: None,
            ip,
        })
    };
    if !connect {
        return linking.await;
    }
    time::timeout_at(until, linking)
        .await
        .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)))
}

/// A link across `path` over QUIC to a hub's direct endpoint at `at`,
/// which `url` names, that `handshake` proves. The dial gets
/// [`DIRECT_CONNECT_TIMEOUT`], and the handshake its own deadline.
async fn linked_direct<F>(
    store: &LinkStore,
    url: &Url,
    at: SocketAddr,
    path: LinkPath,
    handshake: impl FnOnce(Frames) -> F,
) -> Result<Linked, LinkError>
where
    F: Future<Output = Result<Session, LinkError>>,
{
    linked_from(store.races.endpoint()?, url, at, path, handshake).await
}

/// A link across `path` over QUIC from `endpoint` to a hub's direct
/// endpoint at `at`, which `url` names in TLS, checked as a dial to the
/// connect address is, and in the request, that `handshake` proves. The
/// dial gets [`DIRECT_CONNECT_TIMEOUT`], and the handshake its own
/// deadline.
async fn linked_from<F>(
    endpoint: LinkEndpoint,
    url: &Url,
    at: SocketAddr,
    path: LinkPath,
    handshake: impl FnOnce(Frames) -> F,
) -> Result<Linked, LinkError>
where
    F: Future<Output = Result<Session, LinkError>>,
{
    let frames = time::timeout(
        DIRECT_CONNECT_TIMEOUT,
        quic::dial_at(url, &[at], &QuicHandshake::default(), &endpoint),
    )
    .await
    .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)))?;
    Ok(Linked {
        session: handshake(frames).await?,
        path,
        transport: Some(LinkTransport::Quic),
        endpoint: Some(endpoint),
        ip: Some(at.ip()),
    })
}

/// [`linked_from`] the endpoint of `link`, the link through the relay, to
/// the candidate of a hub's direct endpoint, which `url` names, that a punch
/// round the hub offered over `link` got through to: the hub's NAT then
/// takes the dial from the mapping the punch opened. The round first
/// gathers at `relay`, the connect address `link` went through, in each
/// family, and punches only toward candidates in a family it reached.
async fn linked_punched<F>(
    store: &LinkStore,
    (url, relay): (&Url, &Url),
    (link, endpoint): (&Link, &LinkEndpoint),
    handshake: impl FnOnce(Frames) -> F,
) -> Result<Linked, LinkError>
where
    F: Future<Output = Result<Session, LinkError>>,
{
    if !link
        .ready()
        .await?
        .selected
        .features
        .contains(PUNCH_FEATURE)
    {
        return Err(LinkError::Protocol(HUB_DOES_NOT_PUNCH));
    }
    let round = getrandom::u64().map_err(io::Error::other)?;
    let (Some(mut offered), Some(mut heard)) = (
        store.direct_offers.await_punch(round),
        endpoint.puncher.listen(round),
    ) else {
        return Err(LinkError::Protocol(ROUND_TAKEN));
    };
    let local = endpoint
        .endpoint
        .local_addr()
        .into_iter()
        .filter(|address| !address.ip().is_unspecified())
        .collect();
    let gathered = quic::gather(relay, round, endpoint).await;
    link.control().send(Message::PunchRequest {
        round: Counter(round),
        local,
    })?;
    let offer = time::timeout(DIRECT_CONNECT_TIMEOUT, offered.offer())
        .await
        .map_err(|_| LinkError::Timeout)??;
    let candidates = offer
        .candidates
        .iter()
        .map(|candidate| candidate.address)
        .collect();
    let targets = punchable(
        candidates,
        offer.seen.into_iter().fold(gathered, Families::with),
    );
    tracing::info!(round, ?targets, "punching toward a hub's direct endpoint");
    let mut through = None;
    punch(
        &endpoint.puncher,
        &mut heard,
        &PunchKey::new(offer.key.bytes()),
        PunchRole::Dialer,
        &targets,
        PUNCH_WITHIN + Duration::from_millis(offer.in_ms.0).min(PUNCH_WITHIN),
        |from| {
            through = Some(from);
            ControlFlow::Break(())
        },
    )
    .await;
    let Some(at) = through else {
        tracing::info!(
            round,
            ?targets,
            "no punch to a hub's direct endpoint got through"
        );
        return Err(LinkError::Timeout);
    };
    tracing::info!(round, %at, "a punch got through to a hub's direct endpoint");
    linked_from(endpoint.clone(), url, at, LinkPath::Direct, handshake).await
}

/// The candidates of `offered` in `families`, those the node reached the
/// relay over, or all of them when it learned of none: a punch toward
/// another family leaves by no route.
fn punchable(offered: Vec<SocketAddr>, families: Families) -> Vec<SocketAddr> {
    if families.is_empty() {
        return offered;
    }
    offered
        .into_iter()
        .filter(|candidate| families.holds(*candidate))
        .collect()
}

/// The IP address `address` names, `None` for a name.
fn dialed_ip(address: &HubAddress) -> Option<IpAddr> {
    match Url::parse(&address.url).ok()?.host()? {
        Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
        Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
        Host::Domain(_) => None,
    }
}

/// What a handshake with `hub` came to.
fn handshaken(linked: Result<Linked, LinkError>, hub: &Hub) -> Result<Tried, LinkError> {
    match linked {
        Ok(linked) => Ok(Tried::Linked(Box::new(linked))),
        Err(error) if error.is_storage_refusal() => Err(error),
        Err(error) => {
            tracing::debug!(%hub, %error, "a hub dropped the handshake");
            Ok(Tried::Unreachable(error))
        }
    }
}

/// Notes here, off the runtime's workers, that hub `id` revoked or removed
/// this node, as `code` says, so the node no longer dials it and `caudra
/// link status` says so. `paired_at` names the pairing the ended link used.
/// Fails only when the node's link storage refuses: the link ends either
/// way.
async fn ended_by(
    store: &Arc<LinkStore>,
    id: &str,
    code: &CloseCode,
    paired_at: Option<u64>,
) -> Result<HubEnd, LinkError> {
    let (store, hub, told) = (Arc::clone(store), id.to_owned(), code.clone());
    match blocking(move || store.note_ended(&hub, &told, paired_at))
        .await
        .flatten()
    {
        Err(error) if error.is_storage_refusal() => return Err(error),
        Err(error) => {
            tracing::warn!(hub = id, %error, ?code, "could not note how a hub ended this node's link")
        }
        Ok(()) => {}
    }
    Ok(if *code == CloseCode::Removed {
        HubEnd::Removed
    } else {
        HubEnd::Revoked
    })
}

fn dial_order(pin: &HubPin) -> Vec<HubAddress> {
    let mut addresses = pin.addresses.clone();
    if addresses.is_empty() {
        addresses.push(HubAddress {
            url: pin.url.clone(),
            kind: pin.url_kind.clone(),
        });
    }
    addresses.sort_by_key(|address| {
        if address.url == pin.url {
            0
        } else if address.kind == AddressKind::Connect {
            2
        } else {
            1
        }
    });
    addresses
}

/// `error`, as a try that may succeed later, unless the node's link storage
/// refused, which fails the dial.
fn unreachable(error: LinkError) -> Result<Tried, LinkError> {
    if error.is_storage_refusal() {
        return Err(error);
    }
    Ok(Tried::Unreachable(error))
}

/// Capped exponential backoff with jitter: each ceiling doubles up to
/// [`LAST_RETRY`], and each wait is drawn from the upper half of its
/// ceiling, so nodes that lost a hub together do not dial it together.
pub(super) struct Backoff {
    ceiling: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            ceiling: FIRST_RETRY,
        }
    }
}

impl Backoff {
    pub(super) fn next_wait(&mut self) -> Duration {
        let ceiling = self.ceiling;
        self.ceiling = ceiling.saturating_mul(2).min(LAST_RETRY);
        let half = ceiling / 2;
        let spread = u64::try_from(half.as_millis()).unwrap_or(u64::MAX);
        let jitter = getrandom::u64().map_or(0, |random| random % spread.saturating_add(1));
        half + Duration::from_millis(jitter)
    }

    /// Starts over after a link that `held` [`SETTLED_LINK`] or longer, and
    /// keeps growing after one lost sooner.
    fn after_link(&mut self, held: Duration) {
        if held >= SETTLED_LINK {
            *self = Self::default();
        }
    }
}

/// The node's side of the server's socket on this machine.
#[cfg(unix)]
pub(crate) mod socket {
    use std::path::Path;

    use caudra_link::LinkError;
    use caudra_link::transport::{UnixTransport, VerifiedLocalFrames};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    use crate::link::LINK_PATH;
    use crate::link::api::LINK_PROTOCOL;
    use crate::link::api::local::own_uid;

    const SWITCHING: u16 = 101;
    const HEAD_END: &[u8] = b"\r\n\r\n";
    const CONTENT_LENGTH: &str = "content-length:";
    const MAX_ANSWER: usize = 16 * 1024;
    const NO_UPGRADE: &str = "the server's socket did not switch to link records";

    /// The server's socket at `path`, switched to link records, once the
    /// process at its other end proved it runs as this user.
    pub(crate) async fn dial(path: &Path) -> Result<VerifiedLocalFrames, LinkError> {
        let mut stream = UnixStream::connect(path).await?;
        let request = format!(
            "GET {LINK_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: {LINK_PROTOCOL}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await?;
        let mut head = Vec::new();
        while !head.ends_with(HEAD_END) {
            if head.len() == MAX_ANSWER {
                return Err(LinkError::Protocol(NO_UPGRADE));
            }
            head.push(stream.read_u8().await?);
        }
        let head = String::from_utf8_lossy(&head);
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|status| status.parse().ok())
            .ok_or(LinkError::Protocol(NO_UPGRADE))?;
        if status != SWITCHING {
            return Err(LinkError::Refused {
                status,
                said: answer_body(&head, &mut stream).await?,
            });
        }
        UnixTransport {
            verify_uid: own_uid,
        }
        .local(stream)
        .await
    }

    /// The body of an answer whose `head` was read off `stream`.
    async fn answer_body(head: &str, stream: &mut UnixStream) -> Result<String, LinkError> {
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_at_checked(CONTENT_LENGTH.len())?;
                name.eq_ignore_ascii_case(CONTENT_LENGTH)
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or_default()
            .min(MAX_ANSWER);
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        Ok(String::from_utf8_lossy(&body).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use caudra_h3::Families;

    use super::{
        Backoff, FIRST_RETRY, HubEnd, LAST_RETRY, LinkStore, SETTLED_LINK, Standing, dial_order,
        ended_by, ends_a_try_in, ends_the_dial, in_turn, linked_through, punchable,
    };
    #[cfg(unix)]
    use super::{Hub, NODE_LOOK_EVERY};
    use crate::link::quic::{
        Cycle, Dialed, Lead, LinkEndpoint, LinkTransport, QuicHandshake, Raced,
    };
    use crate::test_server::private_dir;
    use caudra_link::transport::{Frames, memory_pair};
    use caudra_link::{
        AddressKind, CloseCode, HubAddress, HubPin, HubTrust, LinkError, Management, NodeIdentity,
        TrustState,
    };
    #[cfg(unix)]
    use caudra_storage::StateDir;
    use futures_util::future::{self, BoxFuture};
    use futures_util::{FutureExt, SinkExt, StreamExt};
    use hyper::body::Bytes;
    use test_case::test_case;
    use tokio::time;
    #[cfg(unix)]
    use tokio::time::Instant;

    const TRIES: usize = 12;
    const PUBLIC_CANDIDATE: &str = "203.0.113.7:51234";
    const IPV6_CANDIDATE: &str = "[2001:db8:1::22]:41641";
    /// Where the relay saw a node's socket in each family.
    const REACHED_IPV4: &str = "198.51.100.4:40000";
    const REACHED_IPV6: &str = "[2001:db8:2::9]:40000";
    const CONNECT_DEADLINE: Duration = Duration::from_secs(5);
    /// When in a try of [`CONNECT_DEADLINE`] QUIC opens: past what half the
    /// whole deadline would leave a handshake over it.
    const LATE_OPENING: Duration = Duration::from_secs(3);
    /// How long a handshake that proves a link takes: short of the half of
    /// what [`LATE_OPENING`] left that a stalled handshake over QUIC leaves.
    const PROVING: Duration = Duration::from_millis(900);
    /// How long a slow dial over TCP takes: with [`PROVING`], past half of
    /// [`CONNECT_DEADLINE`] and within all of it.
    const DIALING_TCP: Duration = Duration::from_secs(2);
    /// When in a try QUIC opens, once TCP joined the race.
    const OPENING_QUIC: Duration = Duration::from_secs(1);
    /// How long a slow handshake over QUIC that proves a link takes: past
    /// half of what [`OPENING_QUIC`] left of [`CONNECT_DEADLINE`], within
    /// all of it.
    const PROVING_SLOWLY: Duration = Duration::from_secs(3);
    /// How long a quick dial over TCP takes once it joined the race: it
    /// opens before [`OPENING_QUIC_SECOND`].
    const OPENING_TCP_FIRST: Duration = Duration::from_millis(50);
    const OPENING_QUIC_SECOND: Duration = Duration::from_millis(500);
    /// When QUIC opens: past the grace a refusal of TCP leaves a QUIC dial
    /// short of its QUIC handshake.
    const OPENING_QUIC_PAST_GRACE: Duration = Duration::from_secs(2);
    const UNAVAILABLE: u16 = 503;
    const OVER_TCP: &[u8] = b"tcp";
    const OVER_QUIC: &[u8] = b"quic";
    const DIRECT: &str = "ws://192.168.1.2/link";
    const TAILNET: &str = "ws://100.64.0.1/link";
    const CONNECT: &str = "wss://hub.example/link";
    const REMOVED: &str = "ws://192.168.1.3/link";
    const SEEN_HUB: &str = "seen";
    const OTHER_HUB: &str = "other";
    const PAIRED_AGAIN_AT: u64 = 1_000;
    #[cfg(unix)]
    const NODE_STATE: &str = "state";

    fn pin(id: &str) -> HubPin {
        HubPin {
            id: id.to_owned(),
            url: DIRECT.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: id.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Management::Operational,
        }
    }

    #[test_case(DIRECT, false, vec![DIRECT, TAILNET, CONNECT]; "direct_last_good")]
    #[test_case(TAILNET, false, vec![TAILNET, DIRECT, CONNECT]; "tailnet_last_good")]
    #[test_case(CONNECT, false, vec![CONNECT, DIRECT, TAILNET]; "connect_last_good")]
    #[test_case(REMOVED, false, vec![DIRECT, TAILNET, CONNECT]; "removed_last_good_is_not_reintroduced")]
    #[test_case(DIRECT, true, vec![DIRECT]; "old_pin")]
    #[test_case(CONNECT, true, vec![CONNECT]; "withdrawn_only_connect")]
    fn addresses_try_last_good_then_direct_then_connect(
        last_good: &str,
        old: bool,
        expected: Vec<&str>,
    ) {
        let pin = HubPin {
            id: String::new(),
            url: last_good.to_owned(),
            url_kind: if last_good == CONNECT {
                AddressKind::Connect
            } else {
                AddressKind::Direct
            },
            addresses: if old {
                Vec::new()
            } else {
                vec![
                    HubAddress {
                        url: CONNECT.into(),
                        kind: AddressKind::Connect,
                    },
                    HubAddress {
                        url: DIRECT.into(),
                        kind: AddressKind::Direct,
                    },
                    HubAddress {
                        url: TAILNET.into(),
                        kind: AddressKind::Tailnet,
                    },
                ]
            },
            label: String::new(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Default::default(),
        };
        let ordered = dial_order(&pin);
        if old && last_good == CONNECT {
            assert_eq!(ordered[0].kind, AddressKind::Connect);
        }
        assert_eq!(
            ordered
                .iter()
                .map(|address| address.url.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[derive(Clone, Copy)]
    enum Handshake {
        Stalls,
        Fails,
        Proves,
        ProvesSlowly,
    }

    fn handshake(outcome: Handshake) -> BoxFuture<'static, Result<(), LinkError>> {
        match outcome {
            Handshake::Stalls => future::pending().boxed(),
            Handshake::Fails => future::ready(Err(LinkError::Authentication)).boxed(),
            Handshake::Proves => time::sleep(PROVING).map(Ok).boxed(),
            Handshake::ProvesSlowly => time::sleep(PROVING_SLOWLY).map(Ok).boxed(),
        }
    }

    /// How a dial over one transport goes.
    #[derive(Clone, Copy)]
    enum Dial {
        /// Opens after the time it holds, into a handshake that goes as the
        /// [`Handshake`] says.
        Opens(Duration, Handshake),
        /// Fails at once.
        Down,
        /// Is refused at once, as by a hub path that answers 503.
        Refused,
        /// Never opens, as with its packets silently dropped.
        Stalls,
    }

    impl Dial {
        fn handshake(self) -> Handshake {
            match self {
                Self::Opens(_, handshake) => handshake,
                Self::Down | Self::Refused | Self::Stalls => Handshake::Stalls,
            }
        }
    }

    /// How a connect address answers each try, and what reached it.
    struct Answering {
        tcp: Dial,
        quic: Dial,
        tcp_dials: AtomicUsize,
        quic_dials: AtomicUsize,
        /// Handshakes that proved a link: pairings the hub finished.
        proofs: AtomicUsize,
    }

    impl Answering {
        fn new(tcp: Dial, quic: Dial) -> Self {
            Self {
                tcp,
                quic,
                tcp_dials: AtomicUsize::new(0),
                quic_dials: AtomicUsize::new(0),
                proofs: AtomicUsize::new(0),
            }
        }

        /// How many dials over TCP and over QUIC started.
        fn dials(&self) -> (usize, usize) {
            (
                self.tcp_dials.load(Ordering::SeqCst),
                self.quic_dials.load(Ordering::SeqCst),
            )
        }

        async fn dial_tcp(&self) -> Result<Dialed, LinkError> {
            dialed(self.tcp, LinkTransport::Tcp, &self.tcp_dials).await
        }

        async fn dial_quic(&self) -> Result<Dialed, LinkError> {
            dialed(self.quic, LinkTransport::Quic, &self.quic_dials).await
        }
    }

    /// What a dial over `transport` that goes as `dial` says opens, counted
    /// in `dials`, as frames [`tagged`] with the transport.
    async fn dialed(
        dial: Dial,
        transport: LinkTransport,
        dials: &AtomicUsize,
    ) -> Result<Dialed, LinkError> {
        dials.fetch_add(1, Ordering::SeqCst);
        match dial {
            Dial::Opens(after, _) => time::sleep(after).await,
            Dial::Down => return Err(LinkError::Closed(CloseCode::LinkLost)),
            Dial::Refused => {
                return Err(LinkError::Refused {
                    status: UNAVAILABLE,
                    said: String::new(),
                });
            }
            Dial::Stalls => future::pending::<()>().await,
        }
        let tag = match transport {
            LinkTransport::Tcp => OVER_TCP,
            LinkTransport::Quic => OVER_QUIC,
        };
        Ok(Dialed {
            frames: tagged(tag).await,
            transport: Some(transport),
            endpoint: None,
        })
    }

    fn connecting(state: &Path) -> (LinkStore, HubAddress) {
        let store = LinkStore::open(state)
            .unwrap()
            .with_connect_deadline(CONNECT_DEADLINE);
        let address = HubAddress {
            url: CONNECT.into(),
            kind: AddressKind::Connect,
        };
        (store, address)
    }

    /// QUIC opens late in a try, and its handshake gets half of what the
    /// deadline has left, so a handshake over TCP after it stalls or fails
    /// still links in the same try. Only a link over TCP keeps TCP ahead
    /// of QUIC, and drops the endpoint of the QUIC connection that failed.
    #[test_case(Handshake::Stalls, Handshake::Proves, true, Some(Lead::TcpAhead) ; "quic_stalls_tcp_links")]
    #[test_case(Handshake::Fails, Handshake::Proves, true, Some(Lead::TcpAhead) ; "quic_fails_tcp_links")]
    #[test_case(Handshake::Stalls, Handshake::Fails, false, None ; "both_stall_or_fail")]
    #[test_case(Handshake::Fails, Handshake::Fails, false, None ; "both_fail")]
    #[tokio::test(start_paused = true)]
    async fn a_handshake_over_quic_that_opened_late_leaves_tcp_its_share_of_the_try(
        over_quic: Handshake,
        over_tcp: Handshake,
        links: bool,
        lead: Option<Lead>,
    ) {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let handshakes = AtomicUsize::new(0);

        let linked = linked_through(
            &store,
            &address,
            |_| match handshakes.fetch_add(1, Ordering::SeqCst) {
                0 => handshake(over_quic),
                _ => handshake(over_tcp),
            },
            ends_the_dial,
            |_| async {
                time::sleep(LATE_OPENING).await;
                Ok(Raced {
                    dialed: Dialed {
                        frames: memory_pair().0,
                        transport: Some(LinkTransport::Quic),
                        endpoint: Some(LinkEndpoint::open().unwrap()),
                    },
                    quic_whole: false,
                })
            },
            || future::ready(Ok(memory_pair().0)),
        )
        .await;

        let carried = linked.map(|linked| (linked.transport, linked.endpoint.is_some()));
        assert_eq!(
            carried.ok(),
            links.then_some((Some(LinkTransport::Tcp), false))
        );
        assert_eq!(store.races().lead(CONNECT), lead);
    }

    /// A handshake over QUIC with the whole try is the try's last chance:
    /// one that fails ends the try with its error, and never dials TCP.
    #[tokio::test(start_paused = true)]
    async fn a_handshake_over_quic_with_the_whole_try_never_falls_back_to_tcp() {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let redials = AtomicUsize::new(0);

        let linked = linked_through(
            &store,
            &address,
            |_| handshake(Handshake::Fails),
            ends_the_dial,
            |_| {
                future::ready(Ok(Raced {
                    dialed: Dialed {
                        frames: memory_pair().0,
                        transport: Some(LinkTransport::Quic),
                        endpoint: None,
                    },
                    quic_whole: true,
                }))
            },
            || {
                redials.fetch_add(1, Ordering::SeqCst);
                future::ready(Ok(memory_pair().0))
            },
        )
        .await;

        assert!(matches!(linked.err(), Some(LinkError::Authentication)));
        assert_eq!(redials.load(Ordering::SeqCst), 0);
    }

    /// Frames whose first record is `tag`.
    async fn tagged(tag: &'static [u8]) -> Frames {
        let (frames, mut peer) = memory_pair();
        peer.send(Bytes::from_static(tag)).await.unwrap();
        frames
    }

    /// A handshake that goes as `over_tcp` says over frames [`tagged`]
    /// [`OVER_TCP`], and as `over_quic` says over any other.
    async fn proving(
        mut frames: Frames,
        over_tcp: Handshake,
        over_quic: Handshake,
    ) -> Result<(), LinkError> {
        match frames.next().await {
            Some(Ok(tag)) if tag == OVER_TCP => handshake(over_tcp).await,
            _ => handshake(over_quic).await,
        }
    }

    /// One try at `address` in `cycle`, which `hub` answers: what carried
    /// the link, if one was proven.
    async fn tried(
        store: &LinkStore,
        address: &HubAddress,
        cycle: Cycle,
        hub: &Answering,
    ) -> Result<Option<LinkTransport>, LinkError> {
        let linked = linked_through(
            store,
            address,
            |frames| async move {
                let proved = proving(frames, hub.tcp.handshake(), hub.quic.handshake()).await;
                if proved.is_ok() {
                    hub.proofs.fetch_add(1, Ordering::SeqCst);
                }
                proved
            },
            ends_a_try_in(cycle),
            |until| {
                store.races().race_for(
                    CONNECT,
                    cycle,
                    hub.dial_tcp(),
                    hub.dial_quic(),
                    QuicHandshake::default(),
                    until,
                )
            },
            || async { Ok(hub.dial_tcp().await?.frames) },
        )
        .await?;
        Ok(linked.transport)
    }

    /// [`tried`], noting in `tries` how many dials over TCP and over QUIC
    /// the try started.
    async fn counted(
        store: &LinkStore,
        address: &HubAddress,
        cycle: Cycle,
        hub: &Answering,
        tries: &RefCell<Vec<(usize, usize)>>,
    ) -> Result<Option<LinkTransport>, LinkError> {
        let before = hub.dials();
        let linked = tried(store, address, cycle, hub).await;
        let after = hub.dials();
        tries
            .borrow_mut()
            .push((after.0 - before.0, after.1 - before.1));
        linked
    }

    /// A raced try that proves no link leaves the next try to QUIC alone
    /// and the one after to TCP alone, each with the whole deadline, so a
    /// transport that would link does within three tries, whatever the
    /// other stalls, refuses or takes. TCP that failed in the race leaves
    /// the handshake over QUIC the whole first try. A link ends the tries
    /// alone.
    #[test_case(Dial::Opens(DIALING_TCP, Handshake::Proves), Dial::Opens(Duration::ZERO, Handshake::Stalls), &[None, None, Some(LinkTransport::Tcp)] ; "slow_tcp_and_stalled_quic")]
    #[test_case(Dial::Opens(OPENING_TCP_FIRST, Handshake::Stalls), Dial::Opens(OPENING_QUIC_SECOND, Handshake::Proves), &[None, Some(LinkTransport::Quic)] ; "tcp_opens_first_then_stalls")]
    #[test_case(Dial::Refused, Dial::Opens(OPENING_QUIC_PAST_GRACE, Handshake::Proves), &[None, Some(LinkTransport::Quic)] ; "tcp_refused_quic_opens_past_the_grace")]
    #[test_case(Dial::Stalls, Dial::Opens(OPENING_QUIC, Handshake::ProvesSlowly), &[None, Some(LinkTransport::Quic)] ; "slow_quic_and_stalled_tcp")]
    #[test_case(Dial::Down, Dial::Opens(OPENING_QUIC, Handshake::ProvesSlowly), &[Some(LinkTransport::Quic)] ; "slow_quic_and_tcp_down")]
    #[tokio::test(start_paused = true)]
    async fn each_transport_gets_a_whole_try_within_three(
        tcp: Dial,
        quic: Dial,
        carried: &[Option<LinkTransport>],
    ) {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let hub = Answering::new(tcp, quic);
        let mut tries = Vec::new();

        for _ in carried {
            let linked = tried(&store, &address, Cycle::Shared, &hub).await;
            tries.push(linked.ok().flatten());
        }

        let proven = carried
            .last()
            .copied()
            .flatten()
            .map(|transport| match transport {
                LinkTransport::Quic => Lead::Quic,
                LinkTransport::Tcp => Lead::Tcp,
            });
        assert_eq!(tries, carried);
        assert_eq!(store.races().lead(CONNECT), proven);
    }

    /// A node that pairs once with a store of its own, as `caudra link
    /// pair` does, gives each transport a whole try in that one pairing: a
    /// handshake over QUIC that stalls leaves a slow TCP too little in the
    /// raced try, and QUIC's try alone, but the pairing links over TCP in
    /// the try TCP has alone, which the hub finishes once.
    #[tokio::test(start_paused = true)]
    async fn one_pairing_links_over_slow_tcp_past_a_stalled_quic() {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let hub = Answering::new(
            Dial::Opens(DIALING_TCP, Handshake::Proves),
            Dial::Opens(Duration::ZERO, Handshake::Stalls),
        );

        let paired = in_turn(true, |cycle| tried(&store, &address, cycle, &hub)).await;

        assert_eq!(paired.ok(), Some(Some(LinkTransport::Tcp)));
        assert_eq!(hub.proofs.load(Ordering::SeqCst), 1);
        assert_eq!(store.races().lead(CONNECT), Some(Lead::Tcp));
    }

    /// A pairing that links nothing neither reads nor advances the shared
    /// cycle of tries alone: the pairing races and then gives QUIC and TCP
    /// each a try alone, and the reconnect and the pairing after it go on
    /// from where the shared cycle was.
    #[test_case(false, &[(1, 1), (0, 1), (1, 0), (1, 1), (1, 1), (0, 1), (1, 0)], None ; "fresh")]
    #[test_case(true, &[(1, 1), (1, 1), (0, 1), (1, 0), (0, 1), (1, 1), (0, 1), (1, 0)], Some(Lead::Alone(LinkTransport::Quic)) ; "after_a_failed_reconnect")]
    #[tokio::test(start_paused = true)]
    async fn a_failed_pairing_leaves_the_shared_cycle_as_it_was(
        reconnect_failed_first: bool,
        dials: &[(usize, usize)],
        lead: Option<Lead>,
    ) {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let hub = Answering::new(Dial::Refused, Dial::Down);
        let tries = RefCell::new(Vec::new());
        if reconnect_failed_first {
            let _ = counted(&store, &address, Cycle::Shared, &hub, &tries).await;
        }

        let paired = in_turn(true, |cycle| counted(&store, &address, cycle, &hub, &tries)).await;
        let after_pairing = store.races().lead(CONNECT);
        let reconnected = counted(&store, &address, Cycle::Shared, &hub, &tries).await;
        let paired_again =
            in_turn(true, |cycle| counted(&store, &address, cycle, &hub, &tries)).await;

        assert!(paired.is_err() && reconnected.is_err() && paired_again.is_err());
        assert_eq!(after_pairing, lead);
        assert_eq!(tries.into_inner(), dials);
    }

    /// A pairing the hub's proof turns down ends with that try, over
    /// whichever transport opened first: no TCP dials again after a
    /// handshake over QUIC, and no other transport gets a try alone.
    #[test_case(Dial::Opens(OPENING_TCP_FIRST, Handshake::Fails), Dial::Opens(OPENING_QUIC_SECOND, Handshake::Stalls), (1, 1) ; "over_tcp")]
    #[test_case(Dial::Opens(DIALING_TCP, Handshake::Proves), Dial::Opens(Duration::ZERO, Handshake::Fails), (0, 1) ; "over_quic")]
    #[tokio::test(start_paused = true)]
    async fn a_pairing_turned_down_ends_after_one_try(
        tcp: Dial,
        quic: Dial,
        dials: (usize, usize),
    ) {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let hub = Answering::new(tcp, quic);
        let tries = RefCell::new(Vec::new());

        let paired = in_turn(true, |cycle| counted(&store, &address, cycle, &hub, &tries)).await;

        assert!(
            matches!(paired, Err(LinkError::Authentication)),
            "{paired:?}"
        );
        assert_eq!(tries.into_inner(), [dials]);
    }

    /// A pairing over an address whose transports do not race, as one an
    /// HTTP proxy carries, makes one try.
    #[tokio::test(start_paused = true)]
    async fn a_pairing_that_does_not_race_makes_one_try() {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let hub = Answering::new(Dial::Refused, Dial::Down);
        let tries = RefCell::new(Vec::new());

        let paired = in_turn(false, |cycle| {
            counted(&store, &address, cycle, &hub, &tries)
        })
        .await;

        assert!(
            matches!(paired, Err(LinkError::Refused { .. })),
            "{paired:?}"
        );
        assert_eq!(tries.into_inner(), [(1, 1)]);
    }

    /// A pairing with an offline hub fails its three tries at once, with
    /// the hub path's refusal even when the last try only lost its link.
    #[test_case(Dial::Refused ; "both_refuse")]
    #[test_case(Dial::Down ; "tcp_down")]
    #[tokio::test(start_paused = true)]
    async fn a_pairing_with_an_offline_hub_ends_in_three_quick_tries_with_the_refusal(tcp: Dial) {
        let state = private_dir();
        let (store, address) = connecting(state.path());
        let hub = Answering::new(tcp, Dial::Refused);
        let tries = RefCell::new(Vec::new());
        let started = time::Instant::now();

        let paired = in_turn(true, |cycle| counted(&store, &address, cycle, &hub, &tries)).await;

        assert!(
            matches!(
                paired,
                Err(LinkError::Refused {
                    status: UNAVAILABLE,
                    ..
                })
            ),
            "{paired:?}"
        );
        assert_eq!(tries.into_inner(), [(1, 1), (0, 1), (1, 0)]);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[test]
    fn each_wait_lies_in_the_upper_half_of_a_doubling_capped_ceiling() {
        let mut backoff = Backoff::default();
        let mut ceiling = FIRST_RETRY;

        for _ in 0..TRIES {
            let wait = backoff.next_wait();

            assert!(
                wait >= ceiling / 2 && wait <= ceiling,
                "{wait:?} for {ceiling:?}"
            );
            ceiling = ceiling.saturating_mul(2).min(LAST_RETRY);
        }
        assert_eq!(backoff.ceiling, LAST_RETRY);
    }

    #[test_case(Duration::ZERO, LAST_RETRY ; "a_link_taken_over_at_once")]
    #[test_case(SETTLED_LINK - Duration::from_millis(1), LAST_RETRY ; "a_link_lost_before_it_settled")]
    #[test_case(SETTLED_LINK, FIRST_RETRY ; "a_link_that_settled")]
    fn only_a_link_that_settled_starts_the_backoff_over(held: Duration, ceiling: Duration) {
        let mut backoff = Backoff::default();
        for _ in 0..TRIES {
            backoff.next_wait();
        }

        backoff.after_link(held);

        assert_eq!(backoff.ceiling, ceiling);
    }

    #[cfg(unix)]
    #[test_case(Duration::ZERO, NODE_LOOK_EVERY ; "right_after_a_try")]
    #[test_case(NODE_LOOK_EVERY / 4, NODE_LOOK_EVERY * 3 / 4 ; "within_the_spacing")]
    #[test_case(NODE_LOOK_EVERY, Duration::ZERO ; "at_the_spacing")]
    #[test_case(NODE_LOOK_EVERY * 5, Duration::ZERO ; "after_a_long_link")]
    fn a_tui_looks_for_its_node_at_most_once_per_spacing(elapsed: Duration, wait: Duration) {
        let node = Hub::Node(StateDir::from_path(NODE_STATE.into()));
        let mut backoff = Backoff::default();
        let tried_at = Instant::now();

        let waits: Vec<Duration> = (0..TRIES)
            .map(|_| node.retry_wait(&mut backoff, tried_at, tried_at + elapsed))
            .collect();

        assert!(waits.iter().all(|waited| *waited == wait), "{waits:?}");
        assert!(elapsed + wait >= NODE_LOOK_EVERY);
    }

    #[test_case(&[PUBLIC_CANDIDATE, IPV6_CANDIDATE], &[REACHED_IPV4], &[PUBLIC_CANDIDATE] ; "only_the_family_reached")]
    #[test_case(&[PUBLIC_CANDIDATE, IPV6_CANDIDATE], &[REACHED_IPV4, REACHED_IPV6], &[PUBLIC_CANDIDATE, IPV6_CANDIDATE] ; "both_families_reached")]
    #[test_case(&[PUBLIC_CANDIDATE, IPV6_CANDIDATE], &[], &[PUBLIC_CANDIDATE, IPV6_CANDIDATE] ; "each_when_none_was_learned")]
    fn a_node_punches_toward_candidates_of_the_families_it_reached(
        offered: &[&str],
        reached: &[&str],
        expected: &[&str],
    ) {
        let addresses = |addresses: &[&str]| -> Vec<SocketAddr> {
            addresses
                .iter()
                .map(|address| address.parse().unwrap())
                .collect()
        };

        let targets = punchable(addresses(offered), Families::of(addresses(reached)));

        assert_eq!(targets, addresses(expected));
    }

    #[test_case(Some(SEEN_HUB), Management::Managing ; "by_it")]
    #[test_case(Some(OTHER_HUB), Management::Operational ; "by_another")]
    #[test_case(None, Management::OptedOut ; "by_none")]
    fn a_node_tells_a_hub_which_hub_manages_it(managing: Option<&str>, told: Management) {
        let directory = private_dir();
        let trust = HubTrust::open(&directory.path().canonicalize().unwrap()).unwrap();
        for id in [SEEN_HUB, OTHER_HUB] {
            trust.save(&pin(id)).unwrap();
        }
        if let Some(id) = managing {
            trust.set_management(id, Management::Managing).unwrap();
        }
        let seen = trust
            .list()
            .unwrap()
            .into_iter()
            .find(|pin| pin.id == SEEN_HUB)
            .unwrap();

        let standing = Standing::toward(&seen, trust.managing_hub(0).unwrap());

        assert_eq!(standing.management, told);
        assert_eq!(standing.tenure.is_some(), told == Management::Managing);
    }

    /// A link of the pairing before hears late that its hub removed the
    /// node, after a new invitation paired it again: the new pin stays, and
    /// a link of the new pairing that hears it notes it.
    #[tokio::test]
    async fn a_late_removal_notes_only_the_pairing_the_link_used() {
        let state = private_dir();
        let store = Arc::new(LinkStore::open(state.path()).unwrap());
        let trust = HubTrust::open(&state.path().canonicalize().unwrap()).unwrap();
        let first = pin(SEEN_HUB);
        trust.save(&first).unwrap();
        trust
            .pair(&HubPin {
                created_at: PAIRED_AGAIN_AT,
                ..first.clone()
            })
            .unwrap();

        let late = ended_by(
            &store,
            SEEN_HUB,
            &CloseCode::Removed,
            Some(first.created_at),
        )
        .await
        .unwrap();
        let kept = store.pin(SEEN_HUB).unwrap().unwrap();
        ended_by(&store, SEEN_HUB, &CloseCode::Removed, Some(PAIRED_AGAIN_AT))
            .await
            .unwrap();

        assert_eq!(late, HubEnd::Removed);
        assert_eq!(kept.removed_at, None);
        assert!(store.pin(SEEN_HUB).unwrap().unwrap().removed_at.is_some());
    }
}
