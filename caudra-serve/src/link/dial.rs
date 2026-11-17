//! A node's side of linking: it pairs once with an invitation, then dials
//! each hub it links to whenever its link is down, waiting longer after
//! each try, until it stops, a hub's pin is removed here, or a hub tells it
//! that it revoked the node. A handshake that fails in any other way is
//! dialed again, however often it fails. A refusal of the node's own link
//! storage ends every dial at once, since waiting never clears it.

#[cfg(unix)]
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use caudra_config::LinkService;
use caudra_link::control::{Counter, Hello, Message, ProcessKind};
#[cfg(unix)]
use caudra_link::control::{LOCAL_CONTROL_SERVICE, Policy};
use caudra_link::identity::random_id;
use caudra_link::transport::WebSocketTransport;
use caudra_link::{
    AddressKind, CloseCode, HANDSHAKE_DEADLINE, HubAddress, HubPin, HubPins, HubTrust, Invitation,
    Link, LinkError, LinkOptions, NodeIdentity, Session,
};
use caudra_storage::private_file::PrivateFileError;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Url;

#[cfg(unix)]
use super::channels::serve_control;
use super::channels::{Served, serve_link};
use super::controls::{LinkActivity, LinkPhase};
use super::mail::NodeMail;
use super::policy::LiveNodePolicy;
use super::{blocking, now_ms};
use crate::print_line;

const FIRST_RETRY: Duration = Duration::from_millis(500);
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const LAST_RETRY: Duration = Duration::from_secs(30);
/// How often a linked node reads its pins, so a `caudra link remove` ends
/// the link soon after.
const PINS_READ_EVERY: Duration = Duration::from_secs(1);
/// Another process changes a link file for moments, so a write it holds
/// up is tried again this often, this long apart, before it fails.
const BUSY_TRIES: u32 = 20;
const BUSY_WAIT: Duration = Duration::from_millis(50);
const LOCAL_HUB: &str = "the Caudra server of this machine";
pub(crate) const LINKED_LINE: &str = "Linked to";
const LOST_LINE: &str = "Lost the link to";
const DIALING_AGAIN: &str = "dialing it again";

/// This machine's link key and the hubs it trusts.
pub struct LinkStore {
    identity: NodeIdentity,
    pins: Arc<Pins>,
}

/// The hubs a node trusts. Every call reads or writes their file, so async
/// code calls it off the runtime's workers.
struct Pins {
    trust: HubTrust,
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
    /// Opens the link key of the state whose persistent root is
    /// `persistent`, made when missing, and the hubs it trusts, reading them
    /// once, so storage that refuses fails here, before anything dials.
    pub fn open(persistent: &Path) -> Result<Self, LinkError> {
        let root = persistent.canonicalize()?;
        let identity = when_unlocked(|| NodeIdentity::load_or_create(&root))?;
        let trust = HubTrust::open(&root)?;
        trust.list()?;
        Ok(Self {
            identity,
            pins: Arc::new(Pins {
                trust,
                #[cfg(test)]
                stall: OnceLock::new(),
            }),
        })
    }

    pub(crate) fn identity(&self) -> &NodeIdentity {
        &self.identity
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
        when_unlocked(|| self.pins.trust()?.remove(id))
    }

    /// Notes hub `id` as revoked, so the node never dials it again.
    fn revoke(&self, id: &str) -> Result<(), LinkError> {
        let Some(pin) = self.pin(id)? else {
            return Ok(());
        };
        when_unlocked(|| {
            self.pins
                .trust()?
                .revoke(&pin.identity.ed25519_public, now_ms())
        })
    }
}

/// The pins each handshake reads and saves, off the runtime's workers.
impl HubPins for LinkStore {
    fn load_pin<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<HubPin>, LinkError>> {
        let (pins, id) = (Arc::clone(&self.pins), id.to_owned());
        async move { blocking(move || pins.pin(&id)).await? }.boxed()
    }

    fn save_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
        let (pins, pin) = (Arc::clone(&self.pins), pin.clone());
        async move { blocking(move || pins.trust()?.save(&pin)).await? }.boxed()
    }
}

/// `write`, tried again while another process holds the file it changes.
fn when_unlocked<T>(mut write: impl FnMut() -> Result<T, LinkError>) -> Result<T, LinkError> {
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
}

impl Hub {
    /// Whether it serves the state this process shares, so it may ask Moves
    /// of the sessions the process holds.
    fn shares_state(&self) -> bool {
        match self {
            Self::Paired { .. } => false,
            #[cfg(unix)]
            Self::Local(_) => true,
        }
    }
}

impl fmt::Display for Hub {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Paired { label, .. } => write!(formatter, "hub {label}"),
            #[cfg(unix)]
            Self::Local(_) => formatter.write_str(LOCAL_HUB),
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
    /// `caudra link remove` took the hub's pin away.
    Removed,
}

/// Pairs with the hub `invitation` names over its WebSocket, and answers
/// the pin saved, labelled `label`. The link the handshake opened ends
/// here: the node links again with the pin.
pub(crate) async fn pair(
    store: &LinkStore,
    invitation: &Invitation,
    label: &str,
) -> Result<HubPin, LinkError> {
    let frames = WebSocketTransport
        .dial_address(invitation.dial_address(), invitation.kind())
        .await?;
    let session = Session::pair(frames, &store.identity, invitation, store, now_ms()).await?;
    let id = session.peer_identity().fingerprint().to_string();
    drop(session);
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
    /// How its messaging sessions reach the hub that holds their mail.
    pub mail: Option<NodeMail>,
    pub stop: CancellationToken,
}

/// One try at linking, and what it came to.
enum Tried {
    Linked(Box<Session>),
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
            let tried = tokio::select! {
                tried = self.try_link(&hub) => tried?,
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
                () = self.policy.disabled_since(admitted) => continue,
            };
            match tried {
                Tried::Ended(end) => return Ok(end),
                Tried::Linked(session) => {
                    self.activity.phase(&hub, LinkPhase::Connected);
                    backoff = Backoff::default();
                    told = None;
                    epoch += 1;
                    self.tell(format_args!("{LINKED_LINE} {hub}"));
                    if let Some(end) = self.serve(&hub, *session, epoch, admitted).await? {
                        return Ok(end);
                    }
                    self.activity.phase(&hub, LinkPhase::Connecting);
                    if !self.policy.snapshot().enabled {
                        continue;
                    }
                    self.tell(format_args!("{LOST_LINE} {hub}, {DIALING_AGAIN}"));
                }
                Tried::Unreachable(error) => {
                    if let LinkError::Refused { status, said } = &error {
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
                () = time::sleep(backoff.next_wait()) => {}
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
                () = self.policy.disabled_since(admitted) => {},
            }
        }
    }

    fn tell(&self, line: fmt::Arguments<'_>) {
        if self.hello.process_kind == ProcessKind::Headless {
            print_line(line);
        } else {
            tracing::info!(message = %line, "link state changed");
        }
    }

    /// Dials `hub` once. Fails only when the node's link storage refuses.
    async fn try_link(&self, hub: &Hub) -> Result<Tried, LinkError> {
        let session = match hub {
            Hub::Paired { id, .. } => {
                let pin = match self.store.load_pin(id).await {
                    Ok(Some(pin)) => pin,
                    Ok(None) => return Ok(Tried::Ended(HubEnd::Removed)),
                    Err(error) => return unreachable(error),
                };
                if pin.authorize(now_ms()).is_err() {
                    return Ok(Tried::Ended(HubEnd::Revoked));
                }
                let mut result = Err(LinkError::Closed(CloseCode::LinkLost));
                for address in dial_order(&pin) {
                    let connect = async {
                        let url = Url::parse(&address.url).map_err(|_| LinkError::Invitation)?;
                        WebSocketTransport.dial_address(&url, &address.kind).await
                    };
                    let deadline = if address.kind == AddressKind::Connect {
                        HANDSHAKE_DEADLINE
                    } else {
                        DIRECT_CONNECT_TIMEOUT
                    };
                    let dialed = time::timeout(deadline, connect)
                        .await
                        .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)));
                    result = match dialed {
                        Ok(frames) => {
                            Session::reconnect(
                                frames,
                                &self.store.identity,
                                &*self.store,
                                id,
                                now_ms(),
                            )
                            .await
                        }
                        Err(error) => Err(error),
                    };
                    match &result {
                        Ok(_) => {
                            let mut current = match self.store.load_pin(id).await {
                                Ok(Some(current)) => current,
                                Ok(None) => return Ok(Tried::Ended(HubEnd::Removed)),
                                Err(error) => return unreachable(error),
                            };
                            if current.url != address.url || current.url_kind != address.kind {
                                current.url = address.url;
                                current.url_kind = address.kind;
                                if let Err(error) = self.store.save_pin(&current).await {
                                    return unreachable(error);
                                }
                            }
                            break;
                        }
                        Err(error)
                            if error.is_storage_refusal()
                                || matches!(error, LinkError::Closed(CloseCode::Revoked)) =>
                        {
                            break;
                        }
                        Err(_) => {}
                    }
                }
                result
            }
            #[cfg(unix)]
            Hub::Local(path) => {
                let frames = match socket::dial(path).await {
                    Ok(frames) => frames,
                    Err(error) => return unreachable(error),
                };
                Session::local(frames, &self.store.identity, true).await
            }
        };
        match (session, hub) {
            (Ok(session), _) => Ok(Tried::Linked(Box::new(session))),
            (Err(LinkError::Closed(CloseCode::Revoked)), Hub::Paired { id, .. }) => {
                self.revoked(id).await.map(Tried::Ended)
            }
            (Err(error), _) if error.is_storage_refusal() => Err(error),
            (Err(error), _) => {
                tracing::debug!(%hub, %error, "a hub dropped the handshake");
                Ok(Tried::Unreachable(error))
            }
        }
    }

    /// Serves `hub` over `session` until the link drops, then `None`, or
    /// until the node stops, the hub's pin goes, or the hub closes the link
    /// because it revoked the node.
    async fn serve(
        &self,
        hub: &Hub,
        session: Session,
        epoch: u64,
        admitted: Counter,
    ) -> Result<Option<HubEnd>, LinkError> {
        let peer = session.peer_identity().clone();
        let options = LinkOptions {
            addresses: Vec::new(),
            hello: Hello {
                policy: self.policy.snapshot().wire(),
                ..self.hello.clone()
            },
            link_epoch: Counter(epoch),
            authorize: Arc::new(|_| Ok(())),
        };
        let (link, driver) = match Link::start(session, options) {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(%hub, %error, "a link to a hub did not start");
                return Ok(None);
            }
        };
        let mut driven = tokio::spawn(driver);
        let _opened = self.activity.linked(hub, link.clone());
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
            .and_then(|mail| mail.open(hub, &link, self.hello.instance.to_string()));
        let mut served = (self.served)();
        if !hub.shares_state() {
            served.moves.releases = None;
        }
        let mut serving = tokio::spawn({
            let link = link.clone();
            let policy = self.policy.clone();
            let activity = (self.activity.clone(), hub.clone());
            let pins = matches!(hub, Hub::Paired { .. })
                .then(|| Arc::clone(&self.store) as Arc<dyn HubPins>);
            async move {
                serve_link(
                    link,
                    &peer,
                    served,
                    Some((policy, admitted)),
                    Some(activity),
                    pins,
                )
                .await
            }
        });
        let end = tokio::select! {
            ended = &mut driven => match (ended, hub) {
                (Ok(Err(LinkError::Closed(CloseCode::Revoked))), Hub::Paired { id, .. }) => {
                    self.revoked(id).await.map(Some)
                }
                _ => Ok(None),
            },
            () = self.stop.cancelled() => Ok(Some(HubEnd::Stopped)),
            removed = self.removed(hub) => removed.map(Some),
            served = &mut serving => {
                if matches!(served, Ok(CloseCode::LinkDisabled)) {
                    link.control().send(Message::Unlink {
                        op_id: random_id()?,
                        reason: CloseCode::LinkDisabled.websocket_reason().to_owned(),
                    })?;
                    let _ = time::timeout(HANDSHAKE_DEADLINE, &mut driven).await;
                }
                Ok(None)
            },
        };
        if !driven.is_finished() {
            link.close(CloseCode::Normal);
            let _ = driven.await;
        }
        serving.abort();
        if let Some(mailing) = mailing {
            mailing.abort();
        }
        end
    }

    /// Resolves once `hub`'s pin went or no longer allows a link. A hub of
    /// the node's own state has no pin, so it never resolves. Fails only
    /// when the node's link storage refuses.
    async fn removed(&self, hub: &Hub) -> Result<HubEnd, LinkError> {
        let Hub::Paired { id, .. } = hub else {
            return std::future::pending().await;
        };
        let mut reads = time::interval(PINS_READ_EVERY);
        loop {
            reads.tick().await;
            match self.store.load_pin(id).await {
                Ok(Some(pin)) if pin.authorize(now_ms()).is_ok() => {}
                Ok(Some(_)) => return Ok(HubEnd::Revoked),
                Ok(None) => return Ok(HubEnd::Removed),
                Err(error) if error.is_storage_refusal() => return Err(error),
                Err(error) => tracing::debug!(%hub, %error, "could not read a hub's pin"),
            }
        }
    }

    /// Notes hub `id` as revoked here, off the runtime's workers, so the
    /// node never dials it again and `caudra link status` says so. Fails
    /// only when the node's link storage refuses: the link ends either way.
    async fn revoked(&self, id: &str) -> Result<HubEnd, LinkError> {
        let (store, hub) = (Arc::clone(&self.store), id.to_owned());
        match blocking(move || store.revoke(&hub)).await.flatten() {
            Err(error) if error.is_storage_refusal() => return Err(error),
            Err(error) => tracing::warn!(hub = id, %error, "could not note a hub as revoked"),
            Ok(()) => {}
        }
        Ok(HubEnd::Revoked)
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
            authorize: Arc::new(|_| Ok(())),
        };
        let (link, driver) = match Link::start(session, options) {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(%error, "a local-control link did not start");
                return false;
            }
        };
        let mut driven = tokio::spawn(driver);
        let served = (self.served)();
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
struct Backoff {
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
    fn next_wait(&mut self) -> Duration {
        let ceiling = self.ceiling;
        self.ceiling = ceiling.saturating_mul(2).min(LAST_RETRY);
        let half = ceiling / 2;
        let spread = u64::try_from(half.as_millis()).unwrap_or(u64::MAX);
        let jitter = getrandom::u64().map_or(0, |random| random % spread.saturating_add(1));
        half + Duration::from_millis(jitter)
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
    use super::{Backoff, FIRST_RETRY, LAST_RETRY, dial_order};
    use caudra_link::{AddressKind, HubAddress, HubPin, NodeIdentity, TrustState};
    use test_case::test_case;

    const TRIES: usize = 12;
    const DIRECT: &str = "ws://192.168.1.2/api/link";
    const TAILNET: &str = "ws://100.64.0.1/api/link";
    const CONNECT: &str = "wss://hub.example/api/link";
    const REMOVED: &str = "ws://192.168.1.3/api/link";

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
}
