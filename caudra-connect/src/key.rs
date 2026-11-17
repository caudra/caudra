use std::fmt;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

use crate::{ConnectError, Result};

pub const DEVICE_ID_LENGTH: usize = 22;
const PUBLIC_KEY_BYTES: usize = 32;
const SIGNATURE_BYTES: usize = 64;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PublicKey([u8; PUBLIC_KEY_BYTES]);

impl PublicKey {
    pub fn parse(text: &str) -> Result<Self> {
        decode(text).map(Self).ok_or(ConnectError::Key)
    }

    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_BYTES] {
        &self.0
    }

    pub fn device_id(&self) -> String {
        let mut id = encode(digest::digest(&digest::SHA256, &self.0).as_ref());
        id.truncate(DEVICE_ID_LENGTH);
        id
    }

    pub fn verify(&self, message: &[u8], signature: &str) -> Result<()> {
        let signature: [u8; SIGNATURE_BYTES] = decode(signature).ok_or(ConnectError::Signature)?;
        UnparsedPublicKey::new(&ED25519, self.0)
            .verify(message, &signature)
            .map_err(|_| ConnectError::Signature)
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&encode(&self.0))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl Serialize for PublicKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

/// The device's Ed25519 identity towards the relay, separate from the link node key so the
/// relay never learns the link fingerprint. The caller persists [`DeviceKey::pkcs8`].
pub struct DeviceKey {
    pkcs8: Vec<u8>,
    pair: Ed25519KeyPair,
    public: PublicKey,
}

impl DeviceKey {
    pub fn generate() -> Result<Self> {
        let pkcs8 =
            Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| ConnectError::Key)?;
        Self::from_pkcs8(pkcs8.as_ref())
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| ConnectError::Key)?;
        let public = PublicKey(
            pair.public_key()
                .as_ref()
                .try_into()
                .map_err(|_| ConnectError::Key)?,
        );
        Ok(Self {
            pkcs8: pkcs8.to_vec(),
            pair,
            public,
        })
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    pub fn public_key(&self) -> PublicKey {
        self.public.clone()
    }

    pub fn device_id(&self) -> String {
        self.public_key().device_id()
    }

    pub fn sign(&self, message: &[u8]) -> String {
        encode(self.pair.sign(message).as_ref())
    }
}

pub(crate) fn encode(bytes: &[u8]) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    BASE64_URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

pub(crate) fn random_token<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ConnectError::Key)?;
    Ok(encode(&bytes))
}

#[cfg(test)]
pub(crate) mod tests {
    use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};

    use test_case::test_case;

    use super::{DeviceKey, PublicKey};
    use crate::ConnectError;

    pub(crate) const GOLDEN_PKCS8: &str = "MFMCAQEwBQYDK2VwBCIEIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4foSMDIQADoQe_884Qvh1w3RjnS8CZZ-TWMJulDV8d3IZkElUxuA";
    pub(crate) const GOLDEN_PUBLIC_KEY: &str = "A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg";
    pub(crate) const GOLDEN_DEVICE_ID: &str = "Vkdap1RjR0wChd9dvyvKtz";

    pub(crate) fn golden_key() -> DeviceKey {
        DeviceKey::from_pkcs8(&BASE64_URL_SAFE_NO_PAD.decode(GOLDEN_PKCS8).unwrap()).unwrap()
    }

    #[test]
    fn golden_key_derives_public_key_and_device_id() {
        let key = golden_key();
        assert_eq!(key.public_key().to_string(), GOLDEN_PUBLIC_KEY);
        assert_eq!(key.device_id(), GOLDEN_DEVICE_ID);
        assert_eq!(
            PublicKey::parse(GOLDEN_PUBLIC_KEY).unwrap().device_id(),
            GOLDEN_DEVICE_ID
        );
    }

    #[test]
    fn generated_key_round_trips_through_pkcs8() {
        let key = DeviceKey::generate().unwrap();
        let restored = DeviceKey::from_pkcs8(key.pkcs8()).unwrap();
        assert_eq!(restored.public_key(), key.public_key());
    }

    #[test_case(b"" ; "empty")]
    #[test_case(b"not a key" ; "garbage")]
    fn from_pkcs8_rejects_invalid_documents(pkcs8: &[u8]) {
        assert!(matches!(
            DeviceKey::from_pkcs8(pkcs8),
            Err(ConnectError::Key)
        ));
    }

    #[test_case("A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJV" ; "short")]
    #[test_case("A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=" ; "padded")]
    #[test_case("A6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg" ; "standard_alphabet")]
    fn public_key_parse_rejects_malformed_text(text: &str) {
        assert!(matches!(PublicKey::parse(text), Err(ConnectError::Key)));
    }

    #[test]
    fn verify_rejects_signature_from_another_key() {
        let message = b"message";
        let signature = DeviceKey::generate().unwrap().sign(message);
        assert!(matches!(
            golden_key().public_key().verify(message, &signature),
            Err(ConnectError::Signature)
        ));
    }
}
