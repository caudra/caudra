//! What connect keeps in `<state>/connect/`, each file owner-only: the
//! device key, the secret label of the device's address and the one a
//! rotation waits to replace it with, the device the relay
//! registered, the self-signed certificate, the CA certificate, an order
//! the relay may still be working on, the hashes of every TLS key the device
//! made with when that record last lost some, and what the Certificate
//! Transparency watch read. A hosted device the server moved away from
//! keeps the same files in `<state>/connect-kept/<location>/`, until the
//! server moves back, rotates its address, or forgets the device.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::fs;
#[cfg(all(test, unix))]
use std::fs::Permissions;
#[cfg(unix)]
use std::fs::{DirBuilder, File};
use std::io;
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
#[cfg(all(test, unix))]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use caudra_connect::DeviceKey;
use caudra_connect::api::RenewalWindow;
use caudra_connect::label::{Label, LabelHash};
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use tempfile::{Builder, TempDir};
use url::Url;

use super::transparency::Watched;
use super::{ConnectFailure, Suspension};

pub(crate) const CONNECT_DIRECTORY: &str = "connect";
const KEY_FILE: &str = "device-key.der";
pub(super) const LABEL_FILE: &str = "label";
pub(super) const NEXT_LABEL_FILE: &str = "label.next";
const ROTATION_REFUSED_FILE: &str = "rotation-refused";
pub(super) const DEVICE_FILE: &str = "device.json";
const SUSPENSION_FILE: &str = "suspension.json";
const REGISTRATION_FILE: &str = "registration.json";
const RETIRING_DIRECTORY: &str = "connect-retiring";
const RETIRING_EXTENSION: &str = "json";
const CORRUPT_EXTENSION: &str = "corrupt";
const SELF_SIGNED_FILE: &str = "self-signed.json";
const CERTIFICATE_FILE: &str = "certificate.json";
const ORDER_FILE: &str = "order.json";
pub(super) const KEYS_FILE: &str = "keys.json";
pub(super) const KEYS_LOST_FILE: &str = "keys-lost.json";
const TRANSPARENCY_FILE: &str = "transparency.json";
const FORGOTTEN_DIRECTORY: &str = "connect-forgotten";
pub(super) const KEPT_DIRECTORY: &str = "connect-kept";
const FILE_LIMIT: usize = 64 * 1024;
/// The watch keeps an ID for each entry logged for the device's names, and
/// the details of each foreign certificate.
const TRANSPARENCY_FILE_LIMIT: usize = 1024 * 1024;
const WARNING_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(unix)]
const PRIVATE_MODE: u32 = 0o700;
#[cfg(test)]
pub(super) const SAVE_FAILED: &str = "the test made this save fail";

/// The device the relay registered, and the relay that did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredDevice {
    pub id: String,
    pub name: String,
    pub host: String,
    pub relay: Url,
    #[serde(default)]
    pub location: Option<String>,
    /// The label hash the relay last took from this server. When it is not
    /// the kept label's, as for a device registered before labels or one
    /// whose label file was lost, the server sends the relay its label again.
    #[serde(default)]
    pub label_hash: Option<LabelHash>,
}

/// The destination bound to the saved key before the registration request is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingRegistration {
    pub relay: Url,
    pub location: Option<String>,
    #[serde(default = "previously_sent")]
    pub sent: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RetiringDevice {
    #[serde(skip)]
    pub path: PathBuf,
    pub id: String,
    pub name: Option<String>,
    pub relay: Url,
    pub location: Option<String>,
    pub key: Vec<u8>,
    pub retired_at: u64,
    #[serde(default = "previously_sent")]
    pub sent: bool,
}

// Older records were written before sending, without recording the outcome.
fn previously_sent() -> bool {
    true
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

#[derive(Clone)]
pub(crate) struct Store {
    state: PathBuf,
    directory: PathBuf,
    warnings: Arc<Mutex<HashMap<PathBuf, Instant>>>,
    /// The files whose saves fail, for tests of what a failed write leaves.
    #[cfg(test)]
    failing: Arc<Mutex<Vec<&'static str>>>,
}

impl Store {
    pub(crate) fn new(state: &Path) -> Self {
        Self {
            state: state.to_owned(),
            directory: state.join(CONNECT_DIRECTORY),
            warnings: Arc::default(),
            #[cfg(test)]
            failing: Arc::default(),
        }
    }

    /// The store over `directory`, sharing this one's state, retirements and warnings.
    fn beside(&self, directory: PathBuf) -> Self {
        Self {
            state: self.state.clone(),
            directory,
            warnings: Arc::clone(&self.warnings),
            #[cfg(test)]
            failing: Arc::clone(&self.failing),
        }
    }

    /// The device kept at `location`, a hosted location id, while the server
    /// is registered elsewhere.
    pub(crate) fn kept(&self, location: &str) -> Self {
        self.kept_slot(OsStr::new(location))
    }

    fn kept_slot(&self, name: &OsStr) -> Self {
        self.beside(self.state.join(KEPT_DIRECTORY).join(name))
    }

    /// Moves the active device aside as the one kept at `location`,
    /// retiring a device kept there before.
    pub(crate) fn park(&self, location: &str, now: u64) -> Result<(), ConnectFailure> {
        let kept = self.kept(location);
        let directory = self.state.join(KEPT_DIRECTORY);
        #[cfg(unix)]
        let created = DirBuilder::new().mode(PRIVATE_MODE).create(&directory);
        #[cfg(not(unix))]
        let created = fs::create_dir(&directory);
        match created {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error.into()),
            _ => {}
        }
        kept.discard(now)?;
        match fs::rename(&self.directory, &kept.directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            renamed => renamed?,
        }
        Ok(kept.sync_state()?)
    }

    /// Makes the device kept at `location` the active one, retiring whatever
    /// the active slot still held.
    pub(crate) fn restore(&self, location: &str, now: u64) -> Result<(), ConnectFailure> {
        let kept = self.kept(location);
        kept.finish_retirement()?;
        if kept.device()?.is_none() {
            return Ok(());
        }
        self.retire(now)?;
        fs::rename(&kept.directory, &self.directory)?;
        Ok(kept.sync_state()?)
    }

    /// Retires this kept device, and answers whether it was registered. A
    /// device whose key no longer loads is only wiped, as nothing can
    /// revoke it.
    pub(crate) fn discard(&self, now: u64) -> Result<bool, ConnectFailure> {
        match self.retire(now) {
            Err(ConnectFailure::Corrupt(KEY_FILE)) => {
                tracing::warn!(path = %self.directory.display(), "kept connect device has a corrupt key; wiping it");
                self.wipe()?;
                Ok(false)
            }
            retired => retired,
        }
    }

    /// The locations that keep a device not yet retired, in name order.
    pub(crate) fn kept_locations(&self) -> Result<Vec<String>, ConnectFailure> {
        let mut locations = Vec::new();
        for name in self.kept_names()? {
            let slot = self.kept_slot(&name);
            let retiring = match slot.retiring() {
                Err(ConnectFailure::Corrupt(KEY_FILE)) => false,
                retiring => retiring?,
            };
            if let Some(location) = name.to_str()
                && slot.device()?.is_some()
                && !retiring
            {
                locations.push(location.to_owned());
            }
        }
        locations.sort();
        Ok(locations)
    }

    /// Retires every kept device, and answers whether any was registered.
    pub(crate) fn retire_kept(&self, now: u64) -> Result<bool, ConnectFailure> {
        let mut retired = false;
        for name in self.kept_names()? {
            retired |= self.kept_slot(&name).discard(now)?;
        }
        match fs::remove_dir(self.state.join(KEPT_DIRECTORY)) {
            Err(error)
                if !matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                return Err(error.into());
            }
            _ => {}
        }
        self.sync_state()?;
        Ok(retired)
    }

    fn kept_names(&self) -> Result<Vec<OsString>, ConnectFailure> {
        let entries = match fs::read_dir(self.state.join(KEPT_DIRECTORY)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                names.push(entry.file_name());
            }
        }
        Ok(names)
    }

    /// Makes every later save of `name` fail, or succeed again.
    #[cfg(test)]
    pub(super) fn fail_saving(&self, name: &'static str, failing: bool) {
        let mut names = self.failing.lock().unwrap_or_else(PoisonError::into_inner);
        names.retain(|kept| *kept != name);
        if failing {
            names.push(name);
        }
    }

    /// The device key, made and saved the first time.
    pub(crate) fn device_key(&self) -> Result<DeviceKey, ConnectFailure> {
        if let Some(key) = self.saved_device_key()? {
            return Ok(key);
        }
        let key = DeviceKey::generate()?;
        self.save(KEY_FILE, Some(key.pkcs8()))?;
        Ok(key)
    }

    /// The kept device key, if any, never making one.
    pub(crate) fn saved_device_key(&self) -> Result<Option<DeviceKey>, ConnectFailure> {
        self.load(KEY_FILE)?
            .map(|pkcs8| {
                DeviceKey::from_pkcs8(&pkcs8).map_err(|_| ConnectFailure::Corrupt(KEY_FILE))
            })
            .transpose()
    }

    /// The secret label clients reach this server under, made and saved the
    /// first time.
    pub(crate) fn label(&self) -> Result<Label, ConnectFailure> {
        self.made_label(LABEL_FILE)
    }

    /// The kept label, if any, never making one.
    pub(crate) fn saved_label(&self) -> Result<Option<Label>, ConnectFailure> {
        self.kept_label(LABEL_FILE)
    }

    /// The label a rotation replaces the label with once the relay holds its
    /// hash, made and saved the first time.
    pub(crate) fn next_label(&self) -> Result<Label, ConnectFailure> {
        self.made_label(NEXT_LABEL_FILE)
    }

    pub(crate) fn saved_next_label(&self) -> Result<Option<Label>, ConnectFailure> {
        self.kept_label(NEXT_LABEL_FILE)
    }

    pub(crate) fn drop_next_label(&self) -> Result<(), ConnectFailure> {
        self.save(NEXT_LABEL_FILE, None)
    }

    /// Why the relay refused the label the last rotation asked for, kept
    /// until another rotation or forgetting the device.
    pub(crate) fn rotation_refusal(&self) -> Result<Option<String>, ConnectFailure> {
        self.load(ROTATION_REFUSED_FILE)?
            .map(|bytes| {
                String::from_utf8(bytes).map_err(|_| ConnectFailure::Corrupt(ROTATION_REFUSED_FILE))
            })
            .transpose()
    }

    pub(crate) fn save_rotation_refusal(
        &self,
        refusal: Option<&str>,
    ) -> Result<(), ConnectFailure> {
        self.save(ROTATION_REFUSED_FILE, refusal.map(str::as_bytes))
    }

    /// Makes `next` the label, then drops the pending one. Interrupted
    /// between the two, both files hold `next`, which
    /// [`Store::settle_rotation`] finishes.
    pub(crate) fn finish_rotation(&self, next: &Label) -> Result<(), ConnectFailure> {
        self.save(LABEL_FILE, Some(next.as_str().as_bytes()))?;
        self.drop_next_label()
    }

    /// Finishes a rotation interrupted after the relay took its hash, which
    /// `accepted`, the hash the device record says the relay holds, shows,
    /// and answers the pending label that still waits for the relay.
    pub(crate) fn settle_rotation(
        &self,
        accepted: Option<&LabelHash>,
    ) -> Result<Option<Label>, ConnectFailure> {
        let Some(next) = self.saved_next_label()? else {
            return Ok(None);
        };
        if accepted == Some(&next.hash()) || self.saved_label()?.as_ref() == Some(&next) {
            self.finish_rotation(&next)?;
            return Ok(None);
        }
        Ok(Some(next))
    }

    fn made_label(&self, name: &'static str) -> Result<Label, ConnectFailure> {
        if let Some(label) = self.kept_label(name)? {
            return Ok(label);
        }
        let label = Label::generate()?;
        self.save(name, Some(label.as_str().as_bytes()))?;
        Ok(label)
    }

    fn kept_label(&self, name: &'static str) -> Result<Option<Label>, ConnectFailure> {
        self.load(name)?
            .map(|bytes| {
                str::from_utf8(&bytes)
                    .ok()
                    .and_then(|text| Label::parse(text).ok())
                    .ok_or(ConnectFailure::Corrupt(name))
            })
            .transpose()
    }

    pub(crate) fn device(&self) -> Result<Option<StoredDevice>, ConnectFailure> {
        self.json(DEVICE_FILE)
    }

    pub(crate) fn save_device(&self, device: &StoredDevice) -> Result<(), ConnectFailure> {
        self.save_json(DEVICE_FILE, Some(device))
    }

    pub(crate) fn suspension(&self) -> Option<Suspension> {
        match self.json(SUSPENSION_FILE) {
            Ok(suspension) => suspension,
            Err(error) => {
                tracing::warn!(%error, "could not read the connect suspension");
                Some(Suspension::unknown())
            }
        }
    }

    pub(crate) fn generation(&self) -> Result<Option<Vec<u8>>, ConnectFailure> {
        self.load(KEY_FILE)
    }

    pub(crate) fn is_generation_active(
        &self,
        expected: Option<&[u8]>,
    ) -> Result<bool, ConnectFailure> {
        let kept = self.generation()?;
        if kept.as_deref() != expected {
            return Ok(false);
        }
        if let Some(bytes) = kept
            && let Ok(key) = DeviceKey::from_pkcs8(&bytes)
        {
            let id = key.device_id();
            if self
                .retiring_store()
                .load(&format!("{id}.{RETIRING_EXTENSION}"))?
                .is_some()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn save_suspension(&self, suspension: &Suspension) -> Result<(), ConnectFailure> {
        self.save_json(SUSPENSION_FILE, Some(suspension))
    }

    pub(crate) fn registration(&self) -> Result<Option<PendingRegistration>, ConnectFailure> {
        self.json(REGISTRATION_FILE)
    }

    pub(crate) fn save_registration(
        &self,
        registration: Option<&PendingRegistration>,
    ) -> Result<(), ConnectFailure> {
        self.save_json(REGISTRATION_FILE, registration)
    }

    pub(crate) fn retire(&self, retired_at: u64) -> Result<bool, ConnectFailure> {
        self.finish_retirement()?;
        let device = self.device()?;
        let registration = device
            .as_ref()
            .map(|device| PendingRegistration {
                relay: device.relay.clone(),
                location: device.location.clone(),
                sent: true,
            })
            .or(self.registration()?);
        let key = self.saved_device_key()?;
        let retired = registration.is_some() && key.is_some();
        if let (Some(registration), Some(key)) = (registration, key) {
            let retiring = RetiringDevice {
                path: self.retirement_path(&key.device_id()),
                id: key.device_id(),
                name: device.map(|device| device.name),
                relay: registration.relay,
                location: registration.location,
                key: key.pkcs8().to_vec(),
                retired_at,
                sent: registration.sent,
            };
            self.save_retirement(&retiring)?;
        }
        self.wipe()?;
        Ok(retired)
    }

    /// Finishes a retirement interrupted between its durable record and clearing the active slot.
    pub(crate) fn finish_retirement(&self) -> Result<(), ConnectFailure> {
        if self.retiring()? {
            self.wipe()?;
        }
        Ok(())
    }

    /// Whether a retirement record holds this slot's device key.
    fn retiring(&self) -> Result<bool, ConnectFailure> {
        let Some(key) = self.saved_device_key()? else {
            return Ok(false);
        };
        Ok(self
            .retiring_store()
            .load(&format!("{}.{RETIRING_EXTENSION}", key.device_id()))?
            .is_some())
    }

    pub(crate) fn retirements(&self) -> Result<Vec<RetiringDevice>, ConnectFailure> {
        let store = self.retiring_store();
        let entries = match fs::read_dir(&store.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut retiring = Vec::new();
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) => {
                    self.warn_retirement(&store.directory, &error);
                    continue;
                }
            };
            if path
                .extension()
                .is_some_and(|ext| ext == RETIRING_EXTENSION)
            {
                let load = || -> Result<Option<RetiringDevice>, ConnectFailure> {
                    let file = PrivateFile::new(path.clone(), FILE_LIMIT)?;
                    file.load()?
                        .data
                        .map(|bytes| Ok(serde_json::from_slice(&bytes)?))
                        .transpose()
                };
                match load() {
                    Ok(Some(mut device)) => {
                        device.path = path;
                        retiring.push(device);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if !matches!(error, ConnectFailure::Json(_)) {
                            self.warn_retirement(&path, &error);
                            continue;
                        }
                        match fs::rename(&path, path.with_extension(CORRUPT_EXTENSION)) {
                            Ok(()) => {
                                tracing::warn!(%error, path = %path.display(), "corrupt connect retirement quarantined");
                                #[cfg(unix)]
                                File::open(&store.directory)?.sync_all()?;
                            }
                            Err(error) => self.warn_retirement(&path, &error),
                        }
                    }
                }
            }
        }
        Ok(retiring)
    }

    pub(crate) fn has_retirements(&self) -> io::Result<bool> {
        match fs::read_dir(self.retiring_store().directory) {
            Ok(entries) => {
                for entry in entries {
                    if entry?
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == RETIRING_EXTENSION)
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn finish_revoke(&self, device: &RetiringDevice) -> Result<(), ConnectFailure> {
        for slot in iter::once(self.clone())
            .chain(self.kept_names()?.iter().map(|name| self.kept_slot(name)))
        {
            if slot.load(KEY_FILE)?.as_deref() == Some(device.key.as_slice()) {
                slot.wipe()?;
            }
        }
        self.sync_state()?;
        Self::save_file(PrivateFile::new(device.path.clone(), FILE_LIMIT)?, None)?;
        self.warnings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&device.path);
        Ok(())
    }

    pub(crate) fn warn_retirement(&self, subject: &Path, error: &dyn Display) {
        let mut warnings = self.warnings.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if warning_due(&mut warnings, subject, now) {
            tracing::warn!(%error, path = %subject.display(), "connect retirement failed; retrying");
        }
    }

    pub(crate) fn save_retirement(&self, device: &RetiringDevice) -> Result<(), ConnectFailure> {
        Self::save_file(
            PrivateFile::new(device.path.clone(), FILE_LIMIT)?,
            Some(&serde_json::to_vec(device)?),
        )
    }

    fn retirement_path(&self, id: &str) -> PathBuf {
        self.retiring_store()
            .directory
            .join(format!("{id}.{RETIRING_EXTENSION}"))
    }

    fn retiring_store(&self) -> Self {
        self.beside(self.state.join(RETIRING_DIRECTORY))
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

    /// The SHA-256 of the SubjectPublicKeyInfo of each TLS key the device
    /// made for a CA certificate, in hex, oldest first.
    pub(crate) fn key_history(&self) -> Result<Option<Vec<String>>, ConnectFailure> {
        self.json(KEYS_FILE)
    }

    pub(crate) fn save_key_history(&self, hashes: &[String]) -> Result<(), ConnectFailure> {
        self.save_json(KEYS_FILE, Some(&hashes))
    }

    /// Moves a key history that does not load aside, beside the original.
    /// One that loads by now, or is gone, was set aside or rebuilt by
    /// another writer, and stays as it is.
    pub(crate) fn set_aside_key_history(&self) -> Result<(), ConnectFailure> {
        if self.key_history().is_ok() {
            return Ok(());
        }
        let path = self.directory.join(KEYS_FILE);
        match fs::rename(&path, path.with_extension(CORRUPT_EXTENSION)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            renamed => renamed?,
        }
        #[cfg(unix)]
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// The unix second the key history last lost a key of a certificate
    /// the device ordered.
    pub(crate) fn keys_lost_at(&self) -> Result<Option<u64>, ConnectFailure> {
        self.json(KEYS_LOST_FILE)
    }

    pub(crate) fn save_keys_lost_at(&self, lost_at: u64) -> Result<(), ConnectFailure> {
        self.save_json(KEYS_LOST_FILE, Some(&lost_at))
    }

    pub(crate) fn transparency(&self) -> Result<Option<Watched>, ConnectFailure> {
        self.json(TRANSPARENCY_FILE)
    }

    pub(crate) fn save_transparency(&self, watched: &Watched) -> Result<(), ConnectFailure> {
        self.save_json(TRANSPARENCY_FILE, Some(watched))
    }

    /// Removes everything connect kept.
    pub(crate) fn wipe(&self) -> io::Result<()> {
        self.wipe_with(|| self.sync_state())
    }

    fn wipe_with(&self, sync: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let forgotten = self.state.join(FORGOTTEN_DIRECTORY);
        match fs::remove_dir_all(&forgotten) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        match fs::rename(&self.directory, &forgotten) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return sync(),
            result => result?,
        }
        match fs::remove_dir_all(&forgotten) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        sync()
    }

    /// Syncs the state directory, and the directory of kept devices when
    /// this store is one of them.
    fn sync_state(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            File::open(&self.state)?.sync_all()?;
            if let Some(parent) = self.directory.parent()
                && parent != self.state
            {
                File::open(parent)?.sync_all()?;
            }
        }
        Ok(())
    }

    fn file(&self, name: &str) -> Result<PrivateFile, PrivateFileError> {
        let limit = if name == TRANSPARENCY_FILE {
            TRANSPARENCY_FILE_LIMIT
        } else {
            FILE_LIMIT
        };
        PrivateFile::new(self.directory.join(name), limit)
    }

    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, ConnectFailure> {
        Ok(self.file(name)?.load()?.data)
    }

    /// Writes `contents`, or removes the file for `None`, over whatever
    /// another writer saved first.
    fn save(&self, name: &str, contents: Option<&[u8]>) -> Result<(), ConnectFailure> {
        #[cfg(test)]
        if self
            .failing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&name)
        {
            return Err(io::Error::other(SAVE_FAILED).into());
        }
        Self::save_file(self.file(name)?, contents)
    }

    /// A file that outgrew its limit cannot be loaded for its revision, so it
    /// is removed and replaced.
    fn save_file(file: PrivateFile, contents: Option<&[u8]>) -> Result<(), ConnectFailure> {
        loop {
            let snapshot = match file.load() {
                Err(PrivateFileError::TooLarge) => match fs::remove_file(file.path()) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => continue,
                },
                loaded => loaded?,
            };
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

fn warning_due(warnings: &mut HashMap<PathBuf, Instant>, subject: &Path, now: Instant) -> bool {
    if warnings
        .get(subject)
        .is_some_and(|last| now.duration_since(*last) < WARNING_INTERVAL)
    {
        return false;
    }
    warnings.insert(subject.to_owned(), now);
    true
}

/// A state directory only its owner may write to, as the server keeps its
/// own, so the private files in it open.
#[cfg(test)]
pub(crate) fn private_state() -> TempDir {
    let builder = &mut Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(PRIVATE_MODE));
    builder.tempdir().unwrap()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::io;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Instant;

    #[cfg(unix)]
    use super::NEXT_LABEL_FILE;
    #[cfg(unix)]
    use super::PRIVATE_MODE;
    use super::{
        CONNECT_DIRECTORY, CORRUPT_EXTENSION, DEVICE_FILE, FILE_LIMIT, FORGOTTEN_DIRECTORY,
        KEPT_DIRECTORY, KEY_FILE, KEYS_FILE, LABEL_FILE, PendingRegistration, RETIRING_EXTENSION,
        RetiringDevice, Store, StoredDevice, WARNING_INTERVAL, private_state, warning_due,
    };
    use crate::connect::ConnectFailure;
    use caudra_connect::label::Label;
    use test_case::test_case;

    const BLOCKED: &[u8] = b"blocked";
    const KEPT_LOCATION: &str = "eu";
    const EMPTY_SLOT: &str = "us";
    const KEY_HASH: &str = "5d41402abc4b2a76b9719d911017c592";
    const SYNC_FAILED: &str = "state directory sync failed";
    const OTHER_RECORD: &str = "renamed.json";
    #[cfg(unix)]
    const OTHER_ACCESS: u32 = 0o077;
    #[cfg(unix)]
    const OWNER_READ_WRITE: u32 = 0o600;
    #[cfg(unix)]
    const MODE_BITS: u32 = 0o777;
    const LEGACY_DEVICE: &str = r#"{"id":"id","name":"device","host":"device.d.example.net","relay":"https://relay.example.net"}"#;

    /// A key history another writer rebuilt or set aside first stays as
    /// that writer left it.
    #[test_case(true ; "rebuilt")]
    #[test_case(false ; "gone")]
    fn a_key_history_another_writer_handled_stays(rebuilt: bool) {
        let state = private_state();
        let store = Store::new(state.path());
        let hashes = [KEY_HASH.to_owned()];
        if rebuilt {
            store.save_key_history(&hashes).unwrap();
        }

        store.set_aside_key_history().unwrap();

        let kept = rebuilt.then(|| hashes.to_vec());
        assert_eq!(store.key_history().unwrap(), kept);
        assert!(
            !store
                .directory
                .join(KEYS_FILE)
                .with_extension(CORRUPT_EXTENSION)
                .exists()
        );
    }

    /// A file that outgrew its limit no longer loads, so a save replaces it.
    #[test]
    fn a_save_replaces_a_file_past_its_limit() {
        let state = private_state();
        let store = Store::new(state.path());
        let hashes = [KEY_HASH.to_owned()];
        store.save_key_history(&[]).unwrap();
        fs::write(store.directory.join(KEYS_FILE), vec![b' '; FILE_LIMIT + 1]).unwrap();
        assert!(store.key_history().is_err());

        store.save_key_history(&hashes).unwrap();

        assert_eq!(store.key_history().unwrap(), Some(hashes.to_vec()));
    }

    #[test_case((); "legacy_device")]
    fn a_device_saved_before_locations_and_labels_still_loads(_: ()) {
        let device: StoredDevice = serde_json::from_str(LEGACY_DEVICE).unwrap();
        assert_eq!((device.location, device.label_hash), (None, None));
    }

    #[test]
    fn the_label_is_made_once_owner_only_and_goes_with_a_wipe() {
        let state = private_state();
        let store = Store::new(state.path());

        assert_eq!(store.saved_label().unwrap(), None);

        let made = store.label().unwrap();

        assert_eq!(store.saved_label().unwrap(), Some(made.clone()));
        assert_eq!(store.label().unwrap(), made);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(store.directory.join(LABEL_FILE))
                .unwrap()
                .permissions()
                .mode()
                & MODE_BITS,
            OWNER_READ_WRITE
        );
        store.wipe().unwrap();
        assert_eq!(store.saved_label().unwrap(), None);
        assert_ne!(store.label().unwrap(), made);
    }

    enum Interrupted {
        BeforeTheRelayTookIt,
        AfterTheDeviceRecord,
        AfterTheLabelFile,
    }

    /// A pending label replaces the label only once the device record holds
    /// its hash, which the relay took, or once the label file already holds
    /// it. Otherwise the label stays and the rotation still waits.
    #[test_case(Interrupted::BeforeTheRelayTookIt, true ; "before_the_relay_took_it")]
    #[test_case(Interrupted::AfterTheDeviceRecord, false ; "after_the_device_record")]
    #[test_case(Interrupted::AfterTheLabelFile, false ; "after_the_label_file")]
    fn an_interrupted_rotation_settles_only_on_what_the_relay_took(
        interrupted: Interrupted,
        waits: bool,
    ) {
        let state = private_state();
        let store = Store::new(state.path());
        let live = store.label().unwrap();
        let next = store.next_label().unwrap();
        let accepted = match interrupted {
            Interrupted::BeforeTheRelayTookIt => live.hash(),
            Interrupted::AfterTheDeviceRecord => next.hash(),
            Interrupted::AfterTheLabelFile => {
                store
                    .save(LABEL_FILE, Some(next.as_str().as_bytes()))
                    .unwrap();
                next.hash()
            }
        };
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(store.directory.join(NEXT_LABEL_FILE))
                .unwrap()
                .permissions()
                .mode()
                & MODE_BITS,
            OWNER_READ_WRITE
        );

        let waiting = store.settle_rotation(Some(&accepted)).unwrap();

        let (label, pending) = if waits {
            (live, Some(next))
        } else {
            (next, None)
        };
        assert_eq!(waiting, pending);
        assert_eq!(store.saved_label().unwrap(), Some(label));
        assert_eq!(store.saved_next_label().unwrap(), pending);
    }

    #[test]
    fn a_corrupt_label_is_reported_not_replaced() {
        let state = private_state();
        let store = Store::new(state.path());
        store.save(LABEL_FILE, Some(BLOCKED)).unwrap();

        assert!(matches!(
            store.label(),
            Err(ConnectFailure::Corrupt(name)) if name == LABEL_FILE
        ));
        assert_eq!(store.load(LABEL_FILE).unwrap().as_deref(), Some(BLOCKED));
    }

    #[test_case((); "old_pending_record")]
    fn a_pending_registration_without_sent_is_ambiguous(_: ()) {
        let pending: PendingRegistration = serde_json::from_str(LEGACY_DEVICE).unwrap();
        assert!(pending.sent);
    }

    #[test_case((); "interrupted_retirement")]
    fn a_retirement_record_prevents_reuse_after_a_crash(_: ()) {
        let state = private_state();
        let store = Store::new(state.path());
        let key = store.device_key().unwrap();
        let device: StoredDevice = serde_json::from_str(LEGACY_DEVICE).unwrap();
        store.save_device(&device).unwrap();
        let retired = RetiringDevice {
            path: store.retirement_path(&key.device_id()),
            sent: true,
            id: key.device_id(),
            name: Some(device.name),
            relay: device.relay,
            location: None,
            key: key.pkcs8().into(),
            retired_at: 0,
        };
        store
            .retiring_store()
            .save_json(
                &format!("{}.{RETIRING_EXTENSION}", retired.id),
                Some(&retired),
            )
            .unwrap();
        let restarted = Store::new(state.path());
        restarted.finish_retirement().unwrap();
        assert!(restarted.device().unwrap().is_none());
        assert_ne!(
            restarted.device_key().unwrap().public_key(),
            key.public_key()
        );
        assert_eq!(restarted.retirements().unwrap().len(), 1);
        #[cfg(unix)]
        {
            let directory = restarted.retiring_store().directory;
            let path = directory.join(format!("{}.{RETIRING_EXTENSION}", retired.id));
            for path in [directory, path] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & OTHER_ACCESS,
                    0
                );
            }
        }
    }

    #[test_case((); "sync_failure")]
    fn retirement_wipe_syncs_after_removal_and_propagates_failure(_: ()) {
        let state = private_state();
        let store = Store::new(state.path());
        let key = store.device_key().unwrap();
        let device: StoredDevice = serde_json::from_str(LEGACY_DEVICE).unwrap();
        store.save_device(&device).unwrap();
        let retired = RetiringDevice {
            path: store.retirement_path(&key.device_id()),
            sent: true,
            id: key.device_id(),
            name: Some(device.name),
            relay: device.relay,
            location: None,
            key: key.pkcs8().into(),
            retired_at: 0,
        };
        store.save_retirement(&retired).unwrap();
        let blocked = store.directory.with_file_name(FORGOTTEN_DIRECTORY);
        fs::write(&blocked, BLOCKED).unwrap();
        assert!(store.finish_revoke(&retired).is_err());
        assert_eq!(store.retirements().unwrap().len(), 1);
        fs::remove_file(blocked).unwrap();
        let error = store
            .wipe_with(|| {
                assert!(!store.directory.exists());
                assert!(!store.directory.with_file_name(FORGOTTEN_DIRECTORY).exists());
                Err(io::Error::other(SYNC_FAILED))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), SYNC_FAILED);
        assert_eq!(store.retirements().unwrap().len(), 1);
        store.finish_revoke(&retired).unwrap();
        assert!(store.retirements().unwrap().is_empty());
    }

    #[test_case((); "corrupt_record")]
    fn malformed_retirement_does_not_hide_valid_records(_: ()) {
        let state = private_state();
        let store = Store::new(state.path());
        store.device_key().unwrap();
        store
            .save_device(&serde_json::from_str::<StoredDevice>(LEGACY_DEVICE).unwrap())
            .unwrap();
        store.retire(0).unwrap();
        store
            .retiring_store()
            .save("broken.json", Some(BLOCKED))
            .unwrap();
        assert_eq!(store.retirements().unwrap().len(), 1);
        assert!(store.has_retirements().unwrap());
    }

    #[test_case((); "quarantine")]
    fn malformed_retirement_is_quarantined_and_stops_retrying(_: ()) {
        let state = private_state();
        let store = Store::new(state.path());
        let retiring = store.retiring_store();
        retiring.save(OTHER_RECORD, Some(BLOCKED)).unwrap();
        assert!(store.has_retirements().unwrap());
        assert!(store.retirements().unwrap().is_empty());
        assert!(!store.has_retirements().unwrap());
        let path = retiring.directory.join(OTHER_RECORD);
        assert!(!path.exists());
        assert_eq!(
            fs::read(path.with_extension(CORRUPT_EXTENSION)).unwrap(),
            BLOCKED
        );
        assert!(store.retirements().unwrap().is_empty());
    }

    #[test_case((); "renamed_record")]
    fn retirement_removes_the_loaded_path_not_the_device_id(_: ()) {
        let state = private_state();
        let store = Store::new(state.path());
        store.device_key().unwrap();
        store
            .save_device(&serde_json::from_str::<StoredDevice>(LEGACY_DEVICE).unwrap())
            .unwrap();
        store.retire(0).unwrap();
        let original = store.retirements().unwrap().pop().unwrap();
        let renamed = original.path.with_file_name(OTHER_RECORD);
        fs::rename(&original.path, &renamed).unwrap();
        let mut loaded = store.retirements().unwrap().pop().unwrap();
        assert_eq!(loaded.path, renamed);
        loaded.id = DEVICE_FILE.into();
        store.save_retirement(&loaded).unwrap();
        assert!(!original.path.exists());
        store.finish_revoke(&loaded).unwrap();
        assert!(!renamed.exists());
        assert!(!store.has_retirements().unwrap());
    }

    #[test_case((); "daily_warning")]
    fn retirement_warnings_are_limited_per_record(_: ()) {
        let mut warnings = HashMap::new();
        let now = Instant::now();
        let path = Path::new(KEY_FILE);
        assert!(warning_due(&mut warnings, path, now));
        assert!(!warning_due(&mut warnings, path, now));
        assert!(warning_due(&mut warnings, Path::new(DEVICE_FILE), now));
        assert!(warning_due(&mut warnings, path, now + WARNING_INTERVAL));
    }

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

    /// Registers a device in `store`, answering its id and label.
    fn registered(store: &Store) -> (String, Label) {
        let id = store.device_key().unwrap().device_id();
        store
            .save_device(&serde_json::from_str::<StoredDevice>(LEGACY_DEVICE).unwrap())
            .unwrap();
        (id, store.label().unwrap())
    }

    #[test]
    fn a_parked_device_comes_back_whole() {
        let state = private_state();
        let store = Store::new(state.path());
        let (id, label) = registered(&store);
        let device = store.device().unwrap();

        store.park(KEPT_LOCATION, 0).unwrap();

        assert!(!store.directory.exists());
        assert_eq!(store.kept_locations().unwrap(), [KEPT_LOCATION]);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(state.path().join(KEPT_DIRECTORY))
                .unwrap()
                .permissions()
                .mode()
                & MODE_BITS,
            PRIVATE_MODE
        );
        store.restore(KEPT_LOCATION, 0).unwrap();
        assert_eq!(store.device_key().unwrap().device_id(), id);
        assert_eq!(store.saved_label().unwrap(), Some(label));
        assert_eq!(store.device().unwrap(), device);
        assert!(store.kept_locations().unwrap().is_empty());
        store.restore(KEPT_LOCATION, 0).unwrap();
        assert_eq!(store.device().unwrap(), device);
        assert!(store.retirements().unwrap().is_empty());
    }

    #[test]
    fn retiring_kept_devices_queues_them_with_the_others() {
        let state = private_state();
        let store = Store::new(state.path());
        let (id, _) = registered(&store);
        store.park(KEPT_LOCATION, 0).unwrap();

        assert!(store.retire_kept(0).unwrap());

        let retiring = store.retirements().unwrap();
        assert_eq!(retiring.len(), 1);
        assert_eq!(retiring[0].id, id);
        assert!(!state.path().join(KEPT_DIRECTORY).exists());
        assert!(!store.retire_kept(0).unwrap());
    }

    #[test]
    fn parking_over_a_kept_device_retires_it() {
        let state = private_state();
        let store = Store::new(state.path());
        let (first, _) = registered(&store);
        store.park(KEPT_LOCATION, 0).unwrap();
        let (second, _) = registered(&store);

        store.park(KEPT_LOCATION, 0).unwrap();

        let retiring = store.retirements().unwrap();
        assert_eq!(retiring.len(), 1);
        assert_eq!(retiring[0].id, first);
        store.restore(KEPT_LOCATION, 0).unwrap();
        assert_eq!(store.device_key().unwrap().device_id(), second);
    }

    #[test]
    fn restoring_retires_what_the_active_slot_held() {
        let state = private_state();
        let store = Store::new(state.path());
        let (kept, _) = registered(&store);
        store.park(KEPT_LOCATION, 0).unwrap();
        let (active, _) = registered(&store);

        store.restore(KEPT_LOCATION, 0).unwrap();

        assert_eq!(store.device_key().unwrap().device_id(), kept);
        let retiring = store.retirements().unwrap();
        assert_eq!(retiring.len(), 1);
        assert_eq!(retiring[0].id, active);
    }

    #[test]
    fn kept_locations_skip_what_keeps_no_device() {
        let state = private_state();
        let store = Store::new(state.path());
        registered(&store);
        store.park(KEPT_LOCATION, 0).unwrap();
        let kept = state.path().join(KEPT_DIRECTORY);
        store.kept(EMPTY_SLOT).save_key_history(&[]).unwrap();
        fs::write(kept.join(DEVICE_FILE), BLOCKED).unwrap();

        assert_eq!(store.kept_locations().unwrap(), [KEPT_LOCATION]);
        store.retire_kept(0).unwrap();
        assert!(!kept.join(EMPTY_SLOT).exists());
        assert!(kept.join(DEVICE_FILE).exists());
    }

    #[test]
    fn a_kept_device_whose_key_does_not_load_is_wiped_unrevoked() {
        let state = private_state();
        let store = Store::new(state.path());
        registered(&store);
        store.park(KEPT_LOCATION, 0).unwrap();
        let kept = store.kept(KEPT_LOCATION);
        kept.save(KEY_FILE, Some(BLOCKED)).unwrap();

        assert!(!store.retire_kept(0).unwrap());

        assert!(store.retirements().unwrap().is_empty());
        assert!(kept.device().unwrap().is_none());
    }

    #[test]
    fn revoking_a_kept_device_wipes_a_slot_its_retirement_left_behind() {
        let state = private_state();
        let store = Store::new(state.path());
        registered(&store);
        let device = store.device().unwrap().unwrap();
        store.park(KEPT_LOCATION, 0).unwrap();
        let kept = store.kept(KEPT_LOCATION);
        let key = kept.saved_device_key().unwrap().unwrap();
        kept.retire(0).unwrap();
        kept.save(KEY_FILE, Some(key.pkcs8())).unwrap();
        kept.save_device(&device).unwrap();

        assert!(store.kept_locations().unwrap().is_empty());
        let retiring = store.retirements().unwrap();
        store.finish_revoke(&retiring[0]).unwrap();

        assert!(kept.device().unwrap().is_none());
        assert!(store.retirements().unwrap().is_empty());
    }
}
