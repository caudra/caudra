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
    CloseCode, HubAddress, HubPin, HubPins, Invitation, LinkError, MAX_HANDSHAKE, Management,
    NodeIdentity, PublicIdentity, PublicKey, Result, TrustState,
    identity::{Encoded, Locator, PAIR_PATTERN},
    secure::SecureRecords,
    transport::{Frames, VerifiedLocalFrames},
};

pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
/// How long a link or session gets to send what it holds and close its
/// transport before it is dropped.
pub const CLOSE_DEADLINE: Duration = Duration::from_secs(2);
pub const MAX_HANDSHAKES: usize = 8;
pub const MAX_LINKS: usize = 32;
const RECONNECT_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
const PREAMBLE_LEN: usize = 4 + 2 + 1 + 16;
const PROLOGUE: &[u8] = b"caudra-link-v1";
/// The version a link's preamble and handshake confirmations carry. It
/// stays put as [`crate::WIRE_VERSION`] rises, so peers of two wire
/// versions still authenticate each other, and a hub knows which node it
/// refuses as `version_mismatch` once their hellos disagree.
const HANDSHAKE_VERSION: u16 = 8;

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
        deadline(async {
            let preamble = Preamble {
                mode: Mode::Pair,
                locator: invitation.locator.clone(),
            }
            .encode();
            let prologue = [PROLOGUE, &preamble].concat();
            let psk = invitation.psk()?;
            let mut noise = Builder::new(PAIR_PATTERN.parse()?)
                .local_private_key(identity.private_key())?
                .prologue(&prologue)?
                .psk(3, &psk)?
                .build_initiator()?;
            let mut frames = frames;
            frames.send(preamble).await?;
            send_handshake(&mut frames, &mut noise, &[])
                .await
                .map_err(refused_invitation)?;
            let payload = read_handshake(&mut frames, &mut noise)
                .await
                .map_err(refused_invitation)?;
            let peer = PublicIdentity::from_payload(&payload, noise.get_remote_static())?;
            if peer.fingerprint() != invitation.hub {
                return Err(LinkError::Authentication);
            }
            let mut pin = HubPin {
                id: peer.fingerprint().to_string(),
                url: invitation.dial_address().to_string(),
                url_kind: invitation.kind().clone(),
                addresses: vec![HubAddress::new(
                    invitation.dial_address().clone(),
                    invitation.kind().clone(),
                )?],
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
        let mut noise = Builder::new(RECONNECT_PATTERN.parse()?)
            .local_private_key(identity.private_key())?
            .remote_public_key(&pinned.x25519_public.0)?
            .prologue(&prologue)?
            .build_initiator()?;
        frames.send(preamble).await?;
        send_handshake(&mut frames, &mut noise, &identity.public().payload()).await?;
        let payload = read_handshake(&mut frames, &mut noise).await?;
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
}

impl<A: HubAuthenticator> Acceptor<A> {
    pub fn new(identity: NodeIdentity, authenticator: A) -> Self {
        Self {
            identity,
            authenticator,
            handshakes: Arc::default(),
            links: Arc::default(),
        }
    }

    pub fn identity(&self) -> &PublicIdentity {
        self.identity.public()
    }

    pub async fn accept(&self, frames: Frames) -> Result<Session> {
        let _handshake = Permit::acquire(&self.handshakes, MAX_HANDSHAKES)?;
        let permit = Permit::acquire(&self.links, MAX_LINKS)?;
        deadline(self.authenticate(frames, permit, false)).await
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
        deadline(self.authenticate(frames.0, permit, true)).await
    }

    async fn authenticate(
        &self,
        mut frames: Frames,
        permit: Permit,
        local: bool,
    ) -> Result<Session> {
        let preamble = receive(&mut frames).await?;
        let parsed = Preamble::decode(&preamble)?;
        if (parsed.mode == Mode::Local) != local {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        let prologue = [PROLOGUE, &preamble].concat();
        let pair = parsed.mode == Mode::Pair;
        let psk = if pair {
            Some(self.authenticator.invitation(&parsed.locator).await?)
        } else {
            None
        };
        let builder = Builder::new(
            if pair {
                PAIR_PATTERN
            } else {
                RECONNECT_PATTERN
            }
            .parse()?,
        )
        .local_private_key(self.identity.private_key())?
        .prologue(&prologue)?;
        let mut noise = match &psk {
            Some(psk) => builder.psk(3, psk)?,
            None => builder,
        }
        .build_responder()?;
        let first = read_handshake(&mut frames, &mut noise).await?;
        let (peer, told) = if pair {
            if !first.is_empty() {
                return Err(LinkError::Protocol("unexpected initial payload"));
            }
            send_handshake(&mut frames, &mut noise, &self.identity.public().payload()).await?;
            let payload = read_handshake(&mut frames, &mut noise).await?;
            let peer = PublicIdentity::from_payload(&payload, noise.get_remote_static())?;
            let told = told_refusal(self.authenticator.commit_pair(&parsed.locator, &peer).await)?;
            (peer, told)
        } else {
            let peer = PublicIdentity::from_payload(&first, noise.get_remote_static())?;
            let told = if local {
                if &peer != self.identity.public() {
                    return Err(LinkError::Authentication);
                }
                None
            } else {
                told_refusal(self.authenticator.authorize(&peer).await)?
            };
            send_handshake(&mut frames, &mut noise, &self.identity.public().payload()).await?;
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
            self.authenticator.authorize(&peer).await?;
        }
        Ok(Session {
            records,
            peer,
            local: self.identity.public().clone(),
            node: false,
            permit: Some(permit),
        })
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

async fn send_handshake(
    frames: &mut Frames,
    noise: &mut HandshakeState,
    payload: &[u8],
) -> Result<()> {
    let mut buffer = vec![0; MAX_HANDSHAKE];
    let length = noise.write_message(payload, &mut buffer)?;
    buffer.truncate(length);
    frames.send(buffer.into()).await
}

async fn read_handshake(frames: &mut Frames, noise: &mut HandshakeState) -> Result<Vec<u8>> {
    let record = receive(frames).await?;
    let mut buffer = vec![0; MAX_HANDSHAKE];
    let length = noise.read_message(&record, &mut buffer)?;
    buffer.truncate(length);
    Ok(buffer)
}

pub(crate) async fn deadline<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    match select(Box::pin(future), Box::pin(Timer::after(HANDSHAKE_DEADLINE))).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(LinkError::Timeout),
    }
}
