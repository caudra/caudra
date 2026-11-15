//! What connect keeps in `<state>/connect/`, each file owner-only: the
//! device key, the device the relay registered, the self-signed certificate,
//! the CA certificate, and an order the relay may still be working on.

use std::fs;
#[cfg(all(test, unix))]
use std::fs::Permissions;
use std::io;
#[cfg(all(test, unix))]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use caudra_connect::DeviceKey;
use caudra_connect::api::RenewalWindow;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use tempfile::{Builder, TempDir};
use url::Url;

use super::ConnectFailure;

pub(crate) const CONNECT_DIRECTORY: &str = "connect";
const KEY_FILE: &str = "device-key.der";
const DEVICE_FILE: &str = "device.json";
const SELF_SIGNED_FILE: &str = "self-signed.json";
const CERTIFICATE_FILE: &str = "certificate.json";
const ORDER_FILE: &str = "order.json";
const FORGOTTEN_DIRECTORY: &str = "connect-forgotten";
const FILE_LIMIT: usize = 64 * 1024;
#[cfg(all(test, unix))]
const PRIVATE_MODE: u32 = 0o700;

/// The device the relay registered, and the relay that did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredDevice {
    pub id: String,
    pub name: String,
    pub host: String,
    pub relay: Url,
}

/// The certificate the server presents until a CA certificate arrives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SelfSigned {
    pub host: String,
    pub key_pem: String,
    pub cert_pem: String,
}

/// A certificate the relay had issued for the TLS key beside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredCertificate {
    pub key_pem: String,
    pub chain_pem: String,
    pub cert_id: Option<String>,
    /// Unix seconds, as every time below.
    pub not_before: u64,
    pub not_after: u64,
    pub renewal: Option<RenewalWindow>,
}

impl StoredCertificate {
    /// The start of the CA's renewal window, or without one, once two thirds
    /// of the certificate's lifetime have passed.
    pub(crate) fn renew_at(&self) -> u64 {
        self.renewal.map_or_else(
            || self.not_after - self.not_after.saturating_sub(self.not_before) / 3,
            |window| window.start,
        )
    }

    pub(crate) fn due(&self, now: u64) -> bool {
        now >= self.renew_at()
    }
}

/// A CSR kept from before it was sent until its certificate arrives, so a
/// restart polls for it rather than orders another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingOrder {
    pub key_pem: String,
    /// The CSR's DER, base64url without padding.
    pub csr: String,
    pub replaces: Option<String>,
    /// Whether the relay took it. One not taken is sent again.
    pub submitted: bool,
}

pub(crate) struct Store {
    directory: PathBuf,
}

impl Store {
    pub(crate) fn new(state: &Path) -> Self {
        Self {
            directory: state.join(CONNECT_DIRECTORY),
        }
    }

    /// The device key, made and saved the first time.
    pub(crate) fn device_key(&self) -> Result<DeviceKey, ConnectFailure> {
        if let Some(pkcs8) = self.load(KEY_FILE)? {
            return DeviceKey::from_pkcs8(&pkcs8).map_err(|_| ConnectFailure::Corrupt(KEY_FILE));
        }
        let key = DeviceKey::generate()?;
        self.save(KEY_FILE, Some(key.pkcs8()))?;
        Ok(key)
    }

    pub(crate) fn device(&self) -> Result<Option<StoredDevice>, ConnectFailure> {
        self.json(DEVICE_FILE)
    }

    pub(crate) fn save_device(&self, device: &StoredDevice) -> Result<(), ConnectFailure> {
        self.save_json(DEVICE_FILE, Some(device))
    }

    pub(crate) fn self_signed(&self) -> Result<Option<SelfSigned>, ConnectFailure> {
        self.json(SELF_SIGNED_FILE)
    }

    pub(crate) fn save_self_signed(&self, certificate: &SelfSigned) -> Result<(), ConnectFailure> {
        self.save_json(SELF_SIGNED_FILE, Some(certificate))
    }

    pub(crate) fn certificate(&self) -> Result<Option<StoredCertificate>, ConnectFailure> {
        self.json(CERTIFICATE_FILE)
    }

    pub(crate) fn save_certificate(
        &self,
        certificate: Option<&StoredCertificate>,
    ) -> Result<(), ConnectFailure> {
        self.save_json(CERTIFICATE_FILE, certificate)
    }

    pub(crate) fn order(&self) -> Result<Option<PendingOrder>, ConnectFailure> {
        self.json(ORDER_FILE)
    }

    pub(crate) fn save_order(&self, order: Option<&PendingOrder>) -> Result<(), ConnectFailure> {
        self.save_json(ORDER_FILE, order)
    }

    /// Removes everything connect kept.
    pub(crate) fn wipe(&self) -> io::Result<()> {
        let forgotten = self.directory.with_file_name(FORGOTTEN_DIRECTORY);
        match fs::remove_dir_all(&forgotten) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        match fs::rename(&self.directory, &forgotten) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        }
        match fs::remove_dir_all(&forgotten) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn file(&self, name: &str) -> Result<PrivateFile, PrivateFileError> {
        PrivateFile::new(self.directory.join(name), FILE_LIMIT)
    }

    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, ConnectFailure> {
        Ok(self.file(name)?.load()?.data)
    }

    /// Writes `contents`, or removes the file for `None`, over whatever
    /// another writer saved first.
    fn save(&self, name: &str, contents: Option<&[u8]>) -> Result<(), ConnectFailure> {
        let file = self.file(name)?;
        loop {
            let snapshot = file.load()?;
            match file.compare_exchange(&snapshot.revision, contents) {
                Err(PrivateFileError::Conflict) => continue,
                written => return Ok(written.map(drop)?),
            }
        }
    }

    fn json<T: DeserializeOwned>(&self, name: &'static str) -> Result<Option<T>, ConnectFailure> {
        self.load(name)?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| ConnectFailure::Corrupt(name)))
            .transpose()
    }

    fn save_json<T: Serialize>(&self, name: &str, value: Option<&T>) -> Result<(), ConnectFailure> {
        let bytes = value.map(serde_json::to_vec).transpose()?;
        self.save(name, bytes.as_deref())
    }
}

/// A state directory only its owner may write to, as the server keeps its
/// own, so the private files in it open.
#[cfg(test)]
pub(super) fn private_state() -> TempDir {
    let mut builder = Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(PRIVATE_MODE));
    builder.tempdir().unwrap()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{CONNECT_DIRECTORY, FORGOTTEN_DIRECTORY, KEY_FILE, Store, private_state};
    use test_case::test_case;

    const BLOCKED: &[u8] = b"blocked";

    #[test]
    fn device_key_is_made_once_and_kept() {
        let state = private_state();
        let store = Store::new(state.path());

        let made = store.device_key().unwrap();

        assert_eq!(store.device_key().unwrap().device_id(), made.device_id());
    }

    #[test]
    fn wipe_removes_everything_kept() {
        let state = private_state();
        let store = Store::new(state.path());
        store.device_key().unwrap();

        store.wipe().unwrap();

        assert!(!state.path().join(CONNECT_DIRECTORY).exists());
        store.wipe().unwrap();
    }

    #[test_case(true ; "partial_wipe_removed_the_device_key")]
    #[test_case(false ; "wipe_not_started")]
    fn wipe_resumes_without_loading_deleted_credentials(partial: bool) {
        let state = private_state();
        let store = Store::new(state.path());
        store.device_key().unwrap();
        let forgotten = store.directory.with_file_name(FORGOTTEN_DIRECTORY);
        fs::rename(&store.directory, &forgotten).unwrap();
        if partial {
            fs::remove_file(forgotten.join(KEY_FILE)).unwrap();
        }
        store.wipe().unwrap();
        assert!(!forgotten.exists());
    }

    #[test]
    fn wipe_failure_keeps_retryable_state() {
        let state = private_state();
        let store = Store::new(state.path());
        store.device_key().unwrap();
        let forgotten = store.directory.with_file_name(FORGOTTEN_DIRECTORY);
        fs::write(&forgotten, BLOCKED).unwrap();
        assert!(store.wipe().is_err());
        assert!(store.directory.exists());
        fs::remove_file(&forgotten).unwrap();
        store.wipe().unwrap();
        assert!(!forgotten.exists());
        assert!(!store.directory.exists());
    }
}
