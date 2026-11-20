//! Random keys the relay and the issuer keep in owner-only files beside their identities: the
//! relay's key for the client networks it records, the issuer's for registration challenges.

use std::{
    fmt,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use thiserror::Error;
use tracing::info;

use crate::identity::{IdentityError, check_owner_only, save_new};

pub const SECRET_BYTES: usize = 32;

#[derive(Debug, Error)]
pub enum SecretError {
    #[error(transparent)]
    File(#[from] IdentityError),
    #[error("key file {0} holds no {SECRET_BYTES}-byte base64url key")]
    Malformed(PathBuf),
    #[error("no randomness for a key")]
    Random,
}

impl From<io::Error> for SecretError {
    fn from(error: io::Error) -> Self {
        Self::File(error.into())
    }
}

/// An HMAC-SHA256 key, never printed.
#[derive(Clone)]
pub struct Secret(hmac::Key);

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

impl Secret {
    pub fn random() -> Result<Self, SecretError> {
        Ok(Self::from_bytes(&random_bytes()?))
    }

    fn from_bytes(bytes: &[u8; SECRET_BYTES]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, bytes))
    }

    /// Loads the key in `path`, refusing a file other users may read, or makes one and saves it
    /// owner-only when the file is missing.
    pub fn load_or_create(path: &Path) -> Result<Self, SecretError> {
        let (secret, created) = match File::open(path) {
            Ok(mut file) => {
                check_owner_only(path, &file)?;
                let mut text = String::new();
                file.read_to_string(&mut text)?;
                let bytes: [u8; SECRET_BYTES] = BASE64_URL_SAFE_NO_PAD
                    .decode(text.trim())
                    .ok()
                    .and_then(|bytes| bytes.try_into().ok())
                    .ok_or_else(|| SecretError::Malformed(path.to_owned()))?;
                (Self::from_bytes(&bytes), false)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let bytes = random_bytes()?;
                save_new(path, &BASE64_URL_SAFE_NO_PAD.encode(bytes))?;
                (Self::from_bytes(&bytes), true)
            }
            Err(error) => return Err(error.into()),
        };
        info!(path = %path.display(), created, "key ready");
        Ok(secret)
    }

    /// A key of its own for `purpose`, so no two uses of this key ever sign the same input.
    pub fn derive(&self, purpose: &[u8]) -> Self {
        let mut bytes = [0; SECRET_BYTES];
        for (byte, tag) in bytes.iter_mut().zip(self.sign(purpose).as_ref()) {
            *byte = *tag;
        }
        Self::from_bytes(&bytes)
    }

    pub fn sign(&self, data: &[u8]) -> hmac::Tag {
        hmac::sign(&self.0, data)
    }

    pub fn verify(&self, data: &[u8], tag: &[u8]) -> bool {
        hmac::verify(&self.0, data, tag).is_ok()
    }
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], SecretError> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| SecretError::Random)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};

    use tempfile::TempDir;

    use super::{Secret, SecretError};

    const FILE: &str = "secret.key";
    const DATA: &[u8] = b"network";
    #[cfg(unix)]
    const SHARED_MODE: u32 = 0o644;

    #[test]
    fn a_created_key_loads_again_and_signs_the_same() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        let created = Secret::load_or_create(&path).unwrap();
        let loaded = Secret::load_or_create(&path).unwrap();
        assert_eq!(created.sign(DATA).as_ref(), loaded.sign(DATA).as_ref());
        assert!(loaded.verify(DATA, created.sign(DATA).as_ref()));
        assert!(
            !Secret::random()
                .unwrap()
                .verify(DATA, created.sign(DATA).as_ref())
        );
    }

    #[test]
    fn a_malformed_key_file_is_refused() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        Secret::load_or_create(&path).unwrap();
        fs::write(&path, "short").unwrap();
        assert!(matches!(
            Secret::load_or_create(&path),
            Err(SecretError::Malformed(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_key_file_others_may_read_is_refused() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        Secret::load_or_create(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(SHARED_MODE)).unwrap();
        assert!(matches!(
            Secret::load_or_create(&path),
            Err(SecretError::File(_))
        ));
    }
}
