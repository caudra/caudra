use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use caudra_storage::private_file::{FileRevision, PrivateFile, PrivateFileError};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use snow::{
    Builder,
    params::DHChoice,
    resolvers::{CryptoResolver, DefaultResolver},
};
use std::{fmt, path::Path};

use crate::{LinkError, Result};

pub const IDENTITY_VERSION: u32 = 1;
const IDENTITY_LIMIT: usize = 4096;
const IDENTITY_FILE: &str = "link/node-key.json";
const BINDING_DOMAIN: &[u8] = b"caudra-link-v1/noise-static";
pub(crate) const PAIR_PATTERN: &str = "Noise_XXpsk3_25519_ChaChaPoly_SHA256";

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Encoded<const N: usize>(pub [u8; N]);

pub type PublicKey = Encoded<32>;
pub type Signature = Encoded<64>;
pub type Locator = Encoded<16>;

impl<const N: usize> Encoded<N> {
    pub fn parse(text: &str) -> Result<Self> {
        let bytes = BASE64_URL_SAFE_NO_PAD
            .decode(text)
            .map_err(|_| LinkError::Authentication)?;
        Ok(Self(
            bytes.try_into().map_err(|_| LinkError::Authentication)?,
        ))
    }
}

impl<const N: usize> fmt::Display for Encoded<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&BASE64_URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl<const N: usize> fmt::Debug for Encoded<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl<const N: usize> Serialize for Encoded<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de, const N: usize> Deserialize<'de> for Encoded<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicIdentity {
    pub ed25519_public: PublicKey,
    pub x25519_public: PublicKey,
    pub binding: Signature,
}

impl PublicIdentity {
    pub fn verify(&self) -> Result<()> {
        let message = [
            BINDING_DOMAIN,
            &self.ed25519_public.0,
            &self.x25519_public.0,
        ]
        .concat();
        UnparsedPublicKey::new(&ED25519, self.ed25519_public.0)
            .verify(&message, &self.binding.0)
            .map_err(|_| LinkError::Authentication)
    }

    pub fn fingerprint(&self) -> PublicKey {
        Encoded(
            digest::digest(&digest::SHA256, &self.ed25519_public.0)
                .as_ref()
                .try_into()
                .expect("SHA256 size"),
        )
    }

    pub fn credential_sha256(&self) -> PublicKey {
        let keys = [&self.ed25519_public.0[..], &self.x25519_public.0].concat();
        Encoded(
            digest::digest(&digest::SHA256, &keys)
                .as_ref()
                .try_into()
                .expect("SHA256 size"),
        )
    }

    pub(crate) fn payload(&self) -> Vec<u8> {
        [&self.ed25519_public.0[..], &self.binding.0].concat()
    }

    pub(crate) fn from_payload(payload: &[u8], noise_key: Option<&[u8]>) -> Result<Self> {
        if payload.len() != 32 + 64 {
            return Err(LinkError::Authentication);
        }
        let identity = Self {
            ed25519_public: Encoded(
                payload[..32]
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
            x25519_public: Encoded(
                noise_key
                    .ok_or(LinkError::Authentication)?
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
            binding: Encoded(
                payload[32..]
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
        };
        identity.verify()?;
        Ok(identity)
    }
}

pub struct NodeIdentity {
    stored: StoredIdentity,
    public: PublicIdentity,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredIdentity {
    version: u32,
    ed25519_pkcs8: String,
    x25519_private: Encoded<32>,
    ed25519_public: PublicKey,
    x25519_public: PublicKey,
}

impl NodeIdentity {
    pub fn generate() -> Result<Self> {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| LinkError::Authentication)?;
        let signing =
            Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| LinkError::Authentication)?;
        let noise = Builder::new(PAIR_PATTERN.parse()?).generate_keypair()?;
        Self::from_stored(StoredIdentity {
            version: IDENTITY_VERSION,
            ed25519_pkcs8: BASE64_URL_SAFE_NO_PAD.encode(pkcs8.as_ref()),
            x25519_private: Encoded(
                noise
                    .private
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
            ed25519_public: Encoded(
                signing
                    .public_key()
                    .as_ref()
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
            x25519_public: Encoded(
                noise
                    .public
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
        })
    }

    pub fn load_or_create(state_dir: &Path) -> Result<Self> {
        let file = PrivateFile::new(state_dir.join(IDENTITY_FILE), IDENTITY_LIMIT)?;
        loop {
            let snapshot = file.load()?;
            if let Some(bytes) = snapshot.data {
                let stored: StoredIdentity = serde_json::from_slice(&bytes)
                    .map_err(|_| LinkError::CorruptStore(IDENTITY_FILE))?;
                if stored.version != IDENTITY_VERSION {
                    return Err(LinkError::StoreVersion {
                        file: IDENTITY_FILE,
                        version: stored.version,
                    });
                }
                return Self::from_stored(stored)
                    .map_err(|_| LinkError::CorruptStore(IDENTITY_FILE));
            }
            let identity = Self::generate()?;
            match file.compare_exchange(
                &FileRevision::Missing,
                Some(&serde_json::to_vec(&identity.stored)?),
            ) {
                Ok(_) => return Ok(identity),
                Err(PrivateFileError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn from_stored(stored: StoredIdentity) -> Result<Self> {
        let pkcs8 = BASE64_URL_SAFE_NO_PAD
            .decode(&stored.ed25519_pkcs8)
            .map_err(|_| LinkError::Authentication)?;
        let signing = Ed25519KeyPair::from_pkcs8(&pkcs8).map_err(|_| LinkError::Authentication)?;
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .ok_or(LinkError::Authentication)?;
        dh.set(&stored.x25519_private.0);
        if signing.public_key().as_ref() != stored.ed25519_public.0
            || dh.pubkey() != stored.x25519_public.0
        {
            return Err(LinkError::Authentication);
        }
        let message = [
            BINDING_DOMAIN,
            &stored.ed25519_public.0,
            &stored.x25519_public.0,
        ]
        .concat();
        let public = PublicIdentity {
            ed25519_public: stored.ed25519_public.clone(),
            x25519_public: stored.x25519_public.clone(),
            binding: Encoded(
                signing
                    .sign(&message)
                    .as_ref()
                    .try_into()
                    .map_err(|_| LinkError::Authentication)?,
            ),
        };
        Ok(Self { stored, public })
    }

    pub fn public(&self) -> &PublicIdentity {
        &self.public
    }

    pub(crate) fn private_key(&self) -> &[u8] {
        &self.stored.x25519_private.0
    }
}

pub fn random_id() -> Result<Locator> {
    let mut bytes = [0; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| LinkError::Authentication)?;
    Ok(Encoded(bytes))
}
