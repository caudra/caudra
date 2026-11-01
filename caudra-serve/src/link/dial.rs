//! A node's side of linking: it pairs once with an invitation, then dials
//! each hub it links to whenever its link is down, waiting longer after
//! each try, until it stops, a hub's pin is removed here, or a hub refuses
//! it. A refusal of the node's own link storage ends every dial at once,
//! since waiting never clears it.

use std::fmt;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use caudra_link::control::{Counter, Hello, Message};
use caudra_link::transport::WebSocketTransport;
use caudra_link::{
    CloseCode, HubPin, HubTrust, Invitation, Link, LinkError, LinkOptions, NodeIdentity, Session,
};
use caudra_storage::private_file::PrivateFileError;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::channels::{Served, serve_link};
use super::now_ms;
use crate::print_line;

const FIRST_RETRY: Duration = Duration::from_millis(500);
const LAST_RETRY: Duration = Duration::from_secs(30);
/// How often a linked node reads its pins, so a `caudra link remove` ends
/// the link soon after.
const PINS_READ_EVERY: Duration = Duration::from_secs(1);
/// A hub that answers the transport and then drops the handshake this many
/// times in a row has revoked the node: the handshake carries no reason, and
/// one drop alone may be a restart.
const REFUSALS_TO_REVOKED: u32 = 3;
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
    trust: HubTrust,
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
        Ok(Self { identity, trust })
    }

    pub(crate) fn identity(&self) -> &NodeIdentity {
        &self.identity
    }

    pub(crate) fn pins(&self) -> Result<Vec<HubPin>, LinkError> {
        self.trust.list()
    }

    pub(crate) fn pin(&self, id: &str) -> Result<Option<HubPin>, LinkError> {
        Ok(self.pins()?.into_iter().find(|pin| pin.id == id))
    }

    /// Forgets hub `id`, so a new invitation pairs it again. False when no
    /// hub has that id.
    pub(crate) fn remove(&self, id: &str) -> Result<bool, LinkError> {
        when_unlocked(|| self.trust.remove(id))
    }

    /// Notes hub `id` as revoked, so the node never dials it again.
    fn revoke(&self, id: &str) -> Result<(), LinkError> {
        let Some(pin) = self.pin(id)? else {
            return Ok(());
        };
        when_unlocked(|| self.trust.revoke(&pin.identity.ed25519_public, now_ms()))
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
    /// The hub refused the node, which noted it as revoked.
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
    let frames = WebSocketTransport.dial(invitation.dial_address()).await?;
    let session =
        Session::pair(frames, &store.identity, invitation, &store.trust, now_ms()).await?;
    let id = session.peer_identity().fingerprint().to_string();
    drop(session);
    let mut pin = store.pin(&id)?.ok_or(LinkError::Authentication)?;
    label.clone_into(&mut pin.label);
    when_unlocked(|| store.trust.save(&pin))?;
    Ok(pin)
}

/// What a node needs to link to its hubs, shared by each hub it dials.
pub(crate) struct Dialer {
    pub store: Arc<LinkStore>,
    pub hello: Hello,
    /// What the node lets its hubs do, told on every link.
    pub policy: Message,
    /// What it serves each hub, made anew for every link.
    pub served: Box<dyn Fn() -> Served + Send + Sync>,
    pub stop: CancellationToken,
}

/// One try at linking, and what it came to.
enum Tried {
    Linked(Box<Session>),
    /// The hub's pin went, or no longer allows a link.
    Ended(HubEnd),
    /// The transport did not connect, the hub answered it over HTTP, or the
    /// node could not read or write its pin for now.
    Unreachable(LinkError),
    /// The hub answered the transport and then dropped the handshake.
    Refused(LinkError),
}

impl Dialer {
    /// Links to `hub` until the node stops, the hub's pin goes, or the hub
    /// refuses it, dialing again with backoff each time the link drops.
    /// Nothing the link carried is sent again: each channel ends with it.
    /// Fails only when the node's link storage refuses.
    pub(crate) async fn link(self: Arc<Self>, hub: Hub) -> Result<HubEnd, LinkError> {
        let mut backoff = Backoff::default();
        let mut refusals = 0;
        let mut epoch = 0;
        let mut told = None;
        loop {
            let tried = tokio::select! {
                tried = self.try_link(&hub) => tried?,
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
            };
            match tried {
                Tried::Ended(end) => return Ok(end),
                Tried::Linked(session) => {
                    backoff = Backoff::default();
                    refusals = 0;
                    told = None;
                    epoch += 1;
                    print_line(format!("{LINKED_LINE} {hub}"));
                    if let Some(end) = self.serve(&hub, *session, epoch).await? {
                        return Ok(end);
                    }
                    print_line(format!("{LOST_LINE} {hub}, {DIALING_AGAIN}"));
                }
                Tried::Unreachable(error) => {
                    refusals = 0;
                    if let LinkError::Refused { status, said } = &error {
                        tracing::warn!(%hub, status, said, "a hub answered without linking");
                        let line = format!("{error}, {DIALING_AGAIN}");
                        if told.as_ref() != Some(&line) {
                            print_line(format_args!("{hub}: {line}"));
                            told = Some(line);
                        }
                    } else {
                        tracing::debug!(%hub, %error, "could not reach a hub");
                    }
                }
                Tried::Refused(error) => {
                    refusals += 1;
                    tracing::warn!(%hub, %error, refusals, "a hub dropped the handshake");
                    if let Hub::Paired { id, .. } = &hub
                        && refusals >= REFUSALS_TO_REVOKED
                    {
                        return self.revoked(id);
                    }
                }
            }
            tokio::select! {
                () = time::sleep(backoff.next_wait()) => {}
                () = self.stop.cancelled() => return Ok(HubEnd::Stopped),
            }
        }
    }

    /// Dials `hub` once. Fails only when the node's link storage refuses.
    async fn try_link(&self, hub: &Hub) -> Result<Tried, LinkError> {
        let session = match hub {
            Hub::Paired { id, .. } => {
                let pin = match self.store.pin(id) {
                    Ok(Some(pin)) => pin,
                    Ok(None) => return Ok(Tried::Ended(HubEnd::Removed)),
                    Err(error) => return unreachable(error),
                };
                if pin.authorize(now_ms()).is_err() {
                    return Ok(Tried::Ended(HubEnd::Revoked));
                }
                let dialed = match Url::parse(&pin.url) {
                    Ok(address) => WebSocketTransport.dial(&address).await,
                    Err(_) => Err(LinkError::Invitation),
                };
                let frames = match dialed {
                    Ok(frames) => frames,
                    Err(error) => return unreachable(error),
                };
                Session::reconnect(
                    frames,
                    &self.store.identity,
                    &self.store.trust,
                    id,
                    now_ms(),
                )
                .await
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
        match session {
            Ok(session) => Ok(Tried::Linked(Box::new(session))),
            Err(error @ (LinkError::Timeout | LinkError::Storage(_))) => unreachable(error),
            #[cfg(unix)]
            Err(error) if matches!(hub, Hub::Local(_)) => unreachable(error),
            Err(error) if error.is_storage_refusal() => Err(error),
            Err(error) => Ok(Tried::Refused(error)),
        }
    }

    /// Serves `hub` over `session` until the link drops, then `None`, or
    /// until the node stops, the hub's pin goes, or the hub revokes the
    /// node.
    async fn serve(
        &self,
        hub: &Hub,
        session: Session,
        epoch: u64,
    ) -> Result<Option<HubEnd>, LinkError> {
        let peer = session.peer_identity().clone();
        let options = LinkOptions {
            hello: self.hello.clone(),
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
        if let Err(error) = link.control().send(self.policy.clone()) {
            tracing::warn!(%hub, %error, "could not tell a hub what this machine allows");
        }
        let served = (self.served)();
        let serving = tokio::spawn({
            let link = link.clone();
            async move { serve_link(link, &peer, served).await }
        });
        let end = tokio::select! {
            ended = &mut driven => match (ended, hub) {
                (Ok(Err(LinkError::Closed(CloseCode::Revoked))), Hub::Paired { id, .. }) => {
                    self.revoked(id).map(Some)
                }
                _ => Ok(None),
            },
            () = self.stop.cancelled() => Ok(Some(HubEnd::Stopped)),
            removed = self.removed(hub) => removed.map(|()| Some(HubEnd::Removed)),
        };
        if !driven.is_finished() {
            link.close(CloseCode::Normal);
            let _ = driven.await;
        }
        serving.abort();
        end
    }

    /// Resolves once `hub`'s pin went or no longer allows a link. A hub of
    /// the node's own state has no pin, so it never resolves. Fails only
    /// when the node's link storage refuses.
    async fn removed(&self, hub: &Hub) -> Result<(), LinkError> {
        let Hub::Paired { id, .. } = hub else {
            return std::future::pending().await;
        };
        let mut reads = time::interval(PINS_READ_EVERY);
        loop {
            reads.tick().await;
            match self.store.pin(id) {
                Ok(Some(pin)) if pin.authorize(now_ms()).is_ok() => {}
                Ok(_) => return Ok(()),
                Err(error) if error.is_storage_refusal() => return Err(error),
                Err(error) => tracing::debug!(%hub, %error, "could not read a hub's pin"),
            }
        }
    }

    /// Notes hub `id` as revoked here, so the node never dials it again and
    /// `caudra link status` says so. Fails only when the node's link
    /// storage refuses: the link ends either way.
    fn revoked(&self, id: &str) -> Result<HubEnd, LinkError> {
        match self.store.revoke(id) {
            Err(error) if error.is_storage_refusal() => return Err(error),
            Err(error) => tracing::warn!(hub = id, %error, "could not note a hub as revoked"),
            Ok(()) => {}
        }
        Ok(HubEnd::Revoked)
    }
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
    use super::{Backoff, FIRST_RETRY, LAST_RETRY};

    const TRIES: usize = 12;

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
