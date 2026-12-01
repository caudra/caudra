//! The browsers signed in to this server. Each is kept in the state directory
//! across restarts until it goes unused for [`DEVICE_LIFETIME`], reaches
//! [`DEVICE_MAX_AGE`], or is signed out, so the list is the whole of who may
//! call `/api` besides the command line. Only the SHA-256 of a device's token
//! is kept, never the token.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::{self, Display};
use std::fs::{self, OpenOptions};
use std::future;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Condvar;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Path as RoutePath, State};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_link::Acting;
use caudra_storage::atomic_write_permissions;
use http::header::USER_AGENT;
use http::{HeaderMap, StatusCode};
use jiff::{SignedDuration, Timestamp};
#[cfg(unix)]
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio::task::{self, JoinError};
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::auth::{Fingerprint, HubCaller, Principal, SHA256_BYTES};
use crate::device_routes::DeviceRoutes;
use crate::device_sessions::forget_signed_out;
#[cfg(unix)]
use crate::instance::{MODE_BITS, OTHERS_ACCESS, open_private_directory};
use crate::lifetime::Lifetime;
use crate::push::Registration;
use crate::route::Route;
use crate::routes::AppState;
use crate::{ServeError, print_warning};

pub(crate) const DEVICES_PATH: &str = "/api/devices";
pub(crate) const DEVICE_PATH: &str = "/api/devices/{id}";
pub(crate) const DEVICES_FILE: &str = "devices.json";
const DEVICES_MODE: u32 = 0o600;
/// A device signs in again once it went unused this long.
pub(crate) const DEVICE_LIFETIME: SignedDuration = SignedDuration::from_hours(30 * 24);
/// A device signs in again this long after it signed in, however often it is
/// used, so a token read off plain HTTP stops working in the end.
pub(crate) const DEVICE_MAX_AGE: SignedDuration = SignedDuration::from_hours(90 * 24);
/// How coarsely a device's last use is kept, so a busy page writes the file
/// at most this often.
pub(crate) const LAST_SEEN_STEP: SignedDuration = SignedDuration::from_hours(1);
/// The longest the expiry timer sleeps before it reads the wall clock again,
/// since its sleep stops while the system is suspended.
const LONGEST_EXPIRY_WAIT: Duration = Duration::from_secs(LAST_SEEN_STEP.as_secs().unsigned_abs());
/// Far more than the browsers one person signs in. Signing in one more signs
/// out the one unused longest.
pub(crate) const MAX_DEVICES: usize = 64;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const DEVICE_ID_BYTES: usize = 16;
pub(crate) const FALLBACK_LABEL: &str = "Browser";
const LABEL_JOINER: &str = " on ";
const NOT_A_DEVICE_ID: &str = "not a device id this version of Caudra mints";
const NOT_A_DIGEST: &str = "not a SHA-256 digest";
pub(crate) const SIGN_OUT_NOT_SAVED: &str = "Signed out, but the server could not save that. Its log says why, and the next sign-out or sign-in it saves saves this one too.\n";
/// What a sign-out that holds only until the server restarts answers, and
/// what the server prints then.
pub(crate) const SIGN_OUT_UNTIL_RESTART: &str = "Signed out until the server restarts: Caudra couldn't save this. Check that the state directory is writable, then sign out again.\n";
const SIGN_OUT_UNFINISHED: &str =
    "The sign-out did not finish. The server's log says why. Sign out again.\n";
#[cfg(test)]
pub(crate) const INJECTED_FAILURE: &str = "an injected write failure";
/// Earlier entries win: Edge and Opera also name Chrome, and Chrome names
/// Safari. The mobile apps send `Caudra/<version> (Android; <model>)` or
/// `Caudra/<version> (iOS; iPhone)`, with `iPad` on an iPad.
const BROWSERS: [(&str, &str); 8] = [
    ("Caudra/", "Caudra app"),
    ("Edg", "Edge"),
    ("OPR/", "Opera"),
    ("Firefox/", "Firefox"),
    ("FxiOS/", "Firefox"),
    ("CriOS/", "Chrome"),
    ("Chrome/", "Chrome"),
    ("Safari/", "Safari"),
];
/// Earlier entries win: Android names Linux, and an iPhone names Mac OS X.
const SYSTEMS: [(&str, &str); 7] = [
    ("iPhone", "iPhone"),
    ("iPad", "iPad"),
    ("Android", "Android"),
    ("CrOS", "ChromeOS"),
    ("Windows", "Windows"),
    ("Mac OS X", "macOS"),
    ("Linux", "Linux"),
];

/// Names one device in the list and in the routes that sign it out.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct DeviceId([u8; DEVICE_ID_BYTES]);

impl DeviceId {
    fn generate() -> Result<Self, ServeError> {
        let mut bytes = [0; DEVICE_ID_BYTES];
        getrandom::fill(&mut bytes).map_err(ServeError::Random)?;
        Ok(Self(bytes))
    }
}

impl TryFrom<String> for DeviceId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        URL_SAFE_NO_PAD
            .decode(id)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .map(Self)
            .ok_or(NOT_A_DEVICE_ID)
    }
}

impl From<DeviceId> for String {
    fn from(id: DeviceId) -> Self {
        id.to_string()
    }
}

impl Display for DeviceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct TokenDigest(Fingerprint);

impl TryFrom<String> for TokenDigest {
    type Error = &'static str;

    fn try_from(digest: String) -> Result<Self, Self::Error> {
        URL_SAFE_NO_PAD
            .decode(digest)
            .ok()
            .and_then(|bytes| <[u8; SHA256_BYTES]>::try_from(bytes).ok())
            .map(Self)
            .ok_or(NOT_A_DIGEST)
    }
}

impl From<TokenDigest> for String {
    fn from(digest: TokenDigest) -> Self {
        URL_SAFE_NO_PAD.encode(digest.0)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct DeviceRecord {
    id: DeviceId,
    label: String,
    token_sha256: TokenDigest,
    created_at: Timestamp,
    last_seen: Timestamp,
    expires_at: Timestamp,
    /// Where the server pushes to the device's app, which goes with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push: Option<Registration>,
}

/// The file as read, and as written from borrowed records.
#[derive(Serialize, Deserialize)]
struct DevicesFile<R = DeviceRecord> {
    devices: Vec<R>,
}

impl Default for DevicesFile {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
        }
    }
}

/// A device as the Devices panel lists it: signed in, or signed out in a
/// sign-out the file does not hold yet, which signing it out again retries.
#[derive(Serialize)]
pub(crate) struct DeviceView {
    id: DeviceId,
    label: String,
    created_at: Timestamp,
    last_seen: Timestamp,
    expires_at: Timestamp,
    current: bool,
    unsaved_sign_out: Option<NotSaved>,
    /// The host of the push service the device's app subscribed through,
    /// such as `ntfy.sh`.
    push: Option<String>,
    /// The ways the device holds a socket or an event stream open now, one
    /// for each, best first. Empty while it holds none.
    routes: Vec<Route>,
    /// The route of its latest request since the server started.
    last_route: Option<Route>,
}

/// What a restart does to a device whose sign-out the file does not hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NotSaved {
    /// The file is gone, so a restart signs every device out.
    FileRemoved,
    /// The file still lists the device, so a restart signs it in again.
    #[default]
    FileKept,
}

impl DeviceView {
    fn of(
        record: &DeviceRecord,
        current: bool,
        unsaved_sign_out: Option<NotSaved>,
        routes: &DeviceRoutes,
    ) -> Self {
        let (routes, last_route) = routes.of(&record.id);
        Self {
            id: record.id.clone(),
            label: record.label.clone(),
            created_at: record.created_at,
            last_seen: record.last_seen,
            expires_at: record.expires_at,
            current,
            unsaved_sign_out,
            push: record.push.as_ref().and_then(Registration::service),
            routes,
            last_route,
        }
    }
}

struct Device {
    record: DeviceRecord,
    /// Cancelled once the device is signed out, which closes its sockets.
    signed_out: CancellationToken,
}

/// Every signed-in device, by the digest of its token, and the devices
/// signed out since the file was last written, by id, which a retry may save,
/// with what became of the file when it could not hold them.
#[derive(Default)]
struct Held {
    devices: HashMap<TokenDigest, Device>,
    unsaved_sign_outs: HashMap<DeviceId, DeviceRecord>,
    not_saved: NotSaved,
    /// The generation the last push subscription kept got.
    push_generation: u64,
}

/// The device a token belongs to, and whether checking the token changed
/// what the file must keep.
#[derive(Default)]
struct Admission {
    device: Option<DeviceId>,
    changed: bool,
}

impl Held {
    fn sign_outs(&self) -> Vec<DeviceId> {
        self.unsaved_sign_outs.keys().cloned().collect()
    }

    fn saved(&mut self, sign_outs: &[DeviceId]) {
        for id in sign_outs {
            self.unsaved_sign_outs.remove(id);
        }
    }

    fn signed_in(&self, id: &DeviceId, now: Timestamp) -> bool {
        self.devices
            .values()
            .any(|device| device.record.id == *id && now < device.record.expires_at)
    }

    /// `registration` under a generation no other subscription kept has.
    fn generation(&mut self, mut registration: Registration) -> Registration {
        self.push_generation += 1;
        registration.generation = self.push_generation;
        registration
    }
}

/// What tests observe of the file's writes, and how they make one fail.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct WriteProbe {
    writes: Mutex<Writes>,
    changed: Condvar,
    pub failing: AtomicBool,
    pub removal_failing: AtomicBool,
    /// Each write waits while a test holds it, as on a disk slow to sync.
    pub disk: Mutex<()>,
}

/// The writes started, and the writes [`Devices::keep_later`] handed to a
/// blocking thread that have not ended yet.
#[cfg(test)]
#[derive(Default)]
struct Writes {
    started: usize,
    pending: usize,
}

#[cfg(test)]
impl WriteProbe {
    pub(crate) fn writes(&self) -> usize {
        self.counts().started
    }

    /// Whether `count` writes have started within `within`.
    pub(crate) fn started(&self, count: usize, within: Duration) -> bool {
        self.waited(within, |writes| writes.started < count)
    }

    /// Whether every write handed to a blocking thread ended within `within`.
    pub(crate) fn settled(&self, within: Duration) -> bool {
        self.waited(within, |writes| writes.pending > 0)
    }

    fn waited(&self, within: Duration, waiting: impl FnMut(&mut Writes) -> bool) -> bool {
        let (_writes, waited) = self
            .changed
            .wait_timeout_while(self.counts(), within, waiting)
            .unwrap();
        !waited.timed_out()
    }

    fn start(&self) {
        self.counts().started += 1;
        self.changed.notify_all();
    }

    fn hand_off(&self) {
        self.counts().pending += 1;
    }

    fn end_handed_off(&self) {
        self.counts().pending -= 1;
        self.changed.notify_all();
    }

    fn counts(&self) -> MutexGuard<'_, Writes> {
        self.writes.lock().unwrap()
    }
}

/// A sign-out that took effect though the file does not hold it. A retry,
/// or the next sign-in or sign-out the server saves, saves it.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UnsavedSignOut {
    /// The file is gone instead, so a restart signs every device out.
    #[error("{0}; removed the device list instead")]
    ListRemoved(ServeError),
    /// The file still lists the device, so a restart signs it in again.
    #[error("{error}; the device list could not be removed either: {removal}")]
    ListKept {
        error: ServeError,
        removal: io::Error,
    },
}

/// What a hub across a link told of the devices signed in to it, `None`
/// until it told, and what ends the sockets each of them opened here.
#[derive(Default)]
struct HubDevices {
    signed_in: Option<HashSet<String>>,
    closers: HashMap<String, CancellationToken>,
}

/// Every signed-in device and the file that keeps them across restarts.
pub(crate) struct Devices {
    path: PathBuf,
    stop: CancellationToken,
    held: Mutex<Held>,
    /// The devices of each hub this node serves, by the hub's id.
    hubs: Mutex<HashMap<String, HubDevices>>,
    /// Taken for each write of the file, so writes land in turn and the
    /// devices stay free to read while one syncs.
    saving: Mutex<()>,
    /// Wakes [`Devices::expire_when_due`] when a device signs in.
    signed_in: Notify,
    /// Moves each time the list changes.
    clock: Arc<watch::Sender<u64>>,
    routes: DeviceRoutes,
    #[cfg(test)]
    pub(crate) probe: WriteProbe,
}

impl Devices {
    /// Reads the devices kept in `directory`, which it makes private when
    /// missing. A file that is a link, is not a regular file of this user's,
    /// or that other users may read is refused, and one that does not parse
    /// is started over. Each device's sockets close with `stop`.
    pub(crate) fn load(
        directory: &Path,
        stop: CancellationToken,
        now: Timestamp,
    ) -> Result<Self, ServeError> {
        #[cfg(unix)]
        open_private_directory(directory)?;
        #[cfg(windows)]
        fs::create_dir_all(directory)?;
        let path = directory.join(DEVICES_FILE);
        let kept = read_devices(&path)?;
        let mut held = Held::default();
        let mut live: Vec<DeviceRecord> = kept
            .devices
            .into_iter()
            .map(|mut record| {
                record.expires_at = record
                    .expires_at
                    .min(expires(record.created_at, record.last_seen));
                record
            })
            .filter(|record| now < record.expires_at)
            .collect();
        live.sort_by_key(|record| Reverse((record.last_seen, record.created_at)));
        live.truncate(MAX_DEVICES);
        drop_shared_endpoints(&mut live);
        for mut record in live {
            record.push = record.push.map(|push| held.generation(push));
            let device = Device {
                record,
                signed_out: stop.child_token(),
            };
            held.devices
                .insert(device.record.token_sha256.clone(), device);
        }
        let clock = Arc::new(watch::Sender::new(0));
        Ok(Self {
            path,
            stop,
            held: Mutex::new(held),
            hubs: Mutex::default(),
            saving: Mutex::new(()),
            signed_in: Notify::new(),
            routes: DeviceRoutes::new(Arc::clone(&clock)),
            clock,
            #[cfg(test)]
            probe: WriteProbe::default(),
        })
    }

    /// What tells each change to the list.
    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.clock.subscribe()
    }

    fn changed(&self) {
        self.clock.send_modify(|clock| *clock += 1);
    }

    /// The routes each device reaches the hub over.
    pub(crate) fn routes(&self) -> &DeviceRoutes {
        &self.routes
    }

    #[cfg(test)]
    pub(crate) fn add(
        &self,
        fingerprint: Fingerprint,
        label: String,
        now: Timestamp,
    ) -> Result<DeviceId, ServeError> {
        self.add_by(fingerprint, label, now, None)
            .map(|id| id.expect("no minter to sign out"))
    }

    /// Signs in the device that holds the token `fingerprint` digests once
    /// the file keeps it, so a device that would not survive a restart never
    /// signs in. A full list makes room by signing out the device unused
    /// longest. `minter` is the browser that handed out the code, `None`
    /// for the command line, and `Ok(None)` once it is signed out. No
    /// sign-out can slip past: one during the write leaves the file written
    /// again without this device before any other write.
    pub(crate) fn add_by(
        &self,
        fingerprint: Fingerprint,
        label: String,
        now: Timestamp,
        minter: Option<&DeviceId>,
    ) -> Result<Option<DeviceId>, ServeError> {
        let signed_in = |held: &Held| minter.is_none_or(|minter| held.signed_in(minter, now));
        let id = DeviceId::generate()?;
        let record = DeviceRecord {
            id: id.clone(),
            label,
            token_sha256: TokenDigest(fingerprint),
            created_at: now,
            last_seen: now,
            expires_at: expires(now, now),
            push: None,
        };
        let _saving = self.saving();
        let (unused, kept, sign_outs) = {
            let held = self.held();
            if !signed_in(&held) {
                return Ok(None);
            }
            let unused = (held.devices.len() >= MAX_DEVICES)
                .then(|| {
                    held.devices
                        .iter()
                        .min_by_key(|(_, device)| device.record.last_seen)
                        .map(|(digest, _)| digest.clone())
                })
                .flatten();
            let kept: Vec<DeviceRecord> = held
                .devices
                .iter()
                .filter(|(digest, _)| Some(*digest) != unused.as_ref())
                .map(|(_, device)| device.record.clone())
                .collect();
            (unused, kept, held.sign_outs())
        };
        self.write(kept.iter().chain([&record]))?;
        let mut held = self.held();
        held.saved(&sign_outs);
        if !signed_in(&held) {
            drop(held);
            self.save_in_turn()?;
            return Ok(None);
        }
        if let Some(evicted) = unused.and_then(|unused| held.devices.remove(&unused)) {
            tracing::info!(max = MAX_DEVICES, "signed out the device unused longest");
            evicted.signed_out.cancel();
        }
        held.devices.insert(
            record.token_sha256.clone(),
            Device {
                record,
                signed_out: self.stop.child_token(),
            },
        );
        drop(held);
        self.signed_in.notify_one();
        self.changed();
        Ok(Some(id))
    }

    /// [`Devices::check`], with the file written on a blocking thread, so
    /// the request it admits waits for neither the write nor its fsync.
    pub(crate) fn admit_saving_later(
        self: &Arc<Self>,
        fingerprint: Fingerprint,
        now: Timestamp,
    ) -> Option<DeviceId> {
        let admission = self.check(fingerprint, now);
        if admission.changed {
            self.keep_later();
        }
        admission.device
    }

    /// The device that holds the token `fingerprint` digests, while it is
    /// signed in. Its first use in each [`LAST_SEEN_STEP`] moves its expiry.
    /// Both writes are best-effort: a device whose expiry was not saved is
    /// still refused after a restart, and one whose last use was not saved
    /// expires sooner.
    fn check(&self, fingerprint: Fingerprint, now: Timestamp) -> Admission {
        let digest = TokenDigest(fingerprint);
        let mut held = self.held();
        let Some(device) = held.devices.get_mut(&digest) else {
            return Admission::default();
        };
        if device.record.expires_at <= now {
            if let Some(expired) = held.devices.remove(&digest) {
                expired.signed_out.cancel();
            }
            drop(held);
            self.changed();
            return Admission {
                device: None,
                changed: true,
            };
        }
        let changed = now.duration_since(device.record.last_seen) >= LAST_SEEN_STEP;
        if changed {
            device.record.last_seen = now;
            device.record.expires_at = expires(device.record.created_at, now);
        }
        Admission {
            device: Some(device.record.id.clone()),
            changed,
        }
    }

    /// What closes the sockets `holder` opens: the server's stop for the
    /// command line and for a link's peer, whose sockets also end with the
    /// link, and for a device, its sign-out, the hub's device among them.
    /// `None` for a device that was signed out or has expired.
    pub(crate) fn closer(&self, holder: &Principal, now: Timestamp) -> Option<CancellationToken> {
        match holder {
            Principal::Hub(HubCaller {
                hub,
                on_behalf_of: Some(Acting::Device { id }),
            }) => {
                let mut hubs = self.hubs();
                let told = hubs.entry(hub.clone()).or_default();
                if told
                    .signed_in
                    .as_ref()
                    .is_some_and(|signed_in| !signed_in.contains(id))
                {
                    return None;
                }
                Some(
                    told.closers
                        .entry(id.clone())
                        .or_insert_with(|| self.stop.child_token())
                        .clone(),
                )
            }
            Principal::Cli | Principal::Hub(_) => Some(self.stop.clone()),
            Principal::Device(id) => self
                .held()
                .devices
                .values()
                .find(|device| device.record.id == *id && now < device.record.expires_at)
                .map(|device| device.signed_out.clone()),
        }
    }

    /// Notes that `signed_in` are the devices signed in to `hub` now, and
    /// closes what any other device of the hub opened here.
    pub(crate) fn hub_signed_in(&self, hub: &str, signed_in: HashSet<String>) {
        let mut hubs = self.hubs();
        let told = hubs.entry(hub.to_owned()).or_default();
        told.closers.retain(|id, closer| {
            let kept = signed_in.contains(id);
            if !kept {
                closer.cancel();
            }
            kept
        });
        told.signed_in = Some(signed_in);
    }

    /// The id of every device signed in at `now`, which a hub tells its
    /// nodes.
    pub(crate) fn signed_in_ids(&self, now: Timestamp) -> BTreeSet<String> {
        self.held()
            .devices
            .values()
            .filter(|device| now < device.record.expires_at)
            .map(|device| device.record.id.to_string())
            .collect()
    }

    /// Runs `work` while device `id` is signed in at `now`, and holds off
    /// signing it out until `work` ends. `None` for a device that was signed
    /// out or has expired.
    pub(crate) fn while_signed_in<T>(
        &self,
        id: &DeviceId,
        now: Timestamp,
        work: impl FnOnce() -> T,
    ) -> Option<T> {
        let held = self.held();
        let done = held.signed_in(id, now).then(work);
        drop(held);
        done
    }

    /// When device `id` signed in, while it is signed in at `now`.
    pub(crate) fn signed_in_at(&self, id: &DeviceId, now: Timestamp) -> Option<Timestamp> {
        self.held()
            .devices
            .values()
            .find(|device| device.record.id == *id && now < device.record.expires_at)
            .map(|device| device.record.created_at)
    }

    /// The label device `id` signed in under, while it is signed in.
    pub(crate) fn label(&self, id: &DeviceId) -> Option<String> {
        self.held()
            .devices
            .values()
            .find(|device| device.record.id == *id)
            .map(|device| device.record.label.clone())
    }

    /// Keeps `registration` as the push subscription of device `id`, or
    /// drops it with `None`, and writes the file. False when no device by
    /// that id is signed in. A push endpoint reaches one app, so another
    /// device that holds the same endpoint, as an app paired twice with this
    /// server does, loses its subscription: the newest registration takes
    /// over, and the phone gets each push once. A subscription other than
    /// the one the device holds gets a new generation, while the same one
    /// sent again keeps its own.
    pub(crate) fn set_push(
        &self,
        id: &DeviceId,
        registration: Option<Registration>,
        now: Timestamp,
    ) -> Result<bool, ServeError> {
        let _saving = self.saving();
        {
            let mut held = self.held();
            if !held.signed_in(id, now) {
                return Ok(false);
            }
            let kept = held
                .devices
                .values()
                .find(|device| device.record.id == *id)
                .and_then(|device| device.record.push.clone());
            let registration = registration.map(|registration| {
                match kept.filter(|kept| registration.same_subscription(kept)) {
                    Some(kept) => kept,
                    None => held.generation(registration),
                }
            });
            for device in held.devices.values_mut() {
                let record = &mut device.record;
                if record.id == *id {
                    record.push.clone_from(&registration);
                } else if let Some(taken) = &registration
                    && record
                        .push
                        .take_if(|push| push.endpoint == taken.endpoint)
                        .is_some()
                {
                    tracing::info!(
                        device = %id,
                        previous = %record.id,
                        kind = ?taken.kind,
                        "a device took over the push endpoint another device held"
                    );
                }
            }
        }
        self.changed();
        self.save_in_turn()?;
        Ok(true)
    }

    /// The push subscription of each device signed in at `now`.
    pub(crate) fn push_registrations(&self, now: Timestamp) -> Vec<(DeviceId, Registration)> {
        self.held()
            .devices
            .values()
            .filter(|device| now < device.record.expires_at)
            .filter_map(|device| {
                let record = &device.record;
                Some((record.id.clone(), record.push.clone()?))
            })
            .collect()
    }

    pub(crate) fn push_registration(&self, id: &DeviceId, now: Timestamp) -> Option<Registration> {
        self.held()
            .devices
            .values()
            .find(|device| device.record.id == *id && now < device.record.expires_at)
            .and_then(|device| device.record.push.clone())
    }

    pub(crate) fn has_push(
        &self,
        id: &DeviceId,
        registration: &Registration,
        now: Timestamp,
    ) -> bool {
        self.held().devices.values().any(|device| {
            device.record.id == *id
                && now < device.record.expires_at
                && device.record.push.as_ref() == Some(registration)
        })
    }

    /// Drops the push subscription of device `id` when it still names
    /// `endpoint`, as its push service said it is gone, and writes the file
    /// on a blocking thread.
    pub(crate) fn forget_push(self: &Arc<Self>, id: &DeviceId, endpoint: &str) {
        let forgotten = self
            .held()
            .devices
            .values_mut()
            .find(|device| device.record.id == *id)
            .and_then(|device| device.record.push.take_if(|push| push.endpoint == endpoint))
            .is_some();
        if forgotten {
            self.changed();
            self.keep_later();
        }
    }

    /// Signs out each device as it expires, so a socket it opened closes
    /// then though the device sends no request. Only a request moves a
    /// device's expiry, never its sockets. One timer waits for the nearest
    /// expiry; a sign-in wakes it, since only that may add a nearer one. It
    /// wakes at least every [`LONGEST_EXPIRY_WAIT`], so a suspend or a step of
    /// the wall clock delays an expiry by no more than that.
    pub(crate) async fn expire_when_due(self: Arc<Self>, clock: impl Fn() -> Timestamp) {
        loop {
            let now = clock();
            let wait = self.expire(now).map(|next| {
                Duration::try_from(next.duration_since(now))
                    .unwrap_or(Duration::ZERO)
                    .min(LONGEST_EXPIRY_WAIT)
            });
            tokio::select! {
                biased;
                () = self.stop.cancelled() => return,
                () = self.signed_in.notified() => {}
                () = async {
                    match wait {
                        Some(wait) => time::sleep(wait).await,
                        None => future::pending().await,
                    }
                } => {}
            }
        }
    }

    /// Signs out the devices expired at `now`, writing the file on a
    /// blocking thread, and returns when the next one expires.
    fn expire(self: &Arc<Self>, now: Timestamp) -> Option<Timestamp> {
        let mut held = self.held();
        let before = held.devices.len();
        held.devices.retain(|_, device| {
            let live = now < device.record.expires_at;
            if !live {
                device.signed_out.cancel();
            }
            live
        });
        let next = held
            .devices
            .values()
            .map(|device| device.record.expires_at)
            .min();
        let expired = before - held.devices.len();
        drop(held);
        if expired > 0 {
            tracing::info!(expired, "signed out expired devices");
            self.changed();
            self.keep_later();
        }
        next
    }

    /// The sign-outs not saved first, then newest use first.
    pub(crate) fn list(&self, current: Option<&DeviceId>, now: Timestamp) -> Vec<DeviceView> {
        let held = self.held();
        let signed_in = held
            .devices
            .values()
            .filter(|device| now < device.record.expires_at)
            .map(|device| {
                let record = &device.record;
                DeviceView::of(record, current == Some(&record.id), None, &self.routes)
            });
        let unsaved = held
            .unsaved_sign_outs
            .values()
            .map(|record| DeviceView::of(record, false, Some(held.not_saved), &self.routes));
        let mut listed: Vec<DeviceView> = signed_in.chain(unsaved).collect();
        listed.sort_by_key(|view| {
            (
                Reverse(view.unsaved_sign_out.is_some()),
                Reverse(view.last_seen),
            )
        });
        listed
    }

    /// Signs out device `id` at once: its next request gets 401 and its
    /// sockets close, even when the file cannot be written then. That error
    /// comes back, and a retry with the same id writes the file again. False
    /// when no device has that id.
    pub(crate) fn sign_out(&self, id: &DeviceId) -> Result<bool, UnsavedSignOut> {
        {
            let mut held = self.held();
            let digest = held
                .devices
                .iter()
                .find(|(_, device)| device.record.id == *id)
                .map(|(digest, _)| digest.clone());
            match digest.and_then(|digest| held.devices.remove(&digest)) {
                Some(device) => {
                    device.signed_out.cancel();
                    held.unsaved_sign_outs.insert(id.clone(), device.record);
                }
                None if held.unsaved_sign_outs.contains_key(id) => {}
                None => return Ok(false),
            }
        }
        self.changed();
        self.save_sign_outs()?;
        Ok(true)
    }

    /// Signs out every device at once, as rotating the secret would, and
    /// writes the file as [`Devices::sign_out`] does.
    pub(crate) fn sign_out_all(&self) -> Result<(), UnsavedSignOut> {
        {
            let mut held = self.held();
            let signed_out: Vec<Device> = held.devices.drain().map(|(_, device)| device).collect();
            for device in signed_out {
                device.signed_out.cancel();
                held.unsaved_sign_outs
                    .insert(device.record.id.clone(), device.record);
            }
        }
        self.changed();
        self.save_sign_outs()
    }

    /// Writes the devices left after a sign-out. When it cannot, it removes
    /// the file instead, which a full disk still allows, so a restart signs
    /// every browser out rather than signing the one signed out back in.
    /// When it cannot remove the file either, nothing on disk can hold the
    /// sign-out, which then lasts only until the server restarts.
    fn save_sign_outs(&self) -> Result<(), UnsavedSignOut> {
        let _saving = self.saving();
        let Err(error) = self.save_in_turn() else {
            return Ok(());
        };
        let removed = self.remove();
        self.held().not_saved = match removed {
            Ok(()) => NotSaved::FileRemoved,
            Err(_) => NotSaved::FileKept,
        };
        match removed {
            Ok(()) => {
                tracing::error!(
                    path = %self.path.display(),
                    %error,
                    "sign-out not saved; removed the device list, so every browser signs in again after a restart unless a retry saves it"
                );
                Err(UnsavedSignOut::ListRemoved(error))
            }
            Err(removal) => {
                tracing::error!(
                    path = %self.path.display(),
                    %error,
                    %removal,
                    "sign-out not saved and the device list not removed; a restart before a retry saves it signs the device in again"
                );
                Err(UnsavedSignOut::ListKept { error, removal })
            }
        }
    }

    /// Removes the file, which a file already gone also counts as.
    fn remove(&self) -> io::Result<()> {
        #[cfg(test)]
        if self.probe.removal_failing.load(Ordering::Relaxed) {
            return Err(io::Error::other(INJECTED_FAILURE));
        }
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// [`Devices::keep`] on a blocking thread, so no worker waits for the
    /// write. A task woken on a worker runs next on that worker, and no
    /// other worker takes it, so a write there would also hold back the
    /// sockets an expiry just closed.
    fn keep_later(self: &Arc<Self>) {
        let devices = Arc::clone(self);
        #[cfg(test)]
        self.probe.hand_off();
        task::spawn_blocking(move || {
            devices.keep();
            #[cfg(test)]
            devices.probe.end_handed_off();
        });
    }

    /// Writes the devices, or logs why it could not.
    fn keep(&self) {
        let _saving = self.saving();
        if let Err(error) = self.save_in_turn() {
            tracing::error!(path = %self.path.display(), %error, "signed-in devices not saved");
        }
    }

    /// Writes the devices signed in now, once the caller holds
    /// [`Devices::saving`], so the last write holds the latest of them.
    fn save_in_turn(&self) -> Result<(), ServeError> {
        let (records, sign_outs) = {
            let held = self.held();
            let records: Vec<DeviceRecord> = held
                .devices
                .values()
                .map(|device| device.record.clone())
                .collect();
            (records, held.sign_outs())
        };
        self.write(records.iter())?;
        self.held().saved(&sign_outs);
        Ok(())
    }

    /// Replaces the file whole, so a reader never sees half of it, and a link
    /// put in its place is replaced rather than followed.
    fn write<'a>(&self, records: impl Iterator<Item = &'a DeviceRecord>) -> Result<(), ServeError> {
        #[cfg(test)]
        {
            self.probe.start();
            drop(self.probe.disk.lock());
            if self.probe.failing.load(Ordering::Relaxed) {
                return Err(io::Error::other(INJECTED_FAILURE).into());
            }
        }
        let mut devices: Vec<&DeviceRecord> = records.collect();
        devices.sort_by_key(|record| record.created_at);
        let json = serde_json::to_vec_pretty(&DevicesFile { devices }).map_err(|source| {
            ServeError::Record {
                path: self.path.clone(),
                source,
            }
        })?;
        atomic_write_permissions(&self.path, &json, DEVICES_MODE)?;
        Ok(())
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hubs(&self) -> MutexGuard<'_, HashMap<String, HubDevices>> {
        self.hubs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn saving(&self) -> MutexGuard<'_, ()> {
        self.saving.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A device used last at `last_seen` expires [`DEVICE_LIFETIME`] after it,
/// or [`DEVICE_MAX_AGE`] after it signed in at `created_at`, whichever is
/// sooner.
fn expires(created_at: Timestamp, last_seen: Timestamp) -> Timestamp {
    let after = |at: Timestamp, lifetime| at.checked_add(lifetime).unwrap_or(Timestamp::MAX);
    after(last_seen, DEVICE_LIFETIME).min(after(created_at, DEVICE_MAX_AGE))
}

/// Leaves each push endpoint with the first of `records` that holds it, the
/// device used most recently, as a file written before
/// [`Devices::set_push`] let one endpoint go to one device may list it twice.
fn drop_shared_endpoints(records: &mut [DeviceRecord]) {
    let mut held = HashSet::new();
    for record in records {
        if record
            .push
            .take_if(|push| !held.insert(push.endpoint.clone()))
            .is_some()
        {
            tracing::info!(
                device = %record.id,
                "dropped a push subscription a device used more recently holds too"
            );
        }
    }
}

/// Opens the file without following a link, and checks the file it opened.
/// `O_NONBLOCK` keeps the open of a FIFO from waiting for a writer.
fn read_devices(path: &Path) -> Result<DevicesFile, ServeError> {
    let in_the_way = || ServeError::DevicesInTheWay {
        path: path.to_owned(),
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(DevicesFile::default());
        }
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Err(in_the_way()),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(in_the_way());
    }
    #[cfg(unix)]
    {
        if metadata.uid() != geteuid().as_raw() {
            return Err(in_the_way());
        }
        let mode = metadata.mode() & MODE_BITS;
        if mode & OTHERS_ACCESS != 0 {
            return Err(ServeError::DevicesNotPrivate {
                path: path.to_owned(),
                mode,
            });
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        tracing::warn!(path = %path.display(), %error, "unreadable device list; every browser signs in again");
        DevicesFile::default()
    }))
}

/// A short name for the browser that sent `headers`, such as "Firefox on
/// Android", made only of names this server knows, so nothing a page sends
/// reaches the list.
pub(crate) fn device_label(headers: &HeaderMap) -> String {
    let agent = headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let named = |names: &[(&str, &'static str)]| {
        names
            .iter()
            .find(|(marker, _)| agent.contains(marker))
            .map(|(_, name)| *name)
    };
    match (named(&BROWSERS), named(&SYSTEMS)) {
        (Some(browser), Some(system)) => format!("{browser}{LABEL_JOINER}{system}"),
        (Some(name), None) | (None, Some(name)) => name.to_owned(),
        (None, None) => FALLBACK_LABEL.to_owned(),
    }
}

pub(crate) async fn list(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Json<Vec<DeviceView>> {
    let current = match &principal {
        Principal::Device(id) => Some(id),
        Principal::Cli | Principal::Hub(_) => None,
    };
    Json(state.auth.devices().list(current, Timestamp::now()))
}

pub(crate) async fn sign_out(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    RoutePath(id): RoutePath<String>,
) -> Result<StatusCode, (StatusCode, &'static str)> {
    let Ok(id) = DeviceId::try_from(id) else {
        return Ok(StatusCode::NOT_FOUND);
    };
    if !signing_out(&lifetime, move || {
        let signed_out = state.auth.devices().sign_out(&id);
        forget_signed_out(&state);
        signed_out
    })
    .await?
    {
        return Ok(StatusCode::NOT_FOUND);
    }
    tracing::info!("signed out a device");
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn sign_out_all(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
) -> Result<StatusCode, (StatusCode, &'static str)> {
    signing_out(&lifetime, move || {
        let signed_out = state.auth.sign_out_all();
        forget_signed_out(&state);
        signed_out
    })
    .await?;
    tracing::info!("signed out every device");
    Ok(StatusCode::NO_CONTENT)
}

/// Runs `writing`, which writes the device list, on a blocking thread, and
/// holds the connection open until it ends, so the reply the write holds
/// back still reaches its client. A sign-out wakes the sockets it closes
/// before it writes. A task that a worker wakes runs next on that worker,
/// and no other worker takes it, so on a worker those sockets would wait
/// out the file's fsync.
pub(crate) async fn off_workers<T: Send + 'static>(
    lifetime: &Lifetime,
    writing: impl FnOnce() -> T + Send + 'static,
) -> Result<T, JoinError> {
    let _held = lifetime.hold_open();
    task::spawn_blocking(writing).await
}

async fn signing_out<T: Send + 'static>(
    lifetime: &Lifetime,
    sign_out: impl FnOnce() -> Result<T, UnsavedSignOut> + Send + 'static,
) -> Result<T, (StatusCode, &'static str)> {
    match off_workers(lifetime, sign_out).await {
        Ok(signed_out) => signed_out.map_err(unsaved_reply),
        Err(error) => {
            tracing::error!(%error, "a sign-out did not finish");
            Err((StatusCode::INTERNAL_SERVER_ERROR, SIGN_OUT_UNFINISHED))
        }
    }
}

/// Tells the page that its sign-out took effect but was not saved. One that
/// lasts only until the server restarts is a warning on the server's own
/// output too, so it does not go unnoticed in its log.
fn unsaved_reply(unsaved: UnsavedSignOut) -> (StatusCode, &'static str) {
    tracing::error!(error = %unsaved, "signed out, but not saved");
    match unsaved {
        UnsavedSignOut::ListRemoved(_) => (StatusCode::INTERNAL_SERVER_ERROR, SIGN_OUT_NOT_SAVED),
        UnsavedSignOut::ListKept { .. } => {
            print_warning(SIGN_OUT_UNTIL_RESTART.trim_end());
            (StatusCode::INSUFFICIENT_STORAGE, SIGN_OUT_UNTIL_RESTART)
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::pin::pin;
    use std::sync::LazyLock;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::task::Poll;
    use std::thread;
    use std::time::Instant;

    use http::{HeaderValue, Method};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::runtime::{Builder, Runtime};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::acp_socket::TICKET_PATH;
    use crate::auth::fingerprint;
    use crate::instance::SERVE_DIRECTORY;
    use crate::push::PushKind;
    use crate::routes::INFO_PATH;
    use crate::test_server::TestServer;
    use crate::{DRAIN_BUDGET, Limits, SERVE_LIMITS, WORKER_THREADS};

    const WAIT: Duration = Duration::from_secs(10);
    const SHORT_LIFETIME: Duration = Duration::from_millis(500);
    /// Past a connection's lifetime and the drain after it, with room for a
    /// loaded machine to drop it.
    const OUTLIVES_THE_CONNECTION: Duration = SHORT_LIFETIME
        .saturating_add(DRAIN_BUDGET)
        .saturating_add(SHORT_LIFETIME);
    const NOT_WRITTEN: &str = "the device list was never written";
    const WAITED_FOR_THE_WRITE: &str = "a request waited for the device list's write";
    const ANSWERED_BEFORE_SAVED: &str = "answered before the device list was saved";
    const NOT_SETTLED: &str = "a write handed to a blocking thread never ended";
    const TOKEN: &str = "a device token";
    const OTHER_TOKEN: &str = "another device token";
    const LABEL: &str = "Firefox on Linux";
    const NOT_SIGNED_IN: &str = "the device was not signed in";
    const STILL_SIGNED_IN: &str = "a device stayed signed in";
    const SOCKETS_LEFT_OPEN: &str = "a signed-out device's sockets stayed open";
    const CORRUPT: &str = "{ not json";
    #[cfg(unix)]
    const ELSEWHERE: &str = "elsewhere.json";
    #[cfg(unix)]
    const READABLE_BY_OTHERS: u32 = 0o644;
    const MINUTE: SignedDuration = SignedDuration::from_mins(1);
    /// Just within a lifetime, so each use moves the expiry.
    const USED_AGAIN_AFTER: SignedDuration = DEVICE_LIFETIME.checked_sub(LAST_SEEN_STEP).unwrap();
    const USES_BEFORE_MAX_AGE: i32 = 3;
    const NOT_EXPIRED: &str = "a device stayed signed in past its expiry";
    const SAVED_ANYWAY: &str = "a write that failed was reported saved";
    const RETRY_IGNORED: &str = "a retry of a sign-out not saved found no device";
    const CLOCK_STILL: &str = "the devices changed but their clock did not move";
    const FIREFOX_ANDROID: &str =
        "Mozilla/5.0 (Android 14; Mobile; rv:128.0) Gecko/128.0 Firefox/128.0";
    const SAFARI_IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
    const EDGE_WINDOWS: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0";
    const HEADLESS_LINUX: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/126.0.0.0 Safari/537.36";
    const CURL: &str = "curl/8.5.0";
    const MARKUP: &str = "<script>alert(1)</script> Firefox/1";
    const APP_ANDROID: &str = "Caudra/0.3.0 (Android; Pixel 8)";
    const APP_IPHONE: &str = "Caudra/0.3.0 (iOS; iPhone)";
    const APP_IPAD: &str = "Caudra/0.3.0 (iOS; iPad)";
    const APP_MARKUP_MODEL: &str = "Caudra/0.3.0 (Android; <b>Evil</b>)";
    const SHARED_ENDPOINT: &str = "https://push.example.net/v1/shared";
    const OTHER_ENDPOINT: &str = "https://push.example.net/v1/other";
    const P256DH: &str = "a subscriber's public key";
    const AUTH: &str = "a subscriber's auth secret";
    const OTHER_P256DH: &str = "another subscriber's public key";

    /// Where a test outside a runtime runs the writes
    /// [`Devices::admit_saving_later`] hands off.
    static BLOCKING: LazyLock<Runtime> =
        LazyLock::new(|| Builder::new_current_thread().build().unwrap());

    fn now() -> Timestamp {
        Timestamp::from_second(1_800_000_000).unwrap()
    }

    /// The private directory a server keeps its devices in, which the
    /// first load makes.
    fn directory(dir: &TempDir) -> PathBuf {
        dir.path().join(SERVE_DIRECTORY)
    }

    fn file(dir: &TempDir) -> PathBuf {
        directory(dir).join(DEVICES_FILE)
    }

    fn load(dir: &TempDir, now: Timestamp) -> Arc<Devices> {
        Arc::new(Devices::load(&directory(dir), CancellationToken::new(), now).unwrap())
    }

    fn signed_in(dir: &TempDir) -> (Arc<Devices>, DeviceId) {
        let devices = load(dir, now());
        let id = devices
            .add(fingerprint(TOKEN), LABEL.to_owned(), now())
            .unwrap();
        (devices, id)
    }

    /// A browser signed out while the device its code signs in is written gets that device
    /// no token: the add answers none and writes the file again at once, so the file keeps
    /// neither the new device nor the browser that signed out.
    #[test]
    fn a_minter_signed_out_during_the_write_signs_nobody_in() {
        let dir = TempDir::new().unwrap();
        let (devices, minter) = signed_in(&dir);
        let writes = devices.probe.writes();
        let disk = devices.probe.disk.lock().unwrap();

        let (added, signed_out) = thread::scope(|scope| {
            let adding = scope.spawn(|| {
                devices.add_by(
                    fingerprint(OTHER_TOKEN),
                    LABEL.to_owned(),
                    now(),
                    Some(&minter),
                )
            });
            assert!(devices.probe.started(writes + 1, WAIT), "{NOT_WRITTEN}");
            let signing_out = scope.spawn(|| devices.sign_out(&minter));
            let deadline = Instant::now() + WAIT;
            while devices.label(&minter).is_some() && Instant::now() < deadline {
                thread::yield_now();
            }
            assert!(devices.label(&minter).is_none(), "{STILL_SIGNED_IN}");
            drop(disk);
            (adding.join().unwrap(), signing_out.join().unwrap())
        });

        assert_eq!(added.unwrap(), None);
        assert!(signed_out.unwrap());
        assert_eq!(devices.probe.writes(), writes + 3);
        let kept = read_devices(&directory(&dir).join(DEVICES_FILE)).unwrap();
        assert!(kept.devices.is_empty(), "{STILL_SIGNED_IN}");
    }

    fn fail_writes(devices: &Devices, failing: bool) {
        devices.probe.failing.store(failing, Ordering::Relaxed);
    }

    fn fail_removal(devices: &Devices, failing: bool) {
        devices
            .probe
            .removal_failing
            .store(failing, Ordering::Relaxed);
    }

    enum SignOut {
        One,
        Every,
    }

    fn writes(devices: &Devices) -> usize {
        devices.probe.writes()
    }

    impl Devices {
        /// [`Devices::admit_saving_later`], once the write it hands to a
        /// blocking thread has ended.
        fn admit_settled(
            self: &Arc<Self>,
            fingerprint: Fingerprint,
            now: Timestamp,
        ) -> Option<DeviceId> {
            let _blocking = BLOCKING.enter();
            let device = self.admit_saving_later(fingerprint, now);
            assert!(self.probe.settled(WAIT), "{NOT_SETTLED}");
            device
        }
    }

    fn after(duration: SignedDuration) -> Timestamp {
        now().checked_add(duration).unwrap()
    }

    /// The time since `started` on tokio's clock, which a test pauses, from
    /// [`now`].
    fn paused_clock(started: time::Instant) -> impl Fn() -> Timestamp + Copy {
        move || after(SignedDuration::try_from(started.elapsed()).unwrap())
    }

    fn std_duration(duration: SignedDuration) -> Duration {
        Duration::try_from(duration).unwrap()
    }

    /// A runtime with as many workers as the server's.
    fn workers() -> Runtime {
        Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .enable_all()
            .build()
            .unwrap()
    }

    /// A task on `runtime` that ends once `sockets` close, as a socket's
    /// task does, already waiting on them when this returns.
    fn waiting_for_close(runtime: &Runtime, sockets: CancellationToken) -> JoinHandle<()> {
        let (waiting, waits) = mpsc::channel();
        let closed = runtime.spawn(async move {
            let mut closed = pin!(sockets.cancelled_owned());
            let open =
                future::poll_fn(|context| Poll::Ready(closed.as_mut().poll(context).is_pending()))
                    .await;
            waiting.send(open).unwrap();
            closed.await;
        });
        assert!(waits.recv().unwrap(), "{SOCKETS_LEFT_OPEN}");
        closed
    }

    enum Saving {
        Login,
        SignOut,
        SignOutAll,
    }

    impl Saving {
        /// Sends the request that writes the device list, signing `device`
        /// out for a sign-out, and returns its status.
        fn send(&self, server: &TestServer, device: &str) -> StatusCode {
            let secret = server.server.secret().expose();
            let path = match self {
                Self::Login => return server.redeem(&server.login_code()).status,
                Self::SignOut => format!("{DEVICES_PATH}/{device}"),
                Self::SignOutAll => DEVICES_PATH.to_owned(),
            };
            server
                .send(Method::DELETE, &path, |request| request.bearer_auth(secret))
                .status
        }

        fn saved(&self) -> StatusCode {
            match self {
                Self::Login => StatusCode::OK,
                Self::SignOut | Self::SignOutAll => StatusCode::NO_CONTENT,
            }
        }

        /// What a device the write does not sign out gets meanwhile.
        fn staying(&self) -> StatusCode {
            match self {
                Self::Login | Self::SignOut => StatusCode::OK,
                Self::SignOutAll => StatusCode::UNAUTHORIZED,
            }
        }
    }

    /// The status `credential` gets for `path`, unless it takes longer than
    /// [`WAIT`].
    fn answered(
        server: &TestServer,
        method: Method,
        path: &str,
        credential: &str,
    ) -> Option<StatusCode> {
        let request = server.request(method, path).bearer_auth(credential);
        server
            .block_on(async { time::timeout(WAIT, request.send()).await })
            .ok()
            .map(|sent| sent.unwrap().status())
    }

    /// The write stalls, as on a disk slow to sync, while other requests
    /// read the devices and the codes it changes.
    #[test_case(Saving::Login ; "sign_in")]
    #[test_case(Saving::SignOut ; "sign_out")]
    #[test_case(Saving::SignOutAll ; "sign_out_of_every_device")]
    fn requests_are_answered_while_the_device_list_is_written(saving: Saving) {
        let server = TestServer::start();
        let leaving = server.device_token();
        let staying = server.device_token();
        let device = server.device_id(&leaving);
        let secret = server.server.secret().expose();
        let probe = &server.server.auth.devices().probe;
        let writes = probe.writes();
        let disk = probe.disk.lock().unwrap();

        let (started, answers, replied_first, reply) = thread::scope(|scope| {
            let writing = scope.spawn(|| saving.send(&server, &device));
            let started = probe.started(writes + 1, WAIT);
            let answers = [
                answered(&server, Method::GET, DEVICES_PATH, secret),
                answered(&server, Method::POST, TICKET_PATH, secret),
                answered(&server, Method::GET, INFO_PATH, &staying),
            ];
            let replied_first = writing.is_finished();
            drop(disk);
            (started, answers, replied_first, writing.join().unwrap())
        });

        assert!(started, "{NOT_WRITTEN}");
        assert_eq!(
            answers,
            [
                Some(StatusCode::OK),
                Some(StatusCode::OK),
                Some(saving.staying())
            ],
            "{WAITED_FOR_THE_WRITE}"
        );
        assert!(!replied_first, "{ANSWERED_BEFORE_SAVED}");
        assert_eq!(reply, saving.saved());
    }

    /// The write outlasts its connection's lifetime and the drain after it,
    /// as on a disk slow to sync, so only a connection held open carries the
    /// reply.
    #[test_case(Saving::Login ; "sign_in")]
    #[test_case(Saving::SignOut ; "sign_out")]
    #[test_case(Saving::SignOutAll ; "sign_out_of_every_device")]
    fn reply_outlives_its_connection_while_the_device_list_is_written(saving: Saving) {
        let server = TestServer::start_with(Limits {
            lifetime: SHORT_LIFETIME,
            ..SERVE_LIMITS
        });
        let auth = &server.server.auth;
        auth.redeem(
            &server.login_code(),
            LABEL.to_owned(),
            LABEL.to_owned(),
            Instant::now(),
        )
        .unwrap();
        let device = String::from(auth.devices().list(None, Timestamp::now()).remove(0).id);
        let probe = &auth.devices().probe;
        let writes = probe.writes();
        let disk = probe.disk.lock().unwrap();
        let (replied, replies) = mpsc::channel();

        let (started, early, reply) = thread::scope(|scope| {
            scope.spawn(|| replied.send(saving.send(&server, &device)));
            let started = probe.started(writes + 1, WAIT);
            let early = replies.recv_timeout(OUTLIVES_THE_CONNECTION);
            drop(disk);
            (started, early, replies.recv_timeout(WAIT))
        });

        assert!(started, "{NOT_WRITTEN}");
        assert_eq!(
            early,
            Err(RecvTimeoutError::Timeout),
            "{ANSWERED_BEFORE_SAVED}"
        );
        assert_eq!(reply, Ok(saving.saved()));
    }

    /// The expiry's write stalls, as on a disk slow to sync, and the expired
    /// device's sockets close before it ends.
    #[test]
    fn expired_device_sockets_close_while_the_expiry_is_saved() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let runtime = workers();
        let sockets = devices.closer(&Principal::Device(id), now()).unwrap();
        let closed = waiting_for_close(&runtime, sockets);
        let writes = writes(&devices);
        let disk = devices.probe.disk.lock().unwrap();

        let expiring =
            runtime.spawn(Arc::clone(&devices).expire_when_due(|| after(DEVICE_LIFETIME)));
        let closed = runtime.block_on(async { time::timeout(WAIT, closed).await });
        let started = devices.probe.started(writes + 1, WAIT);
        drop(disk);
        expiring.abort();

        assert!(closed.is_ok(), "{SOCKETS_LEFT_OPEN}");
        assert!(started, "{NOT_WRITTEN}");
    }

    /// The use's write stalls, as on a disk slow to sync, and the request it
    /// admits or refuses does not wait for it.
    #[test_case(LAST_SEEN_STEP, true ; "a_use_that_moves_its_expiry")]
    #[test_case(DEVICE_LIFETIME, false ; "a_use_past_its_expiry")]
    fn request_is_answered_while_its_use_is_saved(used: SignedDuration, admitted: bool) {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let runtime = workers();
        let sockets = devices.closer(&Principal::Device(id), now()).unwrap();
        let writes = writes(&devices);
        let disk = devices.probe.disk.lock().unwrap();

        let admitting = runtime.spawn({
            let devices = Arc::clone(&devices);
            async move {
                devices
                    .admit_saving_later(fingerprint(TOKEN), after(used))
                    .is_some()
            }
        });
        let answered = runtime.block_on(async { time::timeout(WAIT, admitting).await });
        let started = devices.probe.started(writes + 1, WAIT);
        let closed = sockets.is_cancelled();
        drop(disk);

        assert_eq!(
            answered.ok().map(Result::unwrap),
            Some(admitted),
            "{WAITED_FOR_THE_WRITE}"
        );
        assert!(started, "{NOT_WRITTEN}");
        assert_eq!(closed, !admitted, "{SOCKETS_LEFT_OPEN}");
    }

    #[test]
    fn restart_keeps_the_device() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        drop(devices);

        let restarted = load(&dir, now());

        assert_eq!(restarted.admit_settled(fingerprint(TOKEN), now()), Some(id));
        assert_eq!(restarted.list(None, now())[0].label, LABEL);
    }

    #[test]
    fn file_keeps_only_the_digest_of_the_token() {
        let dir = TempDir::new().unwrap();
        signed_in(&dir);

        let written = std::fs::read_to_string(file(&dir)).unwrap();

        assert!(!written.contains(TOKEN));
        assert!(written.contains(&String::from(TokenDigest(fingerprint(TOKEN)))));
    }

    #[test]
    fn forged_token_is_not_a_device() {
        let dir = TempDir::new().unwrap();
        signed_in(&dir);

        assert_eq!(
            load(&dir, now()).admit_settled(fingerprint(OTHER_TOKEN), now()),
            None
        );
    }

    #[test_case(DEVICE_LIFETIME - MINUTE, true ; "about_to_expire")]
    #[test_case(DEVICE_LIFETIME, false ; "expired")]
    fn device_unused_for_its_lifetime_signs_in_again(unused: SignedDuration, admitted: bool) {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let later = now().checked_add(unused).unwrap();

        assert_eq!(
            devices.closer(&Principal::Device(id), later).is_some(),
            admitted
        );
        assert_eq!(
            devices.admit_settled(fingerprint(TOKEN), later).is_some(),
            admitted
        );
        assert_eq!(
            load(&dir, later)
                .admit_settled(fingerprint(TOKEN), later)
                .is_some(),
            admitted
        );
    }

    #[test]
    fn restart_forgets_an_expired_device() {
        let dir = TempDir::new().unwrap();
        signed_in(&dir);
        let later = now().checked_add(DEVICE_LIFETIME).unwrap();

        load(&dir, later)
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), later)
            .unwrap();

        let written = std::fs::read_to_string(file(&dir)).unwrap();
        assert!(!written.contains(&String::from(TokenDigest(fingerprint(TOKEN)))));
    }

    #[test]
    fn each_use_moves_the_expiry_after_a_step() {
        let dir = TempDir::new().unwrap();
        let (devices, _) = signed_in(&dir);
        let used = now().checked_add(LAST_SEEN_STEP).unwrap();
        devices.admit_settled(fingerprint(TOKEN), used).unwrap();

        let past_first_expiry = expires(now(), now()).checked_add(MINUTE).unwrap();

        assert!(
            load(&dir, past_first_expiry)
                .admit_settled(fingerprint(TOKEN), past_first_expiry)
                .is_some(),
            "{NOT_SIGNED_IN}"
        );
    }

    #[test_case(DEVICE_MAX_AGE - MINUTE, true ; "about_to_reach_its_max_age")]
    #[test_case(DEVICE_MAX_AGE, false ; "at_its_max_age")]
    fn device_in_use_signs_in_again_at_its_max_age(age: SignedDuration, admitted: bool) {
        let dir = TempDir::new().unwrap();
        let (devices, _) = signed_in(&dir);
        for uses in 1..=USES_BEFORE_MAX_AGE {
            devices
                .admit_settled(fingerprint(TOKEN), after(USED_AGAIN_AFTER * uses))
                .unwrap();
        }

        assert_eq!(
            devices
                .admit_settled(fingerprint(TOKEN), after(age))
                .is_some(),
            admitted
        );
    }

    #[test]
    fn only_the_first_use_in_a_step_writes() {
        let dir = TempDir::new().unwrap();
        let (devices, _) = signed_in(&dir);
        let signed_in_writes = writes(&devices);

        for used in [MINUTE, LAST_SEEN_STEP - MINUTE] {
            devices
                .admit_settled(fingerprint(TOKEN), after(used))
                .unwrap();
        }
        assert_eq!(writes(&devices), signed_in_writes);

        devices
            .admit_settled(fingerprint(TOKEN), after(LAST_SEEN_STEP))
            .unwrap();
        assert_eq!(writes(&devices), signed_in_writes + 1);
    }

    #[test]
    fn signed_out_device_fails_and_its_sockets_close() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let sockets = devices
            .closer(&Principal::Device(id.clone()), now())
            .unwrap();

        assert!(devices.sign_out(&id).unwrap());

        assert_eq!(
            devices.admit_settled(fingerprint(TOKEN), now()),
            None,
            "{STILL_SIGNED_IN}"
        );
        assert!(sockets.is_cancelled(), "{SOCKETS_LEFT_OPEN}");
        assert!(
            devices
                .closer(&Principal::Device(id.clone()), now())
                .is_none()
        );
        assert_eq!(
            load(&dir, now()).admit_settled(fingerprint(TOKEN), now()),
            None
        );
        assert!(!devices.sign_out(&id).unwrap());
    }

    #[test]
    fn sign_out_not_saved_still_signs_out_and_a_retry_saves_it() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();
        let sockets = devices
            .closer(&Principal::Device(id.clone()), now())
            .unwrap();
        fail_writes(&devices, true);

        assert!(devices.sign_out(&id).is_err(), "{SAVED_ANYWAY}");

        assert_eq!(devices.admit_settled(fingerprint(TOKEN), now()), None);
        assert!(sockets.is_cancelled(), "{SOCKETS_LEFT_OPEN}");
        assert_eq!(
            load(&dir, now()).admit_settled(fingerprint(TOKEN), now()),
            None
        );
        fail_writes(&devices, false);
        assert!(devices.sign_out(&id).unwrap());
        let restarted = load(&dir, now());
        assert_eq!(restarted.admit_settled(fingerprint(TOKEN), now()), None);
        assert!(
            restarted
                .admit_settled(fingerprint(OTHER_TOKEN), now())
                .is_some(),
            "{NOT_SIGNED_IN}"
        );
        assert!(!devices.sign_out(&id).unwrap());
    }

    #[test]
    fn sign_out_all_not_saved_still_signs_out_and_a_retry_saves_it() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let sockets = devices.closer(&Principal::Device(id), now()).unwrap();
        fail_writes(&devices, true);

        assert!(devices.sign_out_all().is_err(), "{SAVED_ANYWAY}");

        assert_eq!(devices.admit_settled(fingerprint(TOKEN), now()), None);
        assert!(sockets.is_cancelled(), "{SOCKETS_LEFT_OPEN}");
        assert_eq!(
            load(&dir, now()).admit_settled(fingerprint(TOKEN), now()),
            None
        );
        fail_writes(&devices, false);
        devices.sign_out_all().unwrap();
        assert_eq!(
            load(&dir, now()).admit_settled(fingerprint(TOKEN), now()),
            None
        );
    }

    #[test_case(SignOut::One ; "one")]
    #[test_case(SignOut::Every ; "every")]
    fn the_clock_moves_as_a_device_signs_in_and_out(sign_out: SignOut) {
        let dir = TempDir::new().unwrap();
        let devices = load(&dir, now());
        let clock = devices.changes();

        let id = devices
            .add(fingerprint(TOKEN), LABEL.to_owned(), now())
            .unwrap();
        let signed_in = *clock.borrow();
        match sign_out {
            SignOut::One => assert!(devices.sign_out(&id).unwrap()),
            SignOut::Every => devices.sign_out_all().unwrap(),
        }

        assert!(signed_in > 0, "{CLOCK_STILL}");
        assert!(*clock.borrow() > signed_in, "{CLOCK_STILL}");
    }

    /// With the file neither written nor removed, nothing on disk holds the
    /// sign-out, so a restart before the next saved write signs the device
    /// in again. That write still saves it.
    #[test_case(SignOut::One, false ; "one_and_the_list_removed")]
    #[test_case(SignOut::One, true ; "one_and_the_list_kept")]
    #[test_case(SignOut::Every, false ; "every_and_the_list_removed")]
    #[test_case(SignOut::Every, true ; "every_and_the_list_kept")]
    fn sign_out_not_saved_says_whether_it_outlives_a_restart(
        sign_out: SignOut,
        removal_fails: bool,
    ) {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        fail_writes(&devices, true);
        fail_removal(&devices, removal_fails);

        let unsaved = match sign_out {
            SignOut::One => devices.sign_out(&id).map(drop),
            SignOut::Every => devices.sign_out_all(),
        };

        let kept = matches!(unsaved, Err(UnsavedSignOut::ListKept { .. }));
        let removed = matches!(unsaved, Err(UnsavedSignOut::ListRemoved(_)));
        assert_eq!((kept, removed), (removal_fails, !removal_fails));
        assert_eq!(devices.admit_settled(fingerprint(TOKEN), now()), None);
        assert_eq!(
            load(&dir, now())
                .admit_settled(fingerprint(TOKEN), now())
                .is_some(),
            removal_fails
        );
        fail_writes(&devices, false);
        devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();
        let restarted = load(&dir, now());
        assert_eq!(
            restarted.admit_settled(fingerprint(TOKEN), now()),
            None,
            "{STILL_SIGNED_IN}"
        );
        assert!(
            restarted
                .admit_settled(fingerprint(OTHER_TOKEN), now())
                .is_some(),
            "{NOT_SIGNED_IN}"
        );
    }

    /// The list keeps a sign-out the file does not hold, and what a restart
    /// would do to it, so any browser's panel can say so and retry it, until
    /// a retry saves it.
    #[test_case(SignOut::One, false, NotSaved::FileRemoved ; "one_and_the_list_removed")]
    #[test_case(SignOut::One, true, NotSaved::FileKept ; "one_and_the_list_kept")]
    #[test_case(SignOut::Every, false, NotSaved::FileRemoved ; "every_and_the_list_removed")]
    #[test_case(SignOut::Every, true, NotSaved::FileKept ; "every_and_the_list_kept")]
    fn sign_out_not_saved_is_listed_until_a_retry_saves_it(
        sign_out: SignOut,
        removal_fails: bool,
        not_saved: NotSaved,
    ) {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        fail_writes(&devices, true);
        fail_removal(&devices, removal_fails);
        let unsaved = match sign_out {
            SignOut::One => devices.sign_out(&id).map(drop),
            SignOut::Every => devices.sign_out_all(),
        };
        assert!(unsaved.is_err(), "{SAVED_ANYWAY}");

        let listed: Vec<(DeviceId, Option<NotSaved>)> = devices
            .list(None, now())
            .into_iter()
            .map(|view| (view.id, view.unsaved_sign_out))
            .collect();
        fail_writes(&devices, false);
        let retried = devices.sign_out(&id).unwrap();

        assert_eq!(listed, [(id, Some(not_saved))]);
        assert!(retried, "{RETRY_IGNORED}");
        assert!(devices.list(None, now()).is_empty());
    }

    #[test]
    fn sign_in_not_saved_signs_nobody_in() {
        let dir = TempDir::new().unwrap();
        let (devices, _) = signed_in(&dir);
        fail_writes(&devices, true);

        assert!(
            devices
                .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
                .is_err(),
            "{SAVED_ANYWAY}"
        );

        assert_eq!(devices.admit_settled(fingerprint(OTHER_TOKEN), now()), None);
        assert!(devices.admit_settled(fingerprint(TOKEN), now()).is_some());
        assert_eq!(
            load(&dir, now()).admit_settled(fingerprint(OTHER_TOKEN), now()),
            None
        );
        fail_writes(&devices, false);
        devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();
        assert!(
            load(&dir, now())
                .admit_settled(fingerprint(OTHER_TOKEN), now())
                .is_some(),
            "{NOT_SIGNED_IN}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn device_signed_in_while_none_were_expires_on_time() {
        let dir = TempDir::new().unwrap();
        let devices = load(&dir, now());
        let clock = paused_clock(time::Instant::now());
        let expiring = tokio::spawn({
            let devices = Arc::clone(&devices);
            async move { devices.expire_when_due(clock).await }
        });
        time::sleep(std_duration(MINUTE)).await;
        let id = devices
            .add(fingerprint(TOKEN), LABEL.to_owned(), clock())
            .unwrap();
        let sockets = devices.closer(&Principal::Device(id), clock()).unwrap();

        time::sleep(std_duration(DEVICE_LIFETIME - MINUTE)).await;
        assert!(!sockets.is_cancelled());
        time::timeout(std_duration(MINUTE * 2), sockets.cancelled())
            .await
            .expect(NOT_EXPIRED);

        assert!(devices.list(None, clock()).is_empty());
        expiring.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn request_moves_when_the_sockets_close() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let clock = paused_clock(time::Instant::now());
        let sockets = devices.closer(&Principal::Device(id), clock()).unwrap();
        let expiring = tokio::spawn({
            let devices = Arc::clone(&devices);
            async move { devices.expire_when_due(clock).await }
        });

        time::sleep(std_duration(LAST_SEEN_STEP)).await;
        devices.admit_settled(fingerprint(TOKEN), clock()).unwrap();
        time::sleep(std_duration(DEVICE_LIFETIME - MINUTE)).await;
        assert!(!sockets.is_cancelled());
        time::timeout(std_duration(MINUTE * 2), sockets.cancelled())
            .await
            .expect(NOT_EXPIRED);

        expiring.abort();
    }

    /// The wall clock jumps past the expiry while the timer sleeps, as it
    /// does across a suspend, which stops the timer's monotonic sleep.
    #[tokio::test(start_paused = true)]
    async fn expiry_missed_while_suspended_is_caught_within_a_step() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let paused = paused_clock(time::Instant::now());
        let suspended = Arc::new(AtomicBool::new(false));
        let clock = {
            let suspended = Arc::clone(&suspended);
            move || {
                let slept = if suspended.load(Ordering::Relaxed) {
                    DEVICE_LIFETIME
                } else {
                    SignedDuration::ZERO
                };
                paused().checked_add(slept).unwrap()
            }
        };
        let sockets = devices.closer(&Principal::Device(id), now()).unwrap();
        let expiring = tokio::spawn({
            let devices = Arc::clone(&devices);
            async move { devices.expire_when_due(clock).await }
        });
        time::sleep(std_duration(MINUTE)).await;

        suspended.store(true, Ordering::Relaxed);

        time::timeout(std_duration(LAST_SEEN_STEP), sockets.cancelled())
            .await
            .expect(NOT_EXPIRED);
        expiring.abort();
    }

    #[test]
    fn expiry_kept_past_the_max_age_is_cut_back_on_load() {
        let dir = TempDir::new().unwrap();
        signed_in(&dir);
        let mut kept: DevicesFile = serde_json::from_slice(&fs::read(file(&dir)).unwrap()).unwrap();
        for record in &mut kept.devices {
            record.expires_at = Timestamp::MAX;
        }
        fs::write(file(&dir), serde_json::to_vec(&kept).unwrap()).unwrap();

        assert_eq!(
            load(&dir, now()).list(None, now())[0].expires_at,
            expires(now(), now())
        );
        let past_lifetime = after(DEVICE_LIFETIME);
        assert_eq!(
            load(&dir, past_lifetime).admit_settled(fingerprint(TOKEN), past_lifetime),
            None,
            "{NOT_EXPIRED}"
        );
    }

    #[test]
    fn sign_out_all_signs_out_every_device() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let other = devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();
        let closers: Vec<_> = [id, other]
            .into_iter()
            .map(|id| devices.closer(&Principal::Device(id), now()).unwrap())
            .collect();

        devices.sign_out_all().unwrap();

        for token in [TOKEN, OTHER_TOKEN] {
            assert_eq!(
                devices.admit_settled(fingerprint(token), now()),
                None,
                "{STILL_SIGNED_IN}"
            );
            assert_eq!(
                load(&dir, now()).admit_settled(fingerprint(token), now()),
                None
            );
        }
        assert!(
            closers.iter().all(CancellationToken::is_cancelled),
            "{SOCKETS_LEFT_OPEN}"
        );
        assert!(devices.closer(&Principal::Cli, now()).is_some());
    }

    #[test]
    fn a_hub_device_left_out_of_its_list_closes_and_opens_nothing_more() {
        const HUB: &str = "hub";
        const KEPT: &str = "kept";
        const SIGNED_OUT: &str = "signed-out";
        let dir = TempDir::new().unwrap();
        let devices = load(&dir, now());
        let acting = |id: &str| {
            Principal::Hub(HubCaller {
                hub: HUB.to_owned(),
                on_behalf_of: Some(Acting::Device { id: id.to_owned() }),
            })
        };
        let closers: Vec<_> = [KEPT, SIGNED_OUT]
            .iter()
            .map(|id| devices.closer(&acting(id), now()).unwrap())
            .collect();

        devices.hub_signed_in(HUB, HashSet::from([KEPT.to_owned()]));

        assert!(!closers[0].is_cancelled());
        assert!(closers[1].is_cancelled(), "{SOCKETS_LEFT_OPEN}");
        assert!(devices.closer(&acting(KEPT), now()).is_some());
        assert!(devices.closer(&acting(SIGNED_OUT), now()).is_none());
    }

    #[test]
    fn one_device_past_the_limit_signs_out_the_one_unused_longest() {
        let dir = TempDir::new().unwrap();
        let devices = load(&dir, now());
        let tokens: Vec<String> = (0..=MAX_DEVICES).map(|n| format!("{TOKEN} {n}")).collect();
        let mut oldest = None;
        for (minutes, token) in (0..).zip(&tokens) {
            let at = now().checked_add(MINUTE * minutes).unwrap();
            let id = devices
                .add(fingerprint(token), LABEL.to_owned(), at)
                .unwrap();
            oldest.get_or_insert(id);
        }
        let latest = now().checked_add(MINUTE * MAX_DEVICES as i32).unwrap();

        assert_eq!(devices.list(None, latest).len(), MAX_DEVICES);
        assert_eq!(devices.admit_settled(fingerprint(&tokens[0]), latest), None);
        assert!(
            devices
                .admit_settled(fingerprint(&tokens[MAX_DEVICES]), latest)
                .is_some()
        );
        assert!(
            devices
                .closer(&Principal::Device(oldest.unwrap()), latest)
                .is_none()
        );
    }

    #[test]
    fn list_marks_this_device() {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();

        let listed = devices.list(Some(&id), now());

        assert_eq!(listed.iter().filter(|device| device.current).count(), 1);
        assert!(
            listed
                .iter()
                .any(|device| device.current && device.id == id)
        );
    }

    #[test]
    fn unreadable_file_starts_over() {
        let dir = TempDir::new().unwrap();
        load(&dir, now());
        atomic_write_permissions(&file(&dir), CORRUPT.as_bytes(), DEVICES_MODE).unwrap();

        assert!(load(&dir, now()).list(None, now()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private_to_its_owner() {
        let dir = TempDir::new().unwrap();
        signed_in(&dir);

        let metadata = fs::symlink_metadata(file(&dir)).unwrap();

        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & MODE_BITS, DEVICES_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn linked_file_is_refused() {
        let dir = TempDir::new().unwrap();
        load(&dir, now());
        let elsewhere = dir.path().join(ELSEWHERE);
        atomic_write_permissions(&elsewhere, b"{}", DEVICES_MODE).unwrap();
        symlink(&elsewhere, file(&dir)).unwrap();

        let error = Devices::load(&directory(&dir), CancellationToken::new(), now())
            .err()
            .unwrap();

        assert!(
            matches!(error, ServeError::DevicesInTheWay { .. }),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_others_may_read_is_refused() {
        let dir = TempDir::new().unwrap();
        signed_in(&dir);
        let path = file(&dir);
        fs::set_permissions(&path, fs::Permissions::from_mode(READABLE_BY_OTHERS)).unwrap();

        let error = Devices::load(&directory(&dir), CancellationToken::new(), now())
            .err()
            .unwrap();

        assert!(
            matches!(error, ServeError::DevicesNotPrivate { mode, .. } if mode == READABLE_BY_OTHERS),
            "{error}"
        );
    }

    #[test_case(Some(FIREFOX_ANDROID), "Firefox on Android" ; "firefox_on_android")]
    #[test_case(Some(SAFARI_IPHONE), "Safari on iPhone" ; "safari_on_iphone")]
    #[test_case(Some(EDGE_WINDOWS), "Edge on Windows" ; "edge_on_windows")]
    #[test_case(Some(HEADLESS_LINUX), "Chrome on Linux" ; "headless_chrome_on_linux")]
    #[test_case(Some(CURL), FALLBACK_LABEL ; "unknown_agent")]
    #[test_case(Some(MARKUP), "Firefox" ; "nothing_the_page_sent_is_kept")]
    #[test_case(None, FALLBACK_LABEL ; "no_agent")]
    #[test_case(Some(APP_ANDROID), "Caudra app on Android" ; "app_on_android")]
    #[test_case(Some(APP_IPHONE), "Caudra app on iPhone" ; "app_on_iphone")]
    #[test_case(Some(APP_IPAD), "Caudra app on iPad" ; "app_on_ipad")]
    #[test_case(Some(APP_MARKUP_MODEL), "Caudra app on Android" ; "app_model_is_never_kept")]
    fn label_names_the_browser(agent: Option<&str>, label: &str) {
        let mut headers = HeaderMap::new();
        if let Some(agent) = agent {
            headers.insert(USER_AGENT, HeaderValue::from_str(agent).unwrap());
        }

        assert_eq!(device_label(&headers), label);
    }

    fn registration(endpoint: &str) -> Registration {
        Registration {
            endpoint: endpoint.to_owned(),
            p256dh: P256DH.to_owned(),
            auth: AUTH.to_owned(),
            kind: PushKind::Apns,
            browser: false,
            live: None,
            generation: 0,
        }
    }

    fn subscribed(devices: &Devices, at: Timestamp) -> Vec<DeviceId> {
        devices
            .push_registrations(at)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    #[test_case(SHARED_ENDPOINT, false ; "a_shared_endpoint_goes_to_the_newest_registration")]
    #[test_case(OTHER_ENDPOINT, true ; "another_endpoint_stays")]
    fn one_push_endpoint_belongs_to_one_device(second_endpoint: &str, first_kept: bool) {
        let dir = TempDir::new().unwrap();
        let (devices, first) = signed_in(&dir);
        let second = devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();

        assert!(
            devices
                .set_push(&first, Some(registration(SHARED_ENDPOINT)), now())
                .unwrap()
        );
        assert!(
            devices
                .set_push(&second, Some(registration(second_endpoint)), now())
                .unwrap()
        );

        let kept = subscribed(&devices, now());
        assert_eq!(kept.contains(&first), first_kept);
        assert!(kept.contains(&second));
        let reloaded = subscribed(&load(&dir, now()), now());
        assert_eq!(reloaded.len(), kept.len());
    }

    #[derive(Clone, Copy)]
    enum Resubscribe {
        Same,
        OtherKeys,
        AfterUnsubscribing,
    }

    #[test_case(Resubscribe::Same, true ; "the_same_subscription_again")]
    #[test_case(Resubscribe::OtherKeys, false ; "other_keys_at_the_same_endpoint")]
    #[test_case(Resubscribe::AfterUnsubscribing, false ; "after_unsubscribing")]
    fn a_push_subscription_keeps_its_generation_only_when_sent_again(
        resubscribe: Resubscribe,
        kept: bool,
    ) {
        let dir = TempDir::new().unwrap();
        let (devices, id) = signed_in(&dir);
        let set = |registration| assert!(devices.set_push(&id, registration, now()).unwrap());
        set(Some(registration(SHARED_ENDPOINT)));
        let first = devices.push_registration(&id, now()).unwrap();
        let mut again = registration(SHARED_ENDPOINT);
        match resubscribe {
            Resubscribe::Same => {}
            Resubscribe::OtherKeys => OTHER_P256DH.clone_into(&mut again.p256dh),
            Resubscribe::AfterUnsubscribing => set(None),
        }

        set(Some(again));

        let second = devices.push_registration(&id, now()).unwrap();
        assert_eq!(second.generation == first.generation, kept);
        assert_eq!(devices.has_push(&id, &first, now()), kept);
        assert_ne!(
            load(&dir, now())
                .push_registration(&id, now())
                .unwrap()
                .generation,
            0
        );
    }

    /// A file written before one endpoint went to one device keeps the
    /// endpoint with the device used last.
    #[test]
    fn a_shared_endpoint_in_an_older_file_stays_with_the_device_used_last() {
        let dir = TempDir::new().unwrap();
        let (devices, _) = signed_in(&dir);
        let second = devices
            .add(fingerprint(OTHER_TOKEN), LABEL.to_owned(), now())
            .unwrap();
        for device in devices.held().devices.values_mut() {
            device.record.push = Some(registration(SHARED_ENDPOINT));
            if device.record.id == second {
                device.record.last_seen = after(LAST_SEEN_STEP);
            }
        }
        devices.save_in_turn().unwrap();
        assert_eq!(subscribed(&devices, now()).len(), 2);

        let reloaded = subscribed(&load(&dir, now()), now());

        assert_eq!(reloaded, [second]);
    }
}
