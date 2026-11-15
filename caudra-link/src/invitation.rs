use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use ring::{
    hkdf,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use url::Url;

use crate::{
    AddressKind, LinkError, Result,
    identity::{Locator, PublicKey, random_id},
};

pub const INVITATION_TTL: Duration = Duration::from_secs(5 * 60);
const HKDF_SALT: &[u8] = b"caudra-link-v1/pair";
const HKDF_INFO: &[u8] = b"caudra-link-v1/pairing-psk";
const MAX_INVITATION: usize = 2048;

pub struct Invitation {
    pub locator: Locator,
    pub hub: PublicKey,
    secret: [u8; 32],
    address: Url,
    kind: AddressKind,
}

impl Invitation {
    pub fn generate(address: Url, hub: PublicKey) -> Result<Self> {
        let mut secret = [0; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| LinkError::Authentication)?;
        Ok(Self {
            locator: random_id()?,
            hub,
            secret,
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
        address.set_path("/api/link");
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

    pub fn dial_address(&self) -> &Url {
        &self.address
    }

    pub fn kind(&self) -> &AddressKind {
        &self.kind
    }

    pub fn psk(&self) -> Result<[u8; 32]> {
        let extracted = hkdf::Salt::new(hkdf::HKDF_SHA256, HKDF_SALT).extract(&self.secret);
        let mut psk = [0; 32];
        extracted
            .expand(&[HKDF_INFO], hkdf::HKDF_SHA256)
            .map_err(|_| LinkError::Authentication)?
            .fill(&mut psk)
            .map_err(|_| LinkError::Authentication)?;
        Ok(psk)
    }
}

pub struct Invitations {
    entries: HashMap<Locator, Entry>,
}
struct Entry {
    psk: [u8; 32],
    expires: Instant,
}

impl Default for Invitations {
    fn default() -> Self {
        Self::new()
    }
}

impl Invitations {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn insert(&mut self, invitation: &Invitation, now: Instant) -> Result<()> {
        self.entries.retain(|_, entry| entry.expires > now);
        self.entries.insert(
            invitation.locator.clone(),
            Entry {
                psk: invitation.psk()?,
                expires: now + INVITATION_TTL,
            },
        );
        Ok(())
    }

    pub fn lookup(&self, locator: &Locator, now: Instant) -> Result<[u8; 32]> {
        self.entries
            .get(locator)
            .filter(|entry| entry.expires > now)
            .map(|entry| entry.psk)
            .ok_or(LinkError::Authentication)
    }

    pub fn redeem<T>(
        &mut self,
        locator: &Locator,
        now: Instant,
        persist: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.lookup(locator, now)?;
        let result = persist()?;
        self.entries.remove(locator);
        Ok(result)
    }
}
