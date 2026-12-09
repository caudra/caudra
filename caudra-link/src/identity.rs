use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
pub use caudra_storage::id::NodeId;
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
use std::{array, fmt, fs::File, path::Path};

use crate::{LinkError, Result};

pub const IDENTITY_VERSION: u32 = 1;
const IDENTITY_LIMIT: usize = 4096;
const IDENTITY_FILE: &str = "link/node-key.json";
const REPLACEMENT_FILE: &str = "link/node-key.replacing";
const BINDING_DOMAIN: &[u8] = b"caudra-link-v1/noise-static";
pub(crate) const PAIR_PATTERN: &str = "Noise_XXpsk2+psk3_25519_ChaChaPoly_SHA256";
pub(crate) const IDENTITY_PAYLOAD_LEN: usize = 32 + 64;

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

    /// The id this key names its node or hub by: the first bytes of
    /// [`Self::fingerprint`]. Only ever a name, never what a peer is
    /// authenticated by.
    pub fn node_id(&self) -> NodeId {
        fingerprint_node_id(&self.fingerprint())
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
        if payload.len() != IDENTITY_PAYLOAD_LEN {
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

/// The id of the node whose key has the fingerprint `fingerprint`, such as
/// the hub an invitation pins.
pub(crate) fn fingerprint_node_id(fingerprint: &PublicKey) -> NodeId {
    NodeId::from_bytes(array::from_fn(|index| fingerprint.0[index]))
}

pub struct NodeIdentity {
    stored: StoredIdentity,
    public: PublicIdentity,
    /// A shared lease on the key's file while this process uses the key it
    /// loaded, which [`Self::replace`] waits for no process to hold.
    _in_use: Option<File>,
    /// The X25519 ephemeral key every handshake of this identity uses, so a
    /// test can play an attacker who learned it.
    #[cfg(test)]
    pub(crate) fixed_ephemeral: Option<[u8; 32]>,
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

    /// The key of the state at `state_dir`, made when missing, held in use
    /// until dropped. Fails `Busy` while a [`KeyReplacement`] holds it.
    pub fn load_or_create(state_dir: &Path) -> Result<Self> {
        let _opening = replacement_file(state_dir)?.try_lease(false)?;
        let file = key_file(state_dir)?;
        loop {
            let snapshot = file.load()?;
            let (identity, revision) = match snapshot.data {
                Some(bytes) => (Self::decode(&bytes)?, snapshot.revision),
                None => {
                    let identity = Self::generate()?;
                    match file.compare_exchange(
                        &FileRevision::Missing,
                        Some(&serde_json::to_vec(&identity.stored)?),
                    ) {
                        Ok(revision) => (identity, revision),
                        Err(PrivateFileError::Conflict) => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
            };
            let in_use = file.try_lease(false)?;
            if file.load()?.revision == revision {
                return Ok(Self {
                    _in_use: Some(in_use),
                    ..identity
                });
            }
        }
    }

    /// The public half of the key of the state at `state_dir`, `None` until
    /// one is made. Neither makes one nor waits for a process using it.
    pub fn existing(state_dir: &Path) -> Result<Option<PublicIdentity>> {
        key_file(state_dir)?
            .load()?
            .data
            .map(|bytes| Self::decode(&bytes).map(|identity| identity.public))
            .transpose()
    }

    /// Holds the key of the state at `state_dir` for its replacement: no
    /// process opens the key until the hold drops, so what the replacement
    /// changes beside the key changes with it. Fails `Busy` while a process
    /// uses or opens the key, or another replacement holds it.
    pub fn hold_for_replacement(state_dir: &Path) -> Result<KeyReplacement> {
        let held = replacement_file(state_dir)?.try_lease(true)?;
        if Self::in_use(state_dir)? {
            return Err(PrivateFileError::Busy.into());
        }
        Ok(KeyReplacement {
            file: key_file(state_dir)?,
            _held: held,
        })
    }

    /// Whether a process uses the key of the state at `state_dir` now.
    pub fn in_use(state_dir: &Path) -> Result<bool> {
        match key_file(state_dir)?.try_lease(true) {
            Ok(_) => Ok(false),
            Err(PrivateFileError::Busy) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let stored: StoredIdentity =
            serde_json::from_slice(bytes).map_err(|_| LinkError::CorruptStore(IDENTITY_FILE))?;
        if stored.version != IDENTITY_VERSION {
            return Err(LinkError::StoreVersion {
                file: IDENTITY_FILE,
                version: stored.version,
            });
        }
        Self::from_stored(stored).map_err(|_| LinkError::CorruptStore(IDENTITY_FILE))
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
        Ok(Self {
            stored,
            public,
            _in_use: None,
            #[cfg(test)]
            fixed_ephemeral: None,
        })
    }

    pub fn public(&self) -> &PublicIdentity {
        &self.public
    }

    pub(crate) fn private_key(&self) -> &[u8] {
        &self.stored.x25519_private.0
    }
}

/// A key held for its replacement, which no process opens until it drops.
pub struct KeyReplacement {
    file: PrivateFile,
    _held: File,
}

impl KeyReplacement {
    /// Writes a new key, which processes load once the hold drops, and
    /// answers the public half of the key it replaced, if it could read
    /// one. The old key is not kept.
    pub fn replace(&self) -> Result<Option<PublicIdentity>> {
        loop {
            let snapshot = self.file.load()?;
            let identity = NodeIdentity::generate()?;
            match self.file.compare_exchange(
                &snapshot.revision,
                Some(&serde_json::to_vec(&identity.stored)?),
            ) {
                Ok(_) => {
                    return Ok(snapshot
                        .data
                        .and_then(|bytes| NodeIdentity::decode(&bytes).ok())
                        .map(|old| old.public));
                }
                Err(PrivateFileError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn key_file(state_dir: &Path) -> Result<PrivateFile> {
    Ok(PrivateFile::new(
        state_dir.join(IDENTITY_FILE),
        IDENTITY_LIMIT,
    )?)
}

/// Never written: its lease, shared by each process opening the key and
/// taken alone by a [`KeyReplacement`], keeps the two apart.
fn replacement_file(state_dir: &Path) -> Result<PrivateFile> {
    Ok(PrivateFile::new(
        state_dir.join(REPLACEMENT_FILE),
        IDENTITY_LIMIT,
    )?)
}

pub fn random_id() -> Result<Locator> {
    let mut bytes = [0; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| LinkError::Authentication)?;
    Ok(Encoded(bytes))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    use caudra_storage::private_file::PrivateFileError;
    #[cfg(unix)]
    use tempfile::{Builder, TempDir};

    use super::{NodeId, NodeIdentity};
    #[cfg(unix)]
    use crate::LinkError;

    #[cfg(unix)]
    const PRIVATE_MODE: u32 = 0o700;
    const NODE_PREFIX: &str = "node_";
    const TYPEID_LEN: usize = 26;
    const NODE_ID_LEN: usize = NODE_PREFIX.len() + TYPEID_LEN;

    #[cfg(unix)]
    fn private_directory() -> TempDir {
        Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_MODE))
            .tempdir()
            .unwrap()
    }

    /// A node's id before node ids were TypeIDs names the same node now.
    #[test]
    fn the_legacy_fingerprint_names_the_same_node() {
        let identity = NodeIdentity::generate().unwrap();
        let public = identity.public();

        let id = public.node_id();

        assert_eq!(public.fingerprint().to_string().parse::<NodeId>(), Ok(id));
        assert!(id.to_string().starts_with(NODE_PREFIX));
        assert_eq!(id.to_string().len(), NODE_ID_LEN);
    }

    #[cfg(unix)]
    #[test]
    fn a_key_in_use_is_never_held_for_replacement() {
        let directory = private_directory();
        let used = NodeIdentity::load_or_create(directory.path()).unwrap();

        let refused = NodeIdentity::hold_for_replacement(directory.path()).err();

        assert!(
            matches!(refused, Some(LinkError::Storage(PrivateFileError::Busy))),
            "{refused:?}"
        );
        assert!(NodeIdentity::in_use(directory.path()).unwrap());
        assert_eq!(
            NodeIdentity::load_or_create(directory.path())
                .unwrap()
                .public(),
            used.public()
        );
    }

    /// No process opens the key while it is held for its replacement, so
    /// none uses the new key before what changes with it did.
    #[cfg(unix)]
    #[test]
    fn a_key_held_for_replacement_opens_only_once_the_hold_drops() {
        let directory = private_directory();
        let old = NodeIdentity::load_or_create(directory.path())
            .unwrap()
            .public()
            .clone();

        let held = NodeIdentity::hold_for_replacement(directory.path()).unwrap();
        let replaced = held.replace().unwrap();
        let opened = NodeIdentity::load_or_create(directory.path()).err();
        let second = NodeIdentity::hold_for_replacement(directory.path()).err();
        drop(held);
        let loaded = NodeIdentity::load_or_create(directory.path()).unwrap();

        assert_eq!(replaced.as_ref(), Some(&old));
        for refused in [opened, second] {
            assert!(
                matches!(refused, Some(LinkError::Storage(PrivateFileError::Busy))),
                "{refused:?}"
            );
        }
        assert_ne!(loaded.public(), &old);
    }

    /// Reading the key makes none, and reads one a running process holds.
    #[cfg(unix)]
    #[test]
    fn the_existing_key_is_read_without_making_one() {
        let directory = private_directory();

        let before = NodeIdentity::existing(directory.path()).unwrap();
        let used = NodeIdentity::load_or_create(directory.path()).unwrap();
        let after = NodeIdentity::existing(directory.path()).unwrap();

        assert_eq!(before, None);
        assert_eq!(after.as_ref(), Some(used.public()));
    }
}
