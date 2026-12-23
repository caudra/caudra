use async_io::Timer;
use bytes::Bytes;
use futures::{
    Future, SinkExt, StreamExt,
    future::{BoxFuture, Either, select},
};
use serde::{Deserialize, Serialize};
use snow::{Builder, HandshakeState};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::{
    CloseCode, ComputerHub, ComputerInvitation, HubAddress, HubPin, HubPins, Invitation, LinkError,
    MAX_HANDSHAKE, Management, NodeIdentity, PublicIdentity, PublicKey, Result, TrustState,
    hybrid::{self, CIPHERTEXT_LEN, ENCAPSULATION_KEY_LEN, INVALID_KEY_SHARE, KEM_PSK_SLOT, Offer},
    identity::{Encoded, IDENTITY_PAYLOAD_LEN, Locator, PAIR_PATTERN},
    secure::SecureRecords,
    transport::{Frames, VerifiedLocalFrames},
};

pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
/// How long a link or session gets to send what it holds and close its
/// transport before it is dropped.
pub const CLOSE_DEADLINE: Duration = Duration::from_secs(2);
pub const MAX_HANDSHAKES: usize = 8;
pub const MAX_LINKS: usize = 32;
const RECONNECT_PATTERN: &str = "Noise_IKpsk2_25519_ChaChaPoly_SHA256";
const INVITATION_PSK_SLOT: u8 = 3;
const PREAMBLE_LEN: usize = 4 + 2 + 1 + 16;
const PROLOGUE: &[u8] = b"caudra-link-v1";
/// The version a link's preamble and handshake confirmations carry. It
/// stays put as [`crate::WIRE_VERSION`] rises, so peers of two wire
/// versions still authenticate each other, and a hub knows which node it
/// refuses as `version_mismatch` once their hellos disagree. A peer of
/// another handshake version is dropped at its preamble, untold, since
/// neither side has proved its keys yet.
const HANDSHAKE_VERSION: u16 = 9;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Pair,
    Reconnect,
    Local,
}

struct Preamble {
    mode: Mode,
    locator: Locator,
}

impl Preamble {
    fn encode(&self) -> Bytes {
        let mode = match self.mode {
            Mode::Pair => 1,
            Mode::Reconnect => 2,
            Mode::Local => 3,
        };
        [
            b"CLNK".as_slice(),
            &HANDSHAKE_VERSION.to_be_bytes(),
            &[mode],
            &self.locator.0,
        ]
        .concat()
        .into()
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != PREAMBLE_LEN || &bytes[..4] != b"CLNK" {
            return Err(LinkError::Protocol("invalid link preamble"));
        }
        if bytes[4..6] != HANDSHAKE_VERSION.to_be_bytes() {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        let mode = match bytes[6] {
            1 => Mode::Pair,
            2 => Mode::Reconnect,
            3 => Mode::Local,
            _ => return Err(LinkError::Protocol("unknown link mode")),
        };
        let locator = Encoded(
            bytes[7..]
                .try_into()
                .map_err(|_| LinkError::Protocol("invalid locator"))?,
        );
        if mode != Mode::Pair && locator.0 != [0; 16] {
            return Err(LinkError::Protocol("unexpected locator"));
        }
        Ok(Self { mode, locator })
    }
}

pub trait HubAuthenticator: Send + Sync {
    fn invitation<'a>(&'a self, locator: &'a Locator) -> BoxFuture<'a, Result<[u8; 32]>>;
    /// Atomically persist trust and consume the invitation. Concurrent proofs have one winner.
    fn commit_pair<'a>(
        &'a self,
        locator: &'a Locator,
        peer: &'a PublicIdentity,
    ) -> BoxFuture<'a, Result<()>>;
    /// Check exact pins, expiry and durable revocation before confirming a reconnect.
    fn authorize<'a>(&'a self, peer: &'a PublicIdentity) -> BoxFuture<'a, Result<()>>;
}

pub struct Session {
    pub(crate) records: SecureRecords,
    pub(crate) peer: PublicIdentity,
    pub(crate) local: PublicIdentity,
    pub(crate) node: bool,
    pub(crate) permit: Option<Permit>,
}

impl Session {
    pub fn peer_identity(&self) -> &PublicIdentity {
        &self.peer
    }
    pub fn local_identity(&self) -> &PublicIdentity {
        &self.local
    }

    /// Ends a session no link takes over: what it sent last, such as a
    /// pairing's acknowledgement, goes out, and its transport closes, within
    /// [`CLOSE_DEADLINE`].
    pub async fn close(mut self) {
        let closing = self.records.close();
        select(Box::pin(closing), Box::pin(Timer::after(CLOSE_DEADLINE))).await;
    }

    pub async fn local(
        frames: VerifiedLocalFrames,
        identity: &NodeIdentity,
        auto_local: bool,
    ) -> Result<Self> {
        if !auto_local {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        deadline(async {
            let mut session =
                Self::initiate_ik(frames.0, identity, identity.public(), Mode::Local).await?;
            send_json(&mut session.records, &Confirmation::AuthenticatedAck).await?;
            Ok(session)
        })
        .await
    }

    pub async fn pair(
        frames: Frames,
        identity: &NodeIdentity,
        invitation: &Invitation,
        trust: &impl HubPins,
        now_ms: u64,
    ) -> Result<Self> {
        let address =
            HubAddress::new(invitation.dial_address().clone(), invitation.kind().clone())?;
        Self::pair_at(
            frames,
            identity,
            &invitation.proof(),
            Some(address),
            trust,
            now_ms,
        )
        .await
    }

    pub async fn pair_computer(
        frames: Frames,
        identity: &NodeIdentity,
        invitation: &ComputerInvitation,
        trust: &ComputerHub,
        now_ms: u64,
    ) -> Result<Self> {
        Self::pair_at(frames, identity, invitation, None, trust, now_ms).await
    }

    async fn pair_at(
        frames: Frames,
        identity: &NodeIdentity,
        invitation: &ComputerInvitation,
        address: Option<HubAddress>,
        trust: &impl HubPins,
        now_ms: u64,
    ) -> Result<Self> {
        deadline(async {
            let preamble = Preamble {
                mode: Mode::Pair,
                locator: invitation.locator.clone(),
            }
            .encode();
            let prologue = [PROLOGUE, &preamble].concat();
            let psk = invitation.psk()?;
            let offer = Offer::new()?;
            let mut noise = builder(PAIR_PATTERN, identity, &prologue)?
                .psk(INVITATION_PSK_SLOT, &psk)?
                .build_initiator()?;
            let mut frames = frames;
            frames.send(preamble).await?;
            send_handshake(&mut frames, &mut noise, offer.share())
                .await
                .map_err(refused_invitation)?;
            let payload = read_answer(&mut frames, &mut noise, offer)
                .await
                .map_err(refused_invitation)?;
            let peer = PublicIdentity::from_payload(&payload, noise.get_remote_static())?;
            if peer.fingerprint() != invitation.hub {
                return Err(LinkError::Authentication);
            }
            let mut pin = HubPin {
                id: peer.node_id().to_string(),
                url: address.as_ref().map(|a| a.url.clone()).unwrap_or_default(),
                url_kind: address.as_ref().map(|a| a.kind.clone()).unwrap_or_default(),
                addresses: address.into_iter().collect(),
                label: String::new(),
                identity: peer.clone(),
                state: TrustState::Pending,
                created_at: now_ms,
                expires_at: None,
                revoked_at: None,
                removed_at: None,
                management: Management::Operational,
            };
            trust.pair_pin(&pin).await?;
            send_handshake(&mut frames, &mut noise, &identity.public().payload()).await?;
            let mut records = SecureRecords::new(frames, noise.into_transport_mode()?);
            node_confirmation(&mut records, identity.public(), &peer).await?;
            pin.state = TrustState::Active;
            trust.pair_pin(&pin).await?;
            send_json(&mut records, &Confirmation::AuthenticatedAck).await?;
            Ok(Self {
                records,
                peer,
                local: identity.public().clone(),
                node: true,
                permit: None,
            })
        })
        .await
    }

    pub async fn reconnect(
        frames: Frames,
        identity: &NodeIdentity,
        trust: &impl HubPins,
        id: &str,
        now_ms: u64,
    ) -> Result<Self> {
        let mut pin = trust.load_pin(id).await?.ok_or(LinkError::Authentication)?;
        pin.authorize(now_ms)?;
        deadline(async {
            let mut session =
                Self::initiate_ik(frames, identity, &pin.identity, Mode::Reconnect).await?;
            pin.state = TrustState::Active;
            trust.save_pin(&pin).await?;
            send_json(&mut session.records, &Confirmation::AuthenticatedAck).await?;
            Ok(session)
        })
        .await
    }

    async fn initiate_ik(
        mut frames: Frames,
        identity: &NodeIdentity,
        pinned: &PublicIdentity,
        mode: Mode,
    ) -> Result<Self> {
        pinned.verify()?;
        let preamble = Preamble {
            mode,
            locator: Encoded([0; 16]),
        }
        .encode();
        let prologue = [PROLOGUE, &preamble].concat();
        let offer = Offer::new()?;
        let mut noise = builder(RECONNECT_PATTERN, identity, &prologue)?
            .remote_public_key(&pinned.x25519_public.0)?
            .build_initiator()?;
        frames.send(preamble).await?;
        let first = [identity.public().payload().as_slice(), offer.share()].concat();
        send_handshake(&mut frames, &mut noise, &first).await?;
        let payload = read_answer(&mut frames, &mut noise, offer).await?;
        let peer = PublicIdentity::from_payload(&payload, noise.get_remote_static())?;
        if &peer != pinned {
            return Err(LinkError::Authentication);
        }
        let mut records = SecureRecords::new(frames, noise.into_transport_mode()?);
        node_confirmation(&mut records, identity.public(), &peer).await?;
        Ok(Self {
            records,
            peer,
            local: identity.public().clone(),
            node: true,
            permit: None,
        })
    }
}

pub struct Acceptor<A> {
    identity: NodeIdentity,
    authenticator: A,
    handshakes: Arc<AtomicUsize>,
    links: Arc<AtomicUsize>,
    #[cfg(test)]
    answered: AtomicUsize,
}

impl<A: HubAuthenticator> Acceptor<A> {
    pub fn new(identity: NodeIdentity, authenticator: A) -> Self {
        Self {
            identity,
            authenticator,
            handshakes: Arc::default(),
            links: Arc::default(),
            #[cfg(test)]
            answered: AtomicUsize::new(0),
        }
    }

    pub fn identity(&self) -> &PublicIdentity {
        self.identity.public()
    }

    pub async fn accept(&self, frames: Frames) -> Result<Session> {
        self.accept_with(frames, &self.authenticator).await
    }

    pub async fn accept_with(
        &self,
        frames: Frames,
        authenticator: &impl HubAuthenticator,
    ) -> Result<Session> {
        let _handshake = Permit::acquire(&self.handshakes, MAX_HANDSHAKES)?;
        let permit = Permit::acquire(&self.links, MAX_LINKS)?;
        deadline(self.authenticate(frames, permit, false, authenticator)).await
    }

    pub async fn accept_local(
        &self,
        frames: VerifiedLocalFrames,
        auto_local: bool,
    ) -> Result<Session> {
        if !auto_local {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        let _handshake = Permit::acquire(&self.handshakes, MAX_HANDSHAKES)?;
        let permit = Permit::acquire(&self.links, MAX_LINKS)?;
        deadline(self.authenticate(frames.0, permit, true, &self.authenticator)).await
    }

    async fn authenticate(
        &self,
        mut frames: Frames,
        permit: Permit,
        local: bool,
        authenticator: &impl HubAuthenticator,
    ) -> Result<Session> {
        let preamble = receive(&mut frames).await?;
        let parsed = Preamble::decode(&preamble)?;
        if (parsed.mode == Mode::Local) != local {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        let prologue = [PROLOGUE, &preamble].concat();
        let pair = parsed.mode == Mode::Pair;
        let psk = if pair {
            Some(authenticator.invitation(&parsed.locator).await?)
        } else {
            None
        };
        let pattern = if pair {
            PAIR_PATTERN
        } else {
            RECONNECT_PATTERN
        };
        let builder = builder(pattern, &self.identity, &prologue)?;
        let mut noise = match &psk {
            Some(psk) => builder.psk(INVITATION_PSK_SLOT, psk)?,
            None => builder,
        }
        .build_responder()?;
        let first = read_handshake(&mut frames, &mut noise).await?;
        let (peer, told) = if pair {
            self.answer(&mut frames, &mut noise, &first).await?;
            let payload = read_handshake(&mut frames, &mut noise).await?;
            let peer = PublicIdentity::from_payload(&payload, noise.get_remote_static())?;
            let told = told_refusal(authenticator.commit_pair(&parsed.locator, &peer).await)?;
            (peer, told)
        } else {
            if first.len() != IDENTITY_PAYLOAD_LEN + ENCAPSULATION_KEY_LEN {
                return Err(LinkError::Protocol(INVALID_KEY_SHARE));
            }
            let (payload, share) = first.split_at(IDENTITY_PAYLOAD_LEN);
            let peer = PublicIdentity::from_payload(payload, noise.get_remote_static())?;
            let told = if local {
                if &peer != self.identity.public() {
                    return Err(LinkError::Authentication);
                }
                None
            } else {
                told_refusal(authenticator.authorize(&peer).await)?
            };
            self.answer(&mut frames, &mut noise, share).await?;
            (peer, told)
        };
        let mut records = SecureRecords::new(frames, noise.into_transport_mode()?);
        if let Some(code) = told {
            send_json(&mut records, &Confirmation::Closed { code: code.clone() }).await?;
            return Err(LinkError::Closed(code));
        }
        send_json(
            &mut records,
            &Confirmation::Authenticated {
                node_key: peer.ed25519_public.clone(),
                hub_key: self.identity.public().ed25519_public.clone(),
            },
        )
        .await?;
        if !matches!(
            read_confirmation(&mut records).await?,
            Confirmation::AuthenticatedAck
        ) {
            return Err(LinkError::Authentication);
        }
        if !local {
            authenticator.authorize(&peer).await?;
        }
        Ok(Session {
            records,
            peer,
            local: self.identity.public().clone(),
            node: false,
            permit: Some(permit),
        })
    }

    /// Encapsulates to the initiator's `share` and sends the ciphertext
    /// ahead of the handshake message it keys.
    async fn answer(
        &self,
        frames: &mut Frames,
        noise: &mut HandshakeState,
        share: &[u8],
    ) -> Result<()> {
        let (ciphertext, psk) = hybrid::answer(share)?;
        #[cfg(test)]
        self.answered.fetch_add(1, Ordering::Relaxed);
        noise.set_psk(KEM_PSK_SLOT, psk.as_slice())?;
        send_message(frames, noise, ciphertext, &self.identity.public().payload()).await
    }
}

pub(crate) struct Permit(Arc<AtomicUsize>);

impl Permit {
    pub(crate) fn acquire(counter: &Arc<AtomicUsize>, maximum: usize) -> Result<Self> {
        counter
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < maximum).then_some(count + 1)
            })
            .map_err(|_| LinkError::Closed(CloseCode::SlowConsumer))?;
        Ok(Self(counter.clone()))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Serialize, Deserialize)]
struct VersionedConfirmation {
    v: u16,
    #[serde(flatten)]
    message: Confirmation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Confirmation {
    Authenticated {
        node_key: PublicKey,
        hub_key: PublicKey,
    },
    AuthenticatedAck,
    Closed {
        code: CloseCode,
    },
}

/// The refusal the hub tells a node whose keys the handshake proved, when
/// its `verdict` revoked or removed the node. Any other refusal fails the
/// handshake untold, so a stranger cannot learn which keys the hub knows.
fn told_refusal(verdict: Result<()>) -> Result<Option<CloseCode>> {
    match verdict {
        Ok(()) => Ok(None),
        Err(LinkError::Closed(code @ (CloseCode::Revoked | CloseCode::Removed))) => Ok(Some(code)),
        Err(refusal) => Err(refusal),
    }
}

/// What a link that ended before the hub's first handshake message means
/// to a pairing node: the hub refused the invitation, as it closes the link
/// untold on one it does not hold.
fn refused_invitation(error: LinkError) -> LinkError {
    match error {
        LinkError::Io(_) | LinkError::Closed(CloseCode::LinkLost) => LinkError::InvitationRefused,
        error => error,
    }
}

async fn send_json(records: &mut SecureRecords, message: &Confirmation) -> Result<()> {
    let mut json = serde_json::to_value(message)?;
    json["v"] = HANDSHAKE_VERSION.into();
    records.send(serde_json::to_vec(&json)?.into()).await
}

async fn read_confirmation(records: &mut SecureRecords) -> Result<Confirmation> {
    let record = records
        .next()
        .await
        .ok_or(LinkError::Closed(CloseCode::LinkLost))??;
    if record.len() > MAX_HANDSHAKE {
        return Err(LinkError::Oversized);
    }
    let parsed: VersionedConfirmation = serde_json::from_slice(&record)?;
    if parsed.v != HANDSHAKE_VERSION {
        return Err(LinkError::Closed(CloseCode::VersionMismatch));
    }
    Ok(parsed.message)
}

async fn node_confirmation(
    records: &mut SecureRecords,
    identity: &PublicIdentity,
    peer: &PublicIdentity,
) -> Result<()> {
    match read_confirmation(records).await? {
        Confirmation::Authenticated { node_key, hub_key }
            if node_key == identity.ed25519_public && hub_key == peer.ed25519_public =>
        {
            Ok(())
        }
        Confirmation::Closed { code } => Err(LinkError::Closed(code)),
        _ => Err(LinkError::Authentication),
    }
}

async fn receive(frames: &mut Frames) -> Result<Bytes> {
    let bytes = frames
        .next()
        .await
        .ok_or(LinkError::Closed(CloseCode::LinkLost))??;
    if bytes.len() > MAX_HANDSHAKE {
        return Err(LinkError::Oversized);
    }
    Ok(bytes)
}

fn builder<'a>(
    pattern: &str,
    identity: &'a NodeIdentity,
    prologue: &'a [u8],
) -> Result<Builder<'a>> {
    let builder = Builder::new(pattern.parse()?)
        .local_private_key(identity.private_key())?
        .prologue(prologue)?;
    #[cfg(test)]
    let builder = match &identity.fixed_ephemeral {
        Some(key) => builder.fixed_ephemeral_key_for_testing_only(key),
        None => builder,
    };
    Ok(builder)
}

async fn send_handshake(
    frames: &mut Frames,
    noise: &mut HandshakeState,
    payload: &[u8],
) -> Result<()> {
    send_message(frames, noise, Vec::new(), payload).await
}

/// Sends one handshake record: `prefix`, then the handshake message.
async fn send_message(
    frames: &mut Frames,
    noise: &mut HandshakeState,
    prefix: Vec<u8>,
    payload: &[u8],
) -> Result<()> {
    let start = prefix.len();
    let mut record = prefix;
    record.resize(MAX_HANDSHAKE, 0);
    let length = noise.write_message(payload, &mut record[start..])?;
    record.truncate(start + length);
    frames.send(record.into()).await
}

async fn read_handshake(frames: &mut Frames, noise: &mut HandshakeState) -> Result<Vec<u8>> {
    let record = receive(frames).await?;
    read_message(noise, &record)
}

/// Reads the responder's record: the ciphertext for `offer`, whose secret
/// keys the handshake message after it.
async fn read_answer(
    frames: &mut Frames,
    noise: &mut HandshakeState,
    offer: Offer,
) -> Result<Vec<u8>> {
    let record = receive(frames).await?;
    let (ciphertext, message) = record
        .split_at_checked(CIPHERTEXT_LEN)
        .ok_or(LinkError::Protocol(INVALID_KEY_SHARE))?;
    noise.set_psk(KEM_PSK_SLOT, offer.accept(ciphertext)?.as_slice())?;
    read_message(noise, message)
}

fn read_message(noise: &mut HandshakeState, message: &[u8]) -> Result<Vec<u8>> {
    let mut buffer = vec![0; MAX_HANDSHAKE];
    let length = noise.read_message(message, &mut buffer)?;
    buffer.truncate(length);
    Ok(buffer)
}

pub(crate) async fn deadline<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    match select(Box::pin(future), Box::pin(Timer::after(HANDSHAKE_DEADLINE))).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(LinkError::Timeout),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    use std::{
        pin::Pin,
        sync::Mutex,
        task::{Context, Poll},
    };

    use futures::{Sink, Stream};
    use snow::{Error as NoiseError, error::StateProblem};
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::*;
    use crate::{HubTrust, hybrid::tests::psk_for, transport::memory_pair};

    const NOW_MS: u64 = 1;
    const HUB_ADDRESS: &str = "ws://hub.caudra.test/link";
    #[cfg(unix)]
    const DIRECTORY_MODE: u32 = 0o700;
    const NODE_EPHEMERAL: [u8; 32] = [7; 32];
    const HUB_EPHEMERAL: [u8; 32] = [9; 32];
    const GUESSED_PSK: [u8; 32] = [5; 32];
    const CLASSICAL_HANDSHAKE_VERSION: u16 = 8;
    const CLASSICAL_RECONNECT_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
    const CLASSICAL_PAIR_PATTERN: &str = "Noise_XXpsk3_25519_ChaChaPoly_SHA256";
    const CONFIRMATION: &[u8] = b"\"type\":\"authenticated\"";
    const CLASSICAL_RECORD: &[u8] = b"recorded today";

    #[derive(Default)]
    struct Calls {
        authorize: AtomicUsize,
        commit_pair: AtomicUsize,
    }

    struct Authority {
        locator: Locator,
        psk: [u8; 32],
        node: PublicIdentity,
        calls: Arc<Calls>,
    }

    impl HubAuthenticator for Authority {
        fn invitation<'a>(&'a self, locator: &'a Locator) -> BoxFuture<'a, Result<[u8; 32]>> {
            Box::pin(async move {
                if *locator == self.locator {
                    Ok(self.psk)
                } else {
                    Err(LinkError::Authentication)
                }
            })
        }

        fn commit_pair<'a>(
            &'a self,
            _locator: &'a Locator,
            _peer: &'a PublicIdentity,
        ) -> BoxFuture<'a, Result<()>> {
            self.calls.commit_pair.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(()) })
        }

        fn authorize<'a>(&'a self, peer: &'a PublicIdentity) -> BoxFuture<'a, Result<()>> {
            self.calls.authorize.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                if *peer == self.node {
                    Ok(())
                } else {
                    Err(LinkError::Authentication)
                }
            })
        }
    }

    /// A node and its hub whose X25519 keys, ephemeral ones included, a
    /// recording attacker may be handed.
    struct Fixture {
        node: NodeIdentity,
        hub: Acceptor<Authority>,
        calls: Arc<Calls>,
        invitation: Invitation,
        trust: HubTrust,
        _directory: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let mut node = NodeIdentity::generate().unwrap();
            node.fixed_ephemeral = Some(NODE_EPHEMERAL);
            let mut hub = NodeIdentity::generate().unwrap();
            hub.fixed_ephemeral = Some(HUB_EPHEMERAL);
            let invitation =
                Invitation::generate(Url::parse(HUB_ADDRESS).unwrap(), hub.public().fingerprint())
                    .unwrap();
            let calls = Arc::new(Calls::default());
            let authority = Authority {
                locator: invitation.locator.clone(),
                psk: invitation.psk().unwrap(),
                node: node.public().clone(),
                calls: calls.clone(),
            };
            let builder = &mut tempfile::Builder::new();
            #[cfg(unix)]
            builder.permissions(Permissions::from_mode(DIRECTORY_MODE));
            let directory = builder.tempdir().unwrap();
            Self {
                node,
                hub: Acceptor::new(hub, authority),
                calls,
                invitation,
                trust: HubTrust::open(directory.path()).unwrap(),
                _directory: directory,
            }
        }

        async fn run(
            &self,
            mode: &Mode,
            node: &NodeIdentity,
            (node_frames, hub_frames): (Frames, Frames),
        ) -> (Result<Session>, Result<Session>) {
            let node_side = deadline(async {
                match mode {
                    Mode::Pair => {
                        Session::pair(node_frames, node, &self.invitation, &self.trust, NOW_MS)
                            .await
                    }
                    _ => {
                        let mut session = Session::initiate_ik(
                            node_frames,
                            node,
                            self.hub.identity(),
                            mode.clone(),
                        )
                        .await?;
                        send_json(&mut session.records, &Confirmation::AuthenticatedAck).await?;
                        Ok(session)
                    }
                }
            });
            futures::join!(node_side, self.hub.accept(hub_frames))
        }

        async fn recorded(&self, mode: &Mode) -> Transcript {
            let (node_frames, hub_frames) = memory_pair();
            let (node_frames, transcript) = Tap::wrap(node_frames, None);
            let (node, hub) = self.run(mode, &self.node, (node_frames, hub_frames)).await;
            node.unwrap();
            hub.unwrap();
            transcript
        }

        fn answered(&self) -> usize {
            self.hub.answered.load(Ordering::Relaxed)
        }
    }

    #[derive(Clone, Default)]
    struct Transcript {
        sent: Arc<Mutex<Vec<Bytes>>>,
        received: Arc<Mutex<Vec<Bytes>>>,
    }

    impl Transcript {
        fn sent(&self) -> Vec<Bytes> {
            self.sent.lock().unwrap().clone()
        }

        fn received(&self) -> Vec<Bytes> {
            self.received.lock().unwrap().clone()
        }
    }

    /// Frames that record what passes them, and flip one byte of the sent
    /// record `tamper` names by its index and offset.
    struct Tap {
        inner: Frames,
        transcript: Transcript,
        tamper: Option<(usize, usize)>,
    }

    impl Tap {
        fn wrap(inner: Frames, tamper: Option<(usize, usize)>) -> (Frames, Transcript) {
            let transcript = Transcript::default();
            let tap = Self {
                inner,
                transcript: transcript.clone(),
                tamper,
            };
            (Box::new(tap), transcript)
        }
    }

    impl Stream for Tap {
        type Item = Result<Bytes>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let polled = Pin::new(&mut self.inner).poll_next(cx);
            if let Poll::Ready(Some(Ok(record))) = &polled {
                self.transcript
                    .received
                    .lock()
                    .unwrap()
                    .push(record.clone());
            }
            polled
        }
    }

    impl Sink<Bytes> for Tap {
        type Error = LinkError;

        fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
            Pin::new(&mut self.inner).poll_ready(cx)
        }

        fn start_send(mut self: Pin<&mut Self>, record: Bytes) -> Result<()> {
            let mut sent = self.transcript.sent.lock().unwrap();
            let index = sent.len();
            sent.push(record.clone());
            drop(sent);
            let record = match self.tamper {
                Some((tampered, offset)) if tampered == index => {
                    let mut bytes = record.to_vec();
                    bytes[offset] ^= 1;
                    bytes.into()
                }
                _ => record,
            };
            Pin::new(&mut self.inner).start_send(record)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
            Pin::new(&mut self.inner).poll_close(cx)
        }
    }

    fn invited<'a>(builder: Builder<'a>, invitation: Option<&'a [u8; 32]>) -> Builder<'a> {
        match invitation {
            Some(psk) => builder.psk(INVITATION_PSK_SLOT, psk).unwrap(),
            None => builder,
        }
    }

    /// A node's handshake that pairs with `invitation`'s secret, or else
    /// reconnects to `hub`.
    fn initiator(
        builder: Builder<'_>,
        invitation: Option<&[u8; 32]>,
        hub: &PublicIdentity,
    ) -> HandshakeState {
        match invitation {
            Some(_) => invited(builder, invitation),
            None => builder.remote_public_key(&hub.x25519_public.0).unwrap(),
        }
        .build_initiator()
        .unwrap()
    }

    /// A peer that sends `version`'s preamble and a first message of
    /// `pattern` carrying `payload`, and the error the hub answers with.
    async fn hub_refusal(
        fixture: &Fixture,
        version: u16,
        mode: Mode,
        pattern: &str,
        payload: &[u8],
    ) -> LinkError {
        let pair = mode == Mode::Pair;
        let locator = if pair {
            fixture.invitation.locator.clone()
        } else {
            Encoded([0; 16])
        };
        let mut preamble = Preamble { mode, locator }.encode().to_vec();
        preamble[4..6].copy_from_slice(&version.to_be_bytes());
        let prologue = [PROLOGUE, &preamble].concat();
        let psk = fixture.invitation.psk().unwrap();
        let mut noise = initiator(
            builder(pattern, &fixture.node, &prologue).unwrap(),
            pair.then_some(&psk),
            fixture.hub.identity(),
        );
        let (mut node_frames, hub_frames) = memory_pair();
        node_frames.send(preamble.into()).await.unwrap();
        send_handshake(&mut node_frames, &mut noise, payload)
            .await
            .unwrap();
        match fixture.hub.accept(hub_frames).await {
            Ok(_) => panic!("the hub accepted a peer it must refuse"),
            Err(error) => error,
        }
    }

    #[tokio::test]
    async fn a_classical_reconnect_is_dropped_at_its_preamble() {
        let fixture = Fixture::new();
        let payload = fixture.node.public().payload();

        let refused = hub_refusal(
            &fixture,
            CLASSICAL_HANDSHAKE_VERSION,
            Mode::Reconnect,
            CLASSICAL_RECONNECT_PATTERN,
            &payload,
        )
        .await;

        assert!(matches!(
            refused,
            LinkError::Closed(CloseCode::VersionMismatch)
        ));
        assert_eq!(fixture.calls.authorize.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.answered(), 0);
    }

    #[tokio::test]
    async fn a_classical_pairing_is_dropped_at_its_preamble_and_keeps_the_invitation() {
        let fixture = Fixture::new();

        let refused = hub_refusal(
            &fixture,
            CLASSICAL_HANDSHAKE_VERSION,
            Mode::Pair,
            CLASSICAL_PAIR_PATTERN,
            &[],
        )
        .await;

        assert!(matches!(
            refused,
            LinkError::Closed(CloseCode::VersionMismatch)
        ));
        assert_eq!(fixture.calls.commit_pair.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.answered(), 0);
        fixture.recorded(&Mode::Pair).await;
        assert_eq!(fixture.calls.commit_pair.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_classical_pattern_under_the_current_preamble_fails_authentication() {
        let fixture = Fixture::new();
        let payload = fixture.node.public().payload();

        let refused = hub_refusal(
            &fixture,
            HANDSHAKE_VERSION,
            Mode::Reconnect,
            CLASSICAL_RECONNECT_PATTERN,
            &payload,
        )
        .await;

        assert!(matches!(refused, LinkError::Authentication));
        assert_eq!(fixture.calls.authorize.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.answered(), 0);
    }

    #[test_case(Mode::Reconnect, RECONNECT_PATTERN ; "reconnect")]
    #[test_case(Mode::Pair, PAIR_PATTERN ; "pairing")]
    #[tokio::test]
    async fn a_first_message_without_a_key_share_is_refused_before_any_work(
        mode: Mode,
        pattern: &str,
    ) {
        let fixture = Fixture::new();
        let payload = match mode {
            Mode::Pair => Vec::new(),
            _ => fixture.node.public().payload(),
        };

        let refused = hub_refusal(&fixture, HANDSHAKE_VERSION, mode, pattern, &payload).await;

        assert!(matches!(refused, LinkError::Protocol(INVALID_KEY_SHARE)));
        assert_eq!(fixture.calls.authorize.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.calls.commit_pair.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.answered(), 0);
    }

    #[tokio::test]
    async fn a_stranger_costs_the_hub_no_encapsulation() {
        let fixture = Fixture::new();
        let stranger = NodeIdentity::generate().unwrap();

        let (_, hub) = fixture
            .run(&Mode::Reconnect, &stranger, memory_pair())
            .await;

        assert!(matches!(hub, Err(LinkError::Authentication)));
        assert_eq!(fixture.answered(), 0);
    }

    #[tokio::test]
    async fn an_unknown_invitation_costs_the_hub_no_encapsulation() {
        let mut fixture = Fixture::new();
        fixture.invitation = Invitation::generate(
            Url::parse(HUB_ADDRESS).unwrap(),
            fixture.invitation.hub.clone(),
        )
        .unwrap();

        let (node, hub) = fixture.run(&Mode::Pair, &fixture.node, memory_pair()).await;

        assert!(matches!(hub, Err(LinkError::Authentication)));
        assert!(matches!(node, Err(LinkError::InvitationRefused)));
        assert_eq!(fixture.answered(), 0);
    }

    #[test_case(Mode::Reconnect, true, 1, 100 ; "reconnect_first_message")]
    #[test_case(Mode::Pair, true, 1, 40 ; "pairing_key_share")]
    #[test_case(Mode::Reconnect, false, 0, 0 ; "reconnect_ciphertext")]
    #[test_case(Mode::Pair, false, 0, 0 ; "pairing_ciphertext")]
    #[tokio::test]
    async fn a_changed_handshake_byte_fails_both_sides(
        mode: Mode,
        from_node: bool,
        record: usize,
        offset: usize,
    ) {
        let fixture = Fixture::new();
        let (node_frames, hub_frames) = memory_pair();
        let tamper = Some((record, offset));
        let frames = if from_node {
            (Tap::wrap(node_frames, tamper).0, hub_frames)
        } else {
            (node_frames, Tap::wrap(hub_frames, tamper).0)
        };

        let (node, hub) = fixture.run(&mode, &fixture.node, frames).await;

        let (reader, writer) = if from_node {
            (hub.err(), node.err())
        } else {
            (node.err(), hub.err())
        };
        assert!(
            matches!(reader, Some(LinkError::Authentication)),
            "{reader:?}"
        );
        assert!(writer.is_some());
    }

    #[test_case(Mode::Reconnect, &[PREAMBLE_LEN, 1376], &[1232] ; "reconnect")]
    #[test_case(Mode::Pair, &[PREAMBLE_LEN, 1232, 160], &[1280] ; "pairing")]
    #[tokio::test]
    async fn handshake_records_have_their_documented_sizes(
        mode: Mode,
        sent: &[usize],
        received: &[usize],
    ) {
        let transcript = Fixture::new().recorded(&mode).await;
        let lengths = |records: Vec<Bytes>, count: usize| -> Vec<usize> {
            records.iter().take(count).map(Bytes::len).collect()
        };

        assert_eq!(lengths(transcript.sent(), sent.len()), sent);
        assert_eq!(lengths(transcript.received(), received.len()), received);
        assert!(
            sent.iter()
                .chain(received)
                .all(|length| *length <= MAX_HANDSHAKE)
        );
    }

    /// Plays an attacker who recorded a link and later learned every
    /// X25519 private key, and, for a pairing, the invitation too. Each
    /// attempt replays the node's side of the handshake, which only the
    /// secret of the ML-KEM exchange keeps from reading the hub's answer.
    #[test_case(Mode::Reconnect ; "reconnect")]
    #[test_case(Mode::Pair ; "pairing")]
    #[tokio::test]
    async fn a_recording_stays_sealed_without_the_kem_secret(mode: Mode) {
        let fixture = Fixture::new();
        let transcript = fixture.recorded(&mode).await;
        let (sent, received) = (transcript.sent(), transcript.received());
        let pair = mode == Mode::Pair;
        let pattern = if pair {
            PAIR_PATTERN
        } else {
            RECONNECT_PATTERN
        };
        let prologue = [PROLOGUE, &sent[0]].concat();
        let psk = fixture.invitation.psk().unwrap();
        let psk = pair.then_some(&psk);
        let mut hub_side = invited(
            builder(pattern, &fixture.hub.identity, &prologue).unwrap(),
            psk,
        )
        .build_responder()
        .unwrap();
        let first = read_message(&mut hub_side, &sent[1]).unwrap();
        let share = if pair {
            &first[..]
        } else {
            &first[IDENTITY_PAYLOAD_LEN..]
        };
        let replay = || {
            let mut node_side = initiator(
                builder(pattern, &fixture.node, &prologue).unwrap(),
                psk,
                fixture.hub.identity(),
            );
            let mut first_message = vec![0; MAX_HANDSHAKE];
            let length = node_side.write_message(&first, &mut first_message).unwrap();
            assert_eq!(first_message[..length], sent[1]);
            node_side
        };
        let answer = &received[0][CIPHERTEXT_LEN..];
        let mut buffer = vec![0; MAX_HANDSHAKE];

        let without_psk = replay().read_message(answer, &mut buffer);
        let mut guessing = replay();
        guessing.set_psk(KEM_PSK_SLOT, &GUESSED_PSK).unwrap();
        let guessed = guessing.read_message(answer, &mut buffer);

        assert!(matches!(
            without_psk,
            Err(NoiseError::State(StateProblem::MissingPsk))
        ));
        assert!(matches!(guessed, Err(NoiseError::Decrypt)));
        let mut knowing = replay();
        knowing
            .set_psk(KEM_PSK_SLOT, &psk_for(share).unwrap())
            .unwrap();
        assert_eq!(
            read_message(&mut knowing, answer).unwrap(),
            fixture.hub.identity().payload()
        );
        if pair {
            let mut last = vec![0; MAX_HANDSHAKE];
            let length = knowing
                .write_message(&fixture.node.public().payload(), &mut last)
                .unwrap();
            assert_eq!(last[..length], sent[2]);
        }
        let mut transport = knowing.into_transport_mode().unwrap();
        let length = transport.read_message(&received[1], &mut buffer).unwrap();
        assert!(
            buffer[..length]
                .windows(CONFIRMATION.len())
                .any(|window| window == CONFIRMATION)
        );
    }

    #[tokio::test]
    async fn reconnects_with_the_same_x25519_keys_seal_differently() {
        let fixture = Fixture::new();

        let first = fixture.recorded(&Mode::Reconnect).await.received();
        let second = fixture.recorded(&Mode::Reconnect).await.received();

        let ephemeral = CIPHERTEXT_LEN..CIPHERTEXT_LEN + NODE_EPHEMERAL.len();
        assert_eq!(first[0][ephemeral.clone()], second[0][ephemeral.clone()]);
        assert_ne!(first[0][ephemeral.end..], second[0][ephemeral.end..]);
        assert_ne!(first[1], second[1]);
    }

    /// The attack the ML-KEM secret defeats: with the same X25519 keys a
    /// classical handshake seals the same way, and whoever learns the keys
    /// replays it and reads what followed.
    #[test]
    fn a_classical_recording_opens_to_whoever_learns_the_x25519_keys() {
        let node = NodeIdentity::generate().unwrap();
        let hub = NodeIdentity::generate().unwrap();
        let run = || {
            let mut initiator = Builder::new(CLASSICAL_RECONNECT_PATTERN.parse().unwrap())
                .local_private_key(node.private_key())
                .unwrap()
                .remote_public_key(&hub.public().x25519_public.0)
                .unwrap()
                .fixed_ephemeral_key_for_testing_only(&NODE_EPHEMERAL)
                .build_initiator()
                .unwrap();
            let mut responder = Builder::new(CLASSICAL_RECONNECT_PATTERN.parse().unwrap())
                .local_private_key(hub.private_key())
                .unwrap()
                .fixed_ephemeral_key_for_testing_only(&HUB_EPHEMERAL)
                .build_responder()
                .unwrap();
            let (mut first, mut second, mut record) = (
                vec![0; MAX_HANDSHAKE],
                vec![0; MAX_HANDSHAKE],
                vec![0; MAX_HANDSHAKE],
            );
            let length = initiator.write_message(&[], &mut first).unwrap();
            first.truncate(length);
            read_message(&mut responder, &first).unwrap();
            let length = responder.write_message(&[], &mut second).unwrap();
            second.truncate(length);
            read_message(&mut initiator, &second).unwrap();
            let length = responder
                .into_transport_mode()
                .unwrap()
                .write_message(CLASSICAL_RECORD, &mut record)
                .unwrap();
            record.truncate(length);
            (
                [first, second, record],
                initiator.into_transport_mode().unwrap(),
            )
        };

        let (recorded, _) = run();
        let (replayed, mut attacker) = run();

        assert_eq!(recorded, replayed);
        let mut read = vec![0; MAX_HANDSHAKE];
        let length = attacker.read_message(&recorded[2], &mut read).unwrap();
        assert_eq!(&read[..length], CLASSICAL_RECORD);
    }
}
