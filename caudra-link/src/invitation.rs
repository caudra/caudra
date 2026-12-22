use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use futures::io::{AsyncRead, AsyncReadExt};
use ring::{
    hkdf,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    collections::HashMap,
    io::Read,
    time::{Duration, Instant},
};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    AddressKind, LinkError, Result,
    identity::{Encoded, Locator, NodeId, PublicKey, fingerprint_node_id, random_id},
};

pub const INVITATION_TTL: Duration = Duration::from_secs(5 * 60);
const HKDF_SALT: &[u8] = b"caudra-link-v1/pair";
const HKDF_INFO: &[u8] = b"caudra-link-v1/pairing-psk";
const MAX_INVITATION: usize = 2048;
const COMPUTER_INVITATION_VERSION: u8 = 1;
const COMPUTER_INVITATION_LEN: usize = 1 + 16 + 32 + 32;

pub struct ComputerInvitation {
    pub(crate) locator: Locator,
    pub(crate) hub: PublicKey,
    secret: Zeroizing<[u8; 32]>,
}

impl ComputerInvitation {
    pub async fn receive(reader: &mut (impl AsyncRead + Unpin)) -> Result<Self> {
        let mut bytes = Zeroizing::new([0; COMPUTER_INVITATION_LEN]);
        reader.read_exact(bytes.as_mut_slice()).await?;
        Self::decode(bytes.as_slice())
    }

    pub fn read_from(reader: &mut impl Read) -> Result<Self> {
        let mut bytes = Zeroizing::new([0; COMPUTER_INVITATION_LEN]);
        reader.read_exact(bytes.as_mut_slice())?;
        Self::decode(bytes.as_slice())
    }

    pub fn generate(hub: PublicKey) -> Result<Self> {
        let mut secret = Zeroizing::new([0; 32]);
        SystemRandom::new()
            .fill(secret.as_mut())
            .map_err(|_| LinkError::Authentication)?;
        Ok(Self {
            locator: random_id()?,
            hub,
            secret,
        })
    }

    pub fn hub_id(&self) -> NodeId {
        fingerprint_node_id(&self.hub)
    }

    pub fn encode(&self) -> Zeroizing<[u8; COMPUTER_INVITATION_LEN]> {
        let mut bytes = Zeroizing::new([0; COMPUTER_INVITATION_LEN]);
        bytes[0] = COMPUTER_INVITATION_VERSION;
        let rest = &mut bytes[1..];
        let (locator, rest) = rest.split_at_mut(self.locator.0.len());
        let (hub, secret) = rest.split_at_mut(self.hub.0.len());
        locator.copy_from_slice(&self.locator.0);
        hub.copy_from_slice(&self.hub.0);
        secret.copy_from_slice(self.secret.as_ref());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let [COMPUTER_INVITATION_VERSION, rest @ ..] = bytes else {
            return Err(LinkError::Invitation);
        };
        let (locator, rest) = rest.split_first_chunk().ok_or(LinkError::Invitation)?;
        let (hub, secret) = rest.split_first_chunk().ok_or(LinkError::Invitation)?;
        Ok(Self {
            locator: Encoded(*locator),
            hub: Encoded(*hub),
            secret: Zeroizing::new(secret.try_into().map_err(|_| LinkError::Invitation)?),
        })
    }

    pub(crate) fn psk(&self) -> Result<[u8; 32]> {
        pairing_psk(&self.secret)
    }
}

pub struct Invitation {
    pub locator: Locator,
    pub hub: PublicKey,
    secret: [u8; 32],
    address: Url,
    kind: AddressKind,
}

impl Invitation {
    pub fn generate(address: Url, hub: PublicKey) -> Result<Self> {
        let proof = ComputerInvitation::generate(hub)?;
        Ok(Self {
            locator: proof.locator,
            hub: proof.hub,
            secret: *proof.secret,
            address: Self::address(address)?,
            kind: AddressKind::Direct,
        })
    }

    pub(crate) fn address(mut address: Url) -> Result<Url> {
        if !matches!(address.scheme(), "http" | "https" | "ws" | "wss")
            || !address.username().is_empty()
            || address.password().is_some()
        {
            return Err(LinkError::Invitation);
        }
        address.set_fragment(None);
        address.set_query(None);
        address.set_path("/link");
        let scheme = match address.scheme() {
            "http" => "ws",
            "https" => "wss",
            other => other,
        }
        .to_owned();
        address
            .set_scheme(&scheme)
            .map_err(|_| LinkError::Invitation)?;
        Ok(address)
    }

    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > MAX_INVITATION {
            return Err(LinkError::Invitation);
        }
        let address = Url::parse(text).map_err(|_| LinkError::Invitation)?;
        let fragment = address.fragment().ok_or(LinkError::Invitation)?;
        let mut fields = HashMap::new();
        for field in fragment.split('&') {
            let (key, value) = field.split_once('=').ok_or(LinkError::Invitation)?;
            if fields.insert(key, value).is_some() {
                return Err(LinkError::Invitation);
            }
        }
        let kind = match fields.remove("via") {
            None => AddressKind::Direct,
            Some("connect") => AddressKind::Connect,
            Some(_) => return Err(LinkError::Invitation),
        };
        if fields.len() != 4 || fields.get("v") != Some(&"1") {
            return Err(LinkError::Invitation);
        }
        let locator = Locator::parse(fields.get("id").ok_or(LinkError::Invitation)?)
            .map_err(|_| LinkError::Invitation)?;
        let hub = PublicKey::parse(fields.get("hub").ok_or(LinkError::Invitation)?)
            .map_err(|_| LinkError::Invitation)?;
        let secret = BASE64_URL_SAFE_NO_PAD
            .decode(fields.get("secret").ok_or(LinkError::Invitation)?)
            .map_err(|_| LinkError::Invitation)?
            .try_into()
            .map_err(|_| LinkError::Invitation)?;
        let address = Self::address(address)?;
        if kind == AddressKind::Connect && address.scheme() != "wss" {
            return Err(LinkError::Invitation);
        }
        Ok(Self {
            locator,
            hub,
            secret,
            address,
            kind,
        })
    }

    pub fn pairing_url(&self) -> String {
        format!(
            "{}#v=1&id={}&secret={}&hub={}{}",
            self.address,
            self.locator,
            BASE64_URL_SAFE_NO_PAD.encode(self.secret),
            self.hub,
            if self.kind == AddressKind::Connect {
                "&via=connect"
            } else {
                ""
            }
        )
    }

    /// The id of the hub whose key [`Self::hub`] pins.
    pub fn hub_id(&self) -> NodeId {
        fingerprint_node_id(&self.hub)
    }

    pub fn dial_address(&self) -> &Url {
        &self.address
    }

    pub fn kind(&self) -> &AddressKind {
        &self.kind
    }

    pub fn psk(&self) -> Result<[u8; 32]> {
        pairing_psk(&self.secret)
    }

    pub(crate) fn proof(&self) -> ComputerInvitation {
        ComputerInvitation {
            locator: self.locator.clone(),
            hub: self.hub.clone(),
            secret: Zeroizing::new(self.secret),
        }
    }
}

fn pairing_psk(secret: &[u8; 32]) -> Result<[u8; 32]> {
    let extracted = hkdf::Salt::new(hkdf::HKDF_SHA256, HKDF_SALT).extract(secret);
    let mut psk = [0; 32];
    extracted
        .expand(&[HKDF_INFO], hkdf::HKDF_SHA256)
        .map_err(|_| LinkError::Authentication)?
        .fill(&mut psk)
        .map_err(|_| LinkError::Authentication)?;
    Ok(psk)
}

/// The invitations a hub issued and no node redeemed yet, each with what
/// it grants the node that redeems it.
pub struct Invitations<G = ()> {
    entries: HashMap<Locator, Entry<G>>,
}
struct Entry<G> {
    psk: Zeroizing<[u8; 32]>,
    expires: Instant,
    grant: G,
}

impl<G> Default for Invitations<G> {
    fn default() -> Self {
        Self::new()
    }
}

impl<G: Default> Invitations<G> {
    /// Admits `invitation` for [`INVITATION_TTL`] from `now`, granting what
    /// `G` grants by default.
    pub fn insert(&mut self, invitation: &Invitation, now: Instant) -> Result<()> {
        self.grant(invitation, now, INVITATION_TTL, G::default())
    }
}

impl<G> Invitations<G> {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    /// Admits `invitation` for `ttl` from `now`, and hands `grant` to the
    /// redemption that spends it.
    pub fn grant(
        &mut self,
        invitation: &Invitation,
        now: Instant,
        ttl: Duration,
        grant: G,
    ) -> Result<()> {
        self.grant_private(&invitation.proof(), now, ttl, grant)
    }

    pub fn grant_private(
        &mut self,
        invitation: &ComputerInvitation,
        now: Instant,
        ttl: Duration,
        grant: G,
    ) -> Result<()> {
        self.entries.retain(|_, entry| entry.expires > now);
        self.entries.insert(
            invitation.locator.clone(),
            Entry {
                psk: Zeroizing::new(invitation.psk()?),
                expires: now + ttl,
                grant,
            },
        );
        Ok(())
    }

    pub fn lookup(&self, locator: &Locator, now: Instant) -> Result<[u8; 32]> {
        self.live(locator, now).map(|entry| *entry.psk)
    }

    fn live(&self, locator: &Locator, now: Instant) -> Result<&Entry<G>> {
        self.entries
            .get(locator)
            .filter(|entry| entry.expires > now)
            .ok_or(LinkError::Authentication)
    }

    pub fn redeem<T>(
        &mut self,
        locator: &Locator,
        now: Instant,
        persist: impl FnOnce(&G) -> Result<T>,
    ) -> Result<T> {
        let result = persist(&self.live(locator, now)?.grant)?;
        self.entries.remove(locator);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use url::Url;

    use super::{ComputerInvitation, Invitation, Invitations};
    use crate::NodeIdentity;

    const ADDRESS: &str = "ws://192.168.1.2/link";
    const GRANT: &str = "granted";
    const TTL: Duration = Duration::from_secs(1);

    fn invitation() -> Invitation {
        let hub = NodeIdentity::generate().unwrap().public().fingerprint();
        Invitation::generate(Url::parse(ADDRESS).unwrap(), hub).unwrap()
    }

    #[test]
    fn computer_invitation_accepts_only_one_complete_frame() {
        let proof =
            ComputerInvitation::generate(NodeIdentity::generate().unwrap().public().fingerprint())
                .unwrap();
        let mut bytes = proof.encode();
        let decoded = ComputerInvitation::decode(bytes.as_ref()).unwrap();
        assert_eq!(decoded.hub_id(), proof.hub_id());
        assert_eq!(decoded.locator, proof.locator);
        assert!(decoded.psk().unwrap() == proof.psk().unwrap());
        assert!(ComputerInvitation::decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(ComputerInvitation::decode(&[bytes.as_slice(), &[0]].concat()).is_err());
        bytes[0] += 1;
        assert!(ComputerInvitation::decode(bytes.as_ref()).is_err());
    }

    #[test]
    fn a_redemption_gets_the_grant_once_within_the_ttl() {
        let (invitation, now) = (invitation(), Instant::now());
        let mut invitations = Invitations::new();
        invitations.grant(&invitation, now, TTL, GRANT).unwrap();

        let redeemed = invitations.redeem(&invitation.locator, now, |grant| Ok(*grant));
        let again = invitations.redeem(&invitation.locator, now, |grant| Ok(*grant));

        assert_eq!(redeemed.unwrap(), GRANT);
        assert!(again.is_err());
    }

    #[test]
    fn an_invitation_expires_after_its_ttl() {
        let (invitation, now) = (invitation(), Instant::now());
        let mut invitations = Invitations::new();
        invitations.grant(&invitation, now, TTL, GRANT).unwrap();

        assert!(invitations.lookup(&invitation.locator, now).is_ok());
        assert!(invitations.lookup(&invitation.locator, now + TTL).is_err());
    }
}
