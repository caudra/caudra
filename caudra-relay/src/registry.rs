//! The relay's SQLite registry: devices, retired names, certificates and quota events.

use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use caudra_connect::{
    PublicKey,
    api::{
        CertificateState, CertificateStatus, LABEL_CHANGES_PER_DAY, RenewalWindow, SuspensionReason,
    },
    label::LabelHash,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};

use crate::{certificates::Issued, issuer::TxtRecord, names::random_name, throttle::ClientKey};

mod abuse;
mod client_networks;

pub use abuse::{
    AbuseAction, AbuseEvent, AbuseSource, CappedDevice, FlaggedDevice, Hit, Reported, Suspension,
    parse_reason, reason_label, reason_named,
};
#[cfg(test)]
pub(crate) use abuse::{capped_detail, flagged_detail};
pub use client_networks::{CLIENT_NETWORK_REFRESH_SECS, NetworkAdmission, Pruned};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HOUR_SECS: u64 = 60 * 60;
pub(crate) const DAY_SECS: u64 = 24 * HOUR_SECS;
const WEEK_SECS: u64 = 7 * DAY_SECS;
const YEAR_SECS: u64 = 365 * DAY_SECS;
const NAME_ATTEMPTS: usize = 16;
const SCOPE_REGISTRATION: &str = "registration";
const SCOPE_ORDER: &str = "order";
const SCOPE_ISSUANCE: &str = "issuance";
/// The one key the relay-wide issuance budget counts under.
const ISSUANCE_KEY: &str = "relay";
const STATE_PENDING: &str = "pending";
const STATE_ISSUED: &str = "issued";
const STATE_FAILED: &str = "failed";
const STATE_REVOKED: &str = "revoked";
/// Before a location, the quota key that counts registrations from every client of that
/// location together.
const ALL_CLIENTS: &str = "*";
const REVOKED_DURING_ORDER: &str = "the device was revoked while its order ran";
/// Each entry upgrades the schema by one version, in order.
const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE devices (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        public_key TEXT NOT NULL UNIQUE,
        created INTEGER NOT NULL,
        last_seen INTEGER NOT NULL,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX devices_last_seen ON devices (last_seen);
    CREATE TABLE tombstones (
        name TEXT PRIMARY KEY,
        retired INTEGER NOT NULL
    );
    CREATE TABLE certificates (
        id INTEGER PRIMARY KEY,
        device TEXT NOT NULL,
        state TEXT NOT NULL,
        key_spki_sha256 TEXT NOT NULL,
        replaces TEXT,
        cert_id TEXT,
        chain TEXT,
        not_after INTEGER,
        renewal_start INTEGER,
        renewal_end INTEGER,
        error TEXT,
        created INTEGER NOT NULL
    );
    CREATE INDEX certificates_device ON certificates (device, id);
    CREATE INDEX certificates_key ON certificates (key_spki_sha256);
    CREATE TABLE quota_events (
        scope TEXT NOT NULL,
        key TEXT NOT NULL,
        at INTEGER NOT NULL
    );
    CREATE INDEX quota_events_key ON quota_events (scope, key, at);
    CREATE TABLE relay_certificates (
        host TEXT PRIMARY KEY,
        key_pkcs8 BLOB NOT NULL,
        chain TEXT NOT NULL,
        cert_id TEXT NOT NULL,
        not_after INTEGER NOT NULL,
        renewal_start INTEGER NOT NULL,
        renewal_end INTEGER NOT NULL
    );
",
    "
    CREATE TABLE challenge_records (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        created INTEGER NOT NULL
    );
",
    "
    CREATE TABLE challenge_intents (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        value TEXT NOT NULL,
        created INTEGER NOT NULL
    );
",
    "
    CREATE TABLE mirror (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        public_key TEXT NOT NULL,
        revoked INTEGER NOT NULL DEFAULT 0,
        updated INTEGER NOT NULL
    );
    INSERT INTO mirror (id, name, public_key, revoked, updated)
        SELECT id, name, public_key, revoked, last_seen FROM devices;
",
    "
    CREATE TABLE ca_revocations (
        cert_id TEXT PRIMARY KEY,
        device TEXT NOT NULL,
        chain TEXT NOT NULL,
        not_after INTEGER NOT NULL,
        queued INTEGER NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0,
        error TEXT
    );
    CREATE TABLE device_changes (
        version INTEGER PRIMARY KEY AUTOINCREMENT,
        device TEXT NOT NULL UNIQUE
    );
    INSERT INTO device_changes (device) SELECT id FROM devices ORDER BY created, id;
    ALTER TABLE mirror RENAME TO mirror_before;
    CREATE TABLE mirror (
        id TEXT PRIMARY KEY,
        name TEXT UNIQUE,
        public_key TEXT,
        revoked INTEGER NOT NULL DEFAULT 0,
        version INTEGER NOT NULL
    );
    INSERT INTO mirror (id, name, public_key, revoked, version)
        SELECT id, name, public_key, revoked, 0 FROM mirror_before;
    DROP TABLE mirror_before;
",
    "
    ALTER TABLE devices ADD COLUMN location TEXT NOT NULL DEFAULT '';
    ALTER TABLE device_changes ADD COLUMN location TEXT NOT NULL DEFAULT '';
    CREATE INDEX device_changes_location ON device_changes (location, version);
    CREATE TABLE device_locations (
        id TEXT PRIMARY KEY,
        location TEXT NOT NULL
    );
    INSERT INTO device_locations (id, location) SELECT id, '' FROM devices;
    INSERT OR IGNORE INTO device_locations (id, location) SELECT device, '' FROM device_changes;
    INSERT OR IGNORE INTO device_locations (id, location)
        SELECT DISTINCT device, '' FROM certificates;
    CREATE TABLE mirror_source (
        id INTEGER PRIMARY KEY CHECK (id = 0),
        device_zone TEXT NOT NULL
    );
",
    "
    ALTER TABLE devices ADD COLUMN network TEXT;
    ALTER TABLE devices ADD COLUMN suspended_reason TEXT;
    ALTER TABLE devices ADD COLUMN suspended_note TEXT;
    ALTER TABLE devices ADD COLUMN suspended_at INTEGER;
    ALTER TABLE devices ADD COLUMN capped_until INTEGER;
    ALTER TABLE devices ADD COLUMN web_risk_checked INTEGER;
    CREATE TABLE used_nonces (
        nonce TEXT PRIMARY KEY,
        expires INTEGER NOT NULL
    );
    CREATE TABLE banned_networks (
        network TEXT PRIMARY KEY,
        until INTEGER NOT NULL,
        reason TEXT NOT NULL
    );
    CREATE TABLE closed_registrations (
        location TEXT PRIMARY KEY,
        closed INTEGER NOT NULL
    );
    CREATE TABLE abuse_events (
        id INTEGER PRIMARY KEY,
        device_id TEXT NOT NULL,
        name TEXT NOT NULL,
        source TEXT NOT NULL,
        detail TEXT NOT NULL,
        reason TEXT NOT NULL,
        observed_at INTEGER NOT NULL,
        action TEXT NOT NULL,
        reference TEXT,
        resolved_at INTEGER
    );
    CREATE INDEX abuse_events_device ON abuse_events (device_id, source, observed_at);
    CREATE INDEX abuse_events_reference ON abuse_events (source, reference);
    CREATE INDEX abuse_events_action ON abuse_events (action, observed_at);
    CREATE TABLE abuse_state (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE client_networks (
        device_id TEXT NOT NULL,
        network_mac TEXT NOT NULL,
        last_seen INTEGER NOT NULL,
        PRIMARY KEY (device_id, network_mac)
    );
    CREATE INDEX client_networks_last_seen ON client_networks (last_seen);
",
    "
    CREATE TABLE client_network_flags (
        device_zone TEXT NOT NULL,
        device_id TEXT NOT NULL,
        networks INTEGER NOT NULL,
        flagged_at INTEGER NOT NULL,
        reported INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (device_zone, device_id)
    );
    UPDATE devices
        SET network = rtrim(substr(network, 1, length(network) - 5), '0123456789abcdef') || ':/48'
        WHERE network LIKE '%::/64';
    INSERT INTO banned_networks (network, until, reason)
        SELECT site, until, reason FROM (
            SELECT site, until, reason,
                row_number() OVER (PARTITION BY site ORDER BY until DESC, reason) AS longest_first
            FROM (
                SELECT rtrim(substr(network, 1, length(network) - 5), '0123456789abcdef') || ':/48'
                    AS site, until, reason
                FROM banned_networks WHERE network LIKE '%::/64'
            )
        ) WHERE longest_first = 1
        ON CONFLICT (network) DO UPDATE SET until = excluded.until, reason = excluded.reason
            WHERE excluded.until > banned_networks.until;
    DELETE FROM banned_networks WHERE network LIKE '%::/64';
",
    "
    ALTER TABLE devices ADD COLUMN label_hash TEXT;
    ALTER TABLE mirror ADD COLUMN label_hash TEXT;
    -- An older relay mirrored bindings without their hash, at versions the next full list
    -- would not replace, so it lists them all again.
    DELETE FROM mirror;
    -- Labels a device replaced, so a report of an address it served before still names it.
    CREATE TABLE device_labels (
        device_id TEXT NOT NULL,
        label_hash TEXT NOT NULL,
        replaced_at INTEGER NOT NULL
    );
    CREATE INDEX device_labels_by_device ON device_labels (device_id, replaced_at);
",
];

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("the device is bound in another location")]
    OtherLocation,
    #[error("registry database failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("registry task failed: {0}")]
    Task(#[from] JoinError),
    #[error("registry database has schema version {0}, newer than this relay knows")]
    Newer(i64),
    #[error("no randomness for a device name")]
    Random,
    #[error("found no unused device name in {NAME_ATTEMPTS} attempts")]
    Names,
    #[error("registry holds an invalid public key for device {0}")]
    Key(String),
    #[error("registry holds an invalid label hash for device {0}")]
    LabelHash(String),
    #[error("too many devices registered from this address today")]
    RegistrationQuota,
    #[error(
        "the device changed its label {LABEL_CHANGES_PER_DAY} times in the last 24 hours; try again later"
    )]
    LabelChangeLimit,
    #[error("the authority registered as many devices today as it allows")]
    RegistrationBudget,
    #[error("this network may not register devices")]
    Banned,
    #[error("this location takes no new devices for now; try again later")]
    RegistrationClosed,
    #[error("the work's nonce was used already")]
    NonceUsed,
    #[error("a new device key must carry proof of work; fetch a challenge and solve it")]
    WorkRequired,
    #[error("too many new certificate orders for this device this week")]
    OrderQuota,
    #[error("device was revoked")]
    Revoked,
    #[error("certificate key was already used")]
    KeyReused,
    #[error("a certificate order is already pending")]
    OrderPending,
    #[error("replaces does not name this device's current certificate")]
    NotCurrent,
    #[error("the current certificate is not due for renewal yet")]
    TooEarly,
    #[error("the certificate replaces names was revoked")]
    CertificateRevoked,
    #[error("the relay ordered as many new certificates this week as its CA allows")]
    IssuanceBudget,
}

type Result<T, E = RegistryError> = std::result::Result<T, E>;

/// Whom a registration names, as [`Registry::check_registration`] finds it.
#[derive(Debug)]
pub enum Registrant {
    /// A device of this location, which registers again without work.
    Known(DeviceRecord),
    /// A key bound to another location, which never registers here.
    Foreign,
    /// A key never registered, which needs work.
    New,
}

/// What mirroring a batch of changes did to the devices the relay admitted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MirrorChanges {
    /// Names of devices no longer admitted, whose tunnels close.
    pub lost: Vec<String>,
    /// Devices that kept their name under a new label hash.
    pub relabelled: Vec<(String, Option<LabelHash>)>,
}

/// A device as its authority binds it, and as the relay mirrors it for tunnels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub public_key: PublicKey,
    pub revoked: bool,
    /// The location whose relay serves the device, empty for a deployment without locations.
    pub location: String,
    /// Why an operator or the abuse checks suspended the revoked device.
    #[serde(default)]
    pub suspended: Option<SuspensionReason>,
    /// Until when the relay refuses client networks beyond the device's daily cap.
    #[serde(default)]
    pub capped_until: Option<u64>,
    /// The hash of the label the device answers at, none for a device registered before
    /// labels that has not set one yet.
    #[serde(default)]
    pub label_hash: Option<LabelHash>,
}

/// The key a registration names and the hash of the label it asks for.
#[derive(Debug, Clone)]
pub struct Applicant {
    pub public_key: PublicKey,
    pub label_hash: Option<LabelHash>,
}

#[cfg(test)]
impl From<PublicKey> for Applicant {
    fn from(public_key: PublicKey) -> Self {
        Self {
            public_key,
            label_hash: None,
        }
    }
}

/// A registration challenge's nonce, spent by the registration its work carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkNonce {
    pub nonce: String,
    pub expires: u64,
}

/// What a registration carries toward adding a new device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Work {
    /// No work: only a device the registry still holds registers again.
    Missing,
    /// Verified work, whose nonce only one registration spends.
    Spent(WorkNonce),
    /// A test that is not about work adds devices without it.
    #[cfg(test)]
    Exempt,
}

/// A name, key and label hash the authority binds to a device id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub name: String,
    pub public_key: PublicKey,
    /// Absent from an authority that predates labels, whose devices the relay then never
    /// reaches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_hash: Option<LabelHash>,
}

/// What the authority holds for a device id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Bound(Binding),
    Revoked,
    /// Never registered, or expired.
    Unknown,
}

/// The state of one device as of `version`, which grows with every change the authority makes
/// to any device, so a mirror applies a change only over an older one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceChange {
    pub version: u64,
    pub id: String,
    pub state: DeviceState,
}

/// The changes after a cursor in one location, and the cursor to ask from next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub changes: Vec<DeviceChange>,
    pub cursor: u64,
    /// The location the changes are of, empty for a deployment without locations and from an
    /// authority that names none.
    #[serde(default)]
    pub location: String,
}

/// A certificate marked revoked whose revocation the CA has not confirmed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRevocation {
    pub cert_id: String,
    pub device: String,
    pub chain_pem: String,
}

/// How many devices may register in any 24 hours.
#[derive(Debug, Clone, Copy)]
pub struct RegistrationLimits {
    /// From one IPv4 address or IPv6 /64, and four times as many from one IPv6 /48.
    pub per_ip: u32,
    /// From every client together, by the addresses the relay reported.
    pub total: u32,
}

/// How many orders without `replaces` fit in any 7 days.
#[derive(Debug, Clone, Copy)]
pub struct OrderLimits {
    pub per_device: u32,
    /// Across all devices.
    pub total: u32,
}

/// What a device's new certificate order asks for.
#[derive(Clone)]
pub struct OrderRequest {
    pub device: String,
    pub key_hash: String,
    pub replaces: Option<String>,
}

/// Why an order failed, and whether it counts against the order quotas.
pub struct FailedOrder {
    pub error: String,
    /// False when the order failed before the CA created it, which gives its quota back.
    pub reached_ca: bool,
}

/// A DNS-01 challenge record about to be created, kept until its provider id is recorded, so
/// one created by a run that stopped in between is found and removed at the next start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChallengeIntent {
    pub id: i64,
    pub name: String,
    pub value: String,
}

#[derive(Clone)]
pub struct RelayCertificate {
    pub key_pkcs8: Vec<u8>,
    pub issued: Issued,
}

/// Blocking SQLite work runs off the async workers, one statement batch at a time.
#[derive(Clone)]
pub struct Registry {
    connection: Arc<Mutex<Connection>>,
}

impl Registry {
    pub fn open(path: &Path) -> Result<Self> {
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        connection.execute_batch("PRAGMA synchronous = NORMAL")?;
        migrate(&mut connection)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    pub(crate) async fn call<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let connection = Arc::clone(&self.connection);
        spawn_blocking(move || work(&mut connection.lock().unwrap_or_else(PoisonError::into_inner)))
            .await?
    }

    /// Registers the applicant's key under a fresh name in `location`, or returns its existing
    /// device there, which takes the applicant's label hash when it names one, as
    /// [`Registry::set_label`] would. Only new devices
    /// count against `client`'s and the location's daily quotas, need a network that is not
    /// banned, a location open to registrations, and `work` spent. A key stays bound to the
    /// location it first registered in, even after its device expired.
    pub async fn register(
        &self,
        applicant: Applicant,
        location: String,
        client: ClientKey,
        limits: RegistrationLimits,
        work: Work,
        now: u64,
    ) -> Result<DeviceRecord> {
        let Applicant {
            public_key,
            label_hash,
        } = applicant;
        let since = sql_int(now.saturating_sub(DAY_SECS));
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let id = public_key.device_id();
            if bound_location(&transaction, &id)?.is_some_and(|bound| bound != location) {
                return Err(RegistryError::OtherLocation);
            }
            if let Some(mut device) = device(&transaction, &id)? {
                if device.revoked {
                    return Err(RegistryError::Revoked);
                }
                transaction.execute(
                    "UPDATE devices SET last_seen = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
                if let Some(label_hash) = label_hash
                    && device.label_hash.as_ref() != Some(&label_hash)
                {
                    replace_label_hash(&transaction, &device, &label_hash, now)?;
                    device.label_hash = Some(label_hash);
                }
                transaction.commit()?;
                return Ok(device);
            }
            check_new_registration(&transaction, &client, &location, limits, since, now)?;
            match work {
                Work::Missing => return Err(RegistryError::WorkRequired),
                Work::Spent(nonce) => {
                    let spent = transaction.execute(
                        "INSERT OR IGNORE INTO used_nonces (nonce, expires) VALUES (?1, ?2)",
                        params![nonce.nonce, sql_int(nonce.expires)],
                    )?;
                    if spent == 0 {
                        return Err(RegistryError::NonceUsed);
                    }
                }
                #[cfg(test)]
                Work::Exempt => {}
            }
            let name = fresh_name(&transaction)?;
            transaction.execute(
                "INSERT INTO devices
                 (id, name, public_key, created, last_seen, location, network, label_hash)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    name,
                    public_key.to_string(),
                    now,
                    location,
                    client.site(),
                    label_hash.as_ref().map(LabelHash::as_str)
                ],
            )?;
            transaction.execute(
                "INSERT OR IGNORE INTO device_locations (id, location) VALUES (?1, ?2)",
                params![id, location],
            )?;
            record_change(&transaction, &id)?;
            for (key, _) in client.limits(limits.per_ip) {
                record_quota(&transaction, SCOPE_REGISTRATION, key, now)?;
            }
            record_quota(
                &transaction,
                SCOPE_REGISTRATION,
                &location_budget_key(&location),
                now,
            )?;
            transaction.commit()?;
            Ok(DeviceRecord {
                id,
                name,
                public_key,
                revoked: false,
                location,
                suspended: None,
                capped_until: None,
                label_hash,
            })
        })
        .await
    }

    /// Sets the label hash of the device `id`, unless it is revoked or unknown, and returns
    /// whether it did. A changed hash reaches the relays with the next sync, and the one it
    /// replaces stays on record for a year. The hash the device holds already changes nothing.
    pub async fn set_label(&self, id: String, label_hash: LabelHash, now: u64) -> Result<bool> {
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let Some(device) = device(&transaction, &id)?.filter(|device| !device.revoked) else {
                return Ok(false);
            };
            if device.label_hash.as_ref() != Some(&label_hash) {
                replace_label_hash(&transaction, &device, &label_hash, now)?;
            }
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    /// The device `location` holds for `id`, or fails as [`Registry::register`] would for a new
    /// device, without registering: a new device needs a network that is not banned, a location
    /// open to registrations, and room in `client`'s and the location's daily quotas. A device
    /// of another location answers exactly as one that was never registered.
    pub async fn check_registration(
        &self,
        id: String,
        location: String,
        client: ClientKey,
        limits: RegistrationLimits,
        now: u64,
    ) -> Result<Registrant> {
        let since = sql_int(now.saturating_sub(DAY_SECS));
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            if let Some(device) = device(&transaction, &id)?
                && device.location == location
            {
                return Ok(Registrant::Known(device));
            }
            check_new_registration(
                &transaction,
                &client,
                &location,
                limits,
                since,
                sql_int(now),
            )?;
            Ok(match bound_location(&transaction, &id)? {
                Some(bound) if bound != location => Registrant::Foreign,
                _ => Registrant::New,
            })
        })
        .await
    }

    /// How many devices that are not revoked each location holds, by location.
    pub async fn live_devices_by_location(&self) -> Result<Vec<(String, u64)>> {
        self.call(|connection| {
            Ok(connection
                .prepare(
                    "SELECT location, COUNT(*) FROM devices WHERE revoked = 0
                     GROUP BY location ORDER BY location",
                )?
                .query_map([], |row| Ok((row.get(0)?, unix_int(row.get(1)?))))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// The label hashes the device `id` held before its current one, kept for a year.
    pub async fn former_label_hashes(&self, id: String) -> Result<Vec<LabelHash>> {
        self.call(move |connection| {
            connection
                .prepare("SELECT label_hash FROM device_labels WHERE device_id = ?1")?
                .query_map([&id], |row| row.get::<_, String>(0))?
                .map(|hash| {
                    LabelHash::parse(&hash?).map_err(|_| RegistryError::LabelHash(id.clone()))
                })
                .collect()
        })
        .await
    }

    pub async fn device(&self, id: String) -> Result<Option<DeviceRecord>> {
        self.call(move |connection| device(connection, &id)).await
    }

    /// The device whose id or name is `target`.
    pub async fn find(&self, target: String) -> Result<Option<DeviceRecord>> {
        self.call(move |connection| {
            let id = connection
                .query_row(
                    "SELECT id FROM devices WHERE id = ?1 OR name = ?1",
                    [&target],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            Ok(match id {
                Some(id) => device(connection, &id)?,
                None => None,
            })
        })
        .await
    }

    /// Marks the devices of `location` among `ids` seen at `now`.
    pub async fn touch(&self, ids: Vec<String>, location: String, now: u64) -> Result<()> {
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            for id in ids {
                transaction.execute(
                    "UPDATE devices SET last_seen = ?2 WHERE id = ?1 AND location = ?3",
                    params![id, now, location],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    /// Revokes the device and retires its name, fails its pending orders, and marks its
    /// unexpired certificates revoked and queues them for the CA. Returns how many it queued.
    pub async fn revoke(&self, id: String, now: u64) -> Result<usize> {
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let queued = revoke_device(&transaction, &id, now)?;
            transaction.commit()?;
            Ok(queued)
        })
        .await
    }

    /// Removes devices unseen since `cutoff`, retiring their names for good, and forgets quota
    /// events no window looks at any more, spent nonces and bans that expired, and abuse events
    /// and labels replaced more than a year ago. Suspended devices stay, so their keys keep
    /// hearing why. The labels a removed device replaced stay until that yearly prune too, on
    /// purpose: every former label keeps the retention of the abuse events it explains, and
    /// only a live device is ever named by a report. Returns the retired names.
    pub async fn expire(&self, cutoff: u64, now: u64) -> Result<Vec<String>> {
        let quota_cutoff = sql_int(now.saturating_sub(WEEK_SECS));
        let abuse_cutoff = sql_int(now.saturating_sub(YEAR_SECS));
        let (cutoff, now) = (sql_int(cutoff), sql_int(now));
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let expired: Vec<(String, String)> = transaction
                .prepare(
                    "SELECT id, name FROM devices
                     WHERE last_seen < ?1 AND suspended_reason IS NULL",
                )?
                .query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, _) in &expired {
                retire_name(&transaction, id, now)?;
                record_change(&transaction, id)?;
                transaction.execute(
                    "UPDATE certificates SET chain = NULL WHERE device = ?1",
                    [id],
                )?;
                transaction.execute("DELETE FROM devices WHERE id = ?1", [id])?;
            }
            transaction.execute("DELETE FROM quota_events WHERE at < ?1", [quota_cutoff])?;
            transaction.execute("DELETE FROM used_nonces WHERE expires <= ?1", [now])?;
            transaction.execute("DELETE FROM banned_networks WHERE until <= ?1", [now])?;
            transaction.execute(
                "DELETE FROM abuse_events WHERE observed_at < ?1",
                [abuse_cutoff],
            )?;
            transaction.execute(
                "DELETE FROM device_labels WHERE replaced_at < ?1",
                [abuse_cutoff],
            )?;
            transaction.commit()?;
            Ok(expired.into_iter().map(|(_, name)| name).collect())
        })
        .await
    }

    /// Records a pending order after checking that the key is new, that `replaces` names the
    /// current certificate and that it is due, and that an order without `replaces` fits the
    /// device's and the relay's weekly quotas. Every order without `replaces` counts, issued or
    /// not, because the CA counts orders too.
    pub async fn begin_order(
        &self,
        order: OrderRequest,
        limits: OrderLimits,
        now: u64,
    ) -> Result<i64> {
        let since = sql_int(now.saturating_sub(WEEK_SECS));
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let bound: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM devices WHERE id = ?1 AND revoked = 0)",
                [&order.device],
                |row| row.get(0),
            )?;
            if !bound {
                return Err(RegistryError::Revoked);
            }
            let pending: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM certificates WHERE device = ?1 AND state = ?2)",
                params![order.device, STATE_PENDING],
                |row| row.get(0),
            )?;
            if pending {
                return Err(RegistryError::OrderPending);
            }
            let reused: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM certificates
                 WHERE key_spki_sha256 = ?1 AND state != ?2)",
                params![order.key_hash, STATE_FAILED],
                |row| row.get(0),
            )?;
            if reused {
                return Err(RegistryError::KeyReused);
            }
            match &order.replaces {
                Some(replaces) => {
                    let revoked: bool = transaction.query_row(
                        "SELECT EXISTS (SELECT 1 FROM certificates
                         WHERE device = ?1 AND cert_id = ?2 AND state = ?3)",
                        params![order.device, replaces, STATE_REVOKED],
                        |row| row.get(0),
                    )?;
                    if revoked {
                        return Err(RegistryError::CertificateRevoked);
                    }
                    let Some((current, renewal_start)) =
                        current_certificate(&transaction, &order.device)?
                    else {
                        return Err(RegistryError::NotCurrent);
                    };
                    if current != *replaces {
                        return Err(RegistryError::NotCurrent);
                    }
                    if now < renewal_start {
                        return Err(RegistryError::TooEarly);
                    }
                }
                None => {
                    if quota_used(&transaction, SCOPE_ORDER, &order.device, since)?
                        >= limits.per_device
                    {
                        return Err(RegistryError::OrderQuota);
                    }
                    if quota_used(&transaction, SCOPE_ISSUANCE, ISSUANCE_KEY, since)?
                        >= limits.total
                    {
                        return Err(RegistryError::IssuanceBudget);
                    }
                    record_quota(&transaction, SCOPE_ORDER, &order.device, now)?;
                    record_quota(&transaction, SCOPE_ISSUANCE, ISSUANCE_KEY, now)?;
                }
            }
            transaction.execute(
                "INSERT INTO certificates (device, state, key_spki_sha256, replaces, created)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    order.device,
                    STATE_PENDING,
                    order.key_hash,
                    order.replaces,
                    now
                ],
            )?;
            let row = transaction.last_insert_rowid();
            transaction.commit()?;
            Ok(row)
        })
        .await
    }

    /// Records how the order in `row` ended. A new order that failed before reaching the CA
    /// gives back what it took of the device's and the relay's weekly quotas. A certificate
    /// issued for a device revoked meanwhile is recorded revoked and queued for the CA, and
    /// then this returns true.
    pub async fn finish_order(
        &self,
        row: i64,
        outcome: Result<Issued, FailedOrder>,
        now: u64,
    ) -> Result<bool> {
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let mut queued = false;
            match outcome {
                Ok(issued) => {
                    let (device, still_wanted): (String, bool) = transaction.query_row(
                        "SELECT certificates.device,
                         certificates.state = ?2 AND COALESCE(devices.revoked = 0, 0)
                         FROM certificates LEFT JOIN devices ON devices.id = certificates.device
                         WHERE certificates.id = ?1",
                        params![row, STATE_PENDING],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let not_after = sql_int(issued.not_after);
                    transaction.execute(
                        "UPDATE certificates SET state = ?2, cert_id = ?3, chain = ?4,
                         not_after = ?5, renewal_start = ?6, renewal_end = ?7 WHERE id = ?1",
                        params![
                            row,
                            if still_wanted {
                                STATE_ISSUED
                            } else {
                                STATE_REVOKED
                            },
                            issued.cert_id,
                            issued.chain_pem,
                            not_after,
                            sql_int(issued.renewal.start),
                            sql_int(issued.renewal.end)
                        ],
                    )?;
                    if !still_wanted {
                        queue_revocation(
                            &transaction,
                            &issued.cert_id,
                            &device,
                            &issued.chain_pem,
                            not_after,
                            now,
                        )?;
                        queued = true;
                    }
                }
                Err(failed) => {
                    if !failed.reached_ca {
                        refund_order(&transaction, row)?;
                    }
                    transaction.execute(
                        "UPDATE certificates SET state = ?2, error = ?3 WHERE id = ?1",
                        params![row, STATE_FAILED, failed.error],
                    )?;
                }
            }
            transaction.commit()?;
            Ok(queued)
        })
        .await
    }

    /// Stores the renewal window the CA suggests now for the device's issued `cert_id`.
    pub async fn update_renewal(
        &self,
        device: String,
        cert_id: String,
        window: RenewalWindow,
    ) -> Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE certificates SET renewal_start = ?3, renewal_end = ?4
                 WHERE device = ?1 AND cert_id = ?2 AND state = ?5",
                params![
                    device,
                    cert_id,
                    sql_int(window.start),
                    sql_int(window.end),
                    STATE_ISSUED
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Marks orders a previous run left pending as failed, so their devices can order again.
    pub async fn fail_pending_orders(&self, reason: &'static str) -> Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE certificates SET state = ?1, error = ?2 WHERE state = ?3",
                params![STATE_FAILED, reason, STATE_PENDING],
            )?;
            Ok(())
        })
        .await
    }

    /// The device's latest order.
    pub async fn certificate(&self, device: String) -> Result<Option<CertificateStatus>> {
        self.call(move |connection| {
            Ok(connection
                .query_row(
                    "SELECT state, chain, cert_id, renewal_start, renewal_end, error
                     FROM certificates WHERE device = ?1 ORDER BY id DESC LIMIT 1",
                    [device],
                    |row| {
                        let state: String = row.get(0)?;
                        let renewal = match (row.get(3)?, row.get(4)?) {
                            (Some(start), Some(end)) => Some(RenewalWindow {
                                start: unix_int(start),
                                end: unix_int(end),
                            }),
                            _ => None,
                        };
                        Ok(CertificateStatus {
                            state: match state.as_str() {
                                STATE_ISSUED => CertificateState::Issued,
                                STATE_PENDING => CertificateState::Pending,
                                STATE_REVOKED => CertificateState::Revoked,
                                _ => CertificateState::Failed,
                            },
                            chain_pem: row.get(1)?,
                            cert_id: row.get(2)?,
                            renewal,
                            error: row.get(5)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    /// Marks the device's newest unexpired issued certificate revoked, so its status tells the
    /// device to order a fresh one, and queues it for the CA. False when it holds none.
    pub async fn revoke_certificate(&self, device: String, now: u64) -> Result<bool> {
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let queued = revoke_issued(&transaction, &device, true, now)?;
            transaction.commit()?;
            Ok(queued > 0)
        })
        .await
    }

    /// The certificates waiting for the CA to confirm their revocation, every device's or only
    /// `device`'s, oldest first. Forgets those that expired meanwhile, which need none.
    pub async fn queued_revocations(
        &self,
        device: Option<String>,
        now: u64,
    ) -> Result<Vec<QueuedRevocation>> {
        let now = sql_int(now);
        self.call(move |connection| {
            connection.execute("DELETE FROM ca_revocations WHERE not_after <= ?1", [now])?;
            Ok(connection
                .prepare(
                    "SELECT cert_id, device, chain FROM ca_revocations
                     WHERE ?1 IS NULL OR device = ?1 ORDER BY queued, cert_id",
                )?
                .query_map([device], |row| {
                    Ok(QueuedRevocation {
                        cert_id: row.get(0)?,
                        device: row.get(1)?,
                        chain_pem: row.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Forgets a queued revocation the CA confirmed.
    pub async fn revocation_confirmed(&self, cert_id: String) -> Result<()> {
        self.call(move |connection| {
            connection.execute("DELETE FROM ca_revocations WHERE cert_id = ?1", [cert_id])?;
            Ok(())
        })
        .await
    }

    /// Keeps a queued revocation the CA did not confirm, with why, for the next attempt.
    pub async fn revocation_failed(&self, cert_id: String, error: String) -> Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE ca_revocations SET attempts = attempts + 1, error = ?2 WHERE cert_id = ?1",
                params![cert_id, error],
            )?;
            Ok(())
        })
        .await
    }

    /// Every device of `location` changed after version `since`, as of one moment. Since 0,
    /// that is every device the authority ever bound there. The cursor is the version of the
    /// location's latest change, so it says nothing of other locations.
    pub async fn changes(&self, since: u64, location: String) -> Result<Changes> {
        let since = sql_int(since);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let cursor: i64 = transaction.query_row(
                "SELECT COALESCE(MAX(version), 0) FROM device_changes WHERE location = ?1",
                [&location],
                |row| row.get(0),
            )?;
            let changes = transaction
                .prepare(
                    "SELECT device_changes.version, device_changes.device, devices.name,
                     devices.public_key, devices.revoked, devices.label_hash
                     FROM device_changes LEFT JOIN devices ON devices.id = device_changes.device
                     WHERE device_changes.version > ?1 AND device_changes.location = ?2
                     ORDER BY device_changes.version",
                )?
                .query_map(params![since, location], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<bool>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                })?
                .map(|row| {
                    let (version, id, name, public_key, revoked, label_hash) = row?;
                    Ok(DeviceChange {
                        version: unix_int(version),
                        state: device_state(
                            &id,
                            name,
                            public_key,
                            revoked.unwrap_or_default(),
                            label_hash,
                        )?,
                        id,
                    })
                })
                .collect::<Result<_>>()?;
            Ok(Changes {
                changes,
                cursor: unix_int(cursor),
                location,
            })
        })
        .await
    }

    /// Records that the mirror holds the devices of `device_zone`, first forgetting every
    /// mirrored device when it held another zone's or does not say whose. Returns whether it
    /// forgot any.
    pub async fn claim_mirror(&self, device_zone: String) -> Result<bool> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let held: Option<String> = transaction
                .query_row("SELECT device_zone FROM mirror_source", [], |row| {
                    row.get(0)
                })
                .optional()?;
            let forgotten = match held {
                Some(held) if held == device_zone => 0,
                _ => transaction.execute("DELETE FROM mirror", [])?,
            };
            transaction.execute(
                "INSERT OR REPLACE INTO mirror_source (id, device_zone) VALUES (0, ?1)",
                [&device_zone],
            )?;
            transaction.commit()?;
            Ok(forgotten > 0)
        })
        .await
    }

    /// Forgets every mirrored device, so the next sync lists them all again.
    pub async fn clear_mirror(&self) -> Result<()> {
        self.call(|connection| {
            connection.execute("DELETE FROM mirror", [])?;
            Ok(())
        })
        .await
    }

    /// The relay's mirror of the device, which admits its tunnel.
    pub async fn mirrored(&self, id: String) -> Result<DeviceState> {
        self.call(move |connection| {
            let row = connection
                .query_row(
                    "SELECT name, public_key, revoked, label_hash FROM mirror WHERE id = ?1",
                    [&id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            match row {
                Some((name, public_key, revoked, label_hash)) => {
                    device_state(&id, name, public_key, revoked, label_hash)
                }
                None => Ok(DeviceState::Unknown),
            }
        })
        .await
    }

    /// Mirrors each change over an older version of its device, keeping a row for a device the
    /// authority no longer knows so no older answer brings it back. With `full`, the cursor of
    /// the authority's whole list, it also drops rows the list lacks that are not newer. Returns
    /// the devices that were admitted before and no longer are, whose tunnels close, and those
    /// that kept their name under a new label hash, whose tunnels take it in place.
    pub async fn apply_changes(
        &self,
        changes: Vec<DeviceChange>,
        full: Option<u64>,
    ) -> Result<MirrorChanges> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let mut lost = Vec::new();
            let mut relabelled = Vec::new();
            for change in &changes {
                let before: Option<(Option<String>, bool, i64, Option<String>)> = transaction
                    .query_row(
                        "SELECT name, revoked, version, label_hash FROM mirror WHERE id = ?1",
                        [&change.id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()?;
                let version = sql_int(change.version);
                if before
                    .as_ref()
                    .is_some_and(|(_, _, mirrored, _)| *mirrored >= version)
                {
                    continue;
                }
                let (name, public_key, revoked, label_hash) = match &change.state {
                    DeviceState::Bound(binding) => (
                        Some(binding.name.as_str()),
                        Some(binding.public_key.to_string()),
                        false,
                        binding.label_hash.as_ref(),
                    ),
                    DeviceState::Revoked => (None, None, true, None),
                    DeviceState::Unknown => (None, None, false, None),
                };
                let admitted = before.and_then(|(name, revoked, _, admitted_hash)| {
                    name.filter(|_| !revoked).map(|name| (name, admitted_hash))
                });
                if let Some(name) = name {
                    let taken: Option<(String, bool)> = transaction
                        .query_row(
                            "DELETE FROM mirror WHERE name = ?1 AND id != ?2 RETURNING name, revoked",
                            params![name, change.id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    if let Some((taken, false)) = taken {
                        lost.push(taken);
                    }
                }
                transaction.execute(
                    "INSERT INTO mirror (id, name, public_key, revoked, version, label_hash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (id) DO UPDATE SET name = excluded.name,
                     public_key = excluded.public_key, revoked = excluded.revoked,
                     version = excluded.version, label_hash = excluded.label_hash",
                    params![
                        change.id,
                        name,
                        public_key,
                        revoked,
                        version,
                        label_hash.map(LabelHash::as_str)
                    ],
                )?;
                if let Some((admitted, admitted_hash)) = admitted {
                    if name != Some(admitted.as_str()) {
                        lost.push(admitted);
                    } else if admitted_hash.as_deref() != label_hash.map(LabelHash::as_str) {
                        relabelled.push((admitted, label_hash.cloned()));
                    }
                }
            }
            if let Some(cursor) = full {
                let listed: HashSet<&str> = changes.iter().map(|change| change.id.as_str()).collect();
                let older: Vec<(String, Option<String>, bool)> = transaction
                    .prepare("SELECT id, name, revoked FROM mirror WHERE version <= ?1")?
                    .query_map([sql_int(cursor)], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let unlisted = older
                    .into_iter()
                    .filter(|(id, _, _)| !listed.contains(id.as_str()));
                for (id, name, revoked) in unlisted {
                    transaction.execute("DELETE FROM mirror WHERE id = ?1", [id])?;
                    if let Some(name) = name.filter(|_| !revoked) {
                        lost.push(name);
                    }
                }
            }
            transaction.commit()?;
            Ok(MirrorChanges { lost, relabelled })
        })
        .await
    }

    /// Remembers a DNS-01 challenge record before it is created.
    pub async fn add_challenge_intent(&self, name: String, value: String, now: u64) -> Result<i64> {
        let now = sql_int(now);
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO challenge_intents (name, value, created) VALUES (?1, ?2, ?3)",
                params![name, value, now],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    /// Replaces the intent `intent` with the record the provider created for it, so one an
    /// interrupted order leaves behind is removed at the next start.
    pub async fn record_challenge(&self, intent: i64, record: TxtRecord, now: u64) -> Result<()> {
        let now = sql_int(now);
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT OR REPLACE INTO challenge_records (id, name, created) VALUES (?1, ?2, ?3)",
                params![record.id, record.name, now],
            )?;
            transaction.execute("DELETE FROM challenge_intents WHERE id = ?1", [intent])?;
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn remove_challenge_intent(&self, intent: i64) -> Result<()> {
        self.call(move |connection| {
            connection.execute("DELETE FROM challenge_intents WHERE id = ?1", [intent])?;
            Ok(())
        })
        .await
    }

    pub async fn challenge_intents(&self) -> Result<Vec<ChallengeIntent>> {
        self.call(|connection| {
            Ok(connection
                .prepare("SELECT id, name, value FROM challenge_intents ORDER BY id")?
                .query_map([], |row| {
                    Ok(ChallengeIntent {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        value: row.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn remove_challenge_record(&self, id: String) -> Result<()> {
        self.call(move |connection| {
            connection.execute("DELETE FROM challenge_records WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
    }

    pub async fn challenge_records(&self) -> Result<Vec<TxtRecord>> {
        self.call(|connection| {
            Ok(connection
                .prepare("SELECT id, name FROM challenge_records ORDER BY created")?
                .query_map([], |row| {
                    Ok(TxtRecord {
                        id: row.get(0)?,
                        name: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn relay_certificate(&self, host: String) -> Result<Option<RelayCertificate>> {
        self.call(move |connection| {
            Ok(connection
                .query_row(
                    "SELECT key_pkcs8, chain, cert_id, not_after, renewal_start, renewal_end
                     FROM relay_certificates WHERE host = ?1",
                    [host],
                    |row| {
                        Ok(RelayCertificate {
                            key_pkcs8: row.get(0)?,
                            issued: Issued {
                                chain_pem: row.get(1)?,
                                cert_id: row.get(2)?,
                                not_after: unix_int(row.get(3)?),
                                renewal: RenewalWindow {
                                    start: unix_int(row.get(4)?),
                                    end: unix_int(row.get(5)?),
                                },
                            },
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    pub async fn store_relay_certificate(
        &self,
        host: String,
        certificate: RelayCertificate,
    ) -> Result<()> {
        self.call(move |connection| {
            let issued = certificate.issued;
            connection.execute(
                "INSERT OR REPLACE INTO relay_certificates
                 (host, key_pkcs8, chain, cert_id, not_after, renewal_start, renewal_end)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    host,
                    certificate.key_pkcs8,
                    issued.chain_pem,
                    issued.cert_id,
                    sql_int(issued.not_after),
                    sql_int(issued.renewal.start),
                    sql_int(issued.renewal.end)
                ],
            )?;
            Ok(())
        })
        .await
    }
}

/// SQLite stores signed integers. Unix seconds and change versions fit until long after anyone
/// reads this.
pub(crate) fn sql_int(unsigned: u64) -> i64 {
    i64::try_from(unsigned).unwrap_or(i64::MAX)
}

pub(crate) fn unix_int(sql: i64) -> u64 {
    u64::try_from(sql).unwrap_or_default()
}

fn migrate(connection: &mut Connection) -> Result<()> {
    migrate_to(connection, MIGRATIONS.len())
}

/// Upgrades the schema to version `target`, refusing a database newer than this relay knows.
fn migrate_to(connection: &mut Connection, target: usize) -> Result<()> {
    connection
        .execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")?;
    let version: i64 = connection.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_version",
        [],
        |row| row.get(0),
    )?;
    let applied = usize::try_from(version).map_err(|_| RegistryError::Newer(version))?;
    if applied > MIGRATIONS.len() {
        return Err(RegistryError::Newer(version));
    }
    for (version, migration) in (1_i64..).zip(&MIGRATIONS[..target]).skip(applied) {
        let transaction = connection.transaction()?;
        transaction.execute_batch(migration)?;
        transaction.execute(
            "INSERT INTO schema_version (version) VALUES (?1)",
            [version],
        )?;
        transaction.commit()?;
    }
    Ok(())
}

fn device(connection: &Connection, id: &str) -> Result<Option<DeviceRecord>> {
    let row = connection
        .query_row(
            "SELECT name, public_key, revoked, location, suspended_reason, capped_until,
             label_hash
             FROM devices WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(name, public_key, revoked, location, suspended, capped_until, label_hash)| {
            let public_key =
                PublicKey::parse(&public_key).map_err(|_| RegistryError::Key(id.to_owned()))?;
            Ok(DeviceRecord {
                id: id.to_owned(),
                name,
                public_key,
                revoked,
                location,
                suspended: suspended.map(|reason| parse_reason(&reason)),
                capped_until: capped_until.map(unix_int),
                label_hash: parse_label_hash(id, label_hash)?,
            })
        },
    )
    .transpose()
}

fn parse_label_hash(id: &str, label_hash: Option<String>) -> Result<Option<LabelHash>> {
    label_hash
        .map(|hash| LabelHash::parse(&hash).map_err(|_| RegistryError::LabelHash(id.to_owned())))
        .transpose()
}

/// Gives `device` the label hash `label_hash` and keeps the one it replaces, unless the device
/// replaced [`LABEL_CHANGES_PER_DAY`] labels in the 24 hours before `now`. Setting the first
/// label replaces none and is always allowed.
fn replace_label_hash(
    transaction: &Transaction<'_>,
    device: &DeviceRecord,
    label_hash: &LabelHash,
    now: i64,
) -> Result<()> {
    if let Some(former) = &device.label_hash {
        let changes: u32 = transaction.query_row(
            "SELECT COUNT(*) FROM device_labels WHERE device_id = ?1 AND replaced_at > ?2",
            params![device.id, now.saturating_sub(sql_int(DAY_SECS))],
            |row| row.get(0),
        )?;
        if changes >= LABEL_CHANGES_PER_DAY {
            return Err(RegistryError::LabelChangeLimit);
        }
        transaction.execute(
            "INSERT INTO device_labels (device_id, label_hash, replaced_at) VALUES (?1, ?2, ?3)",
            params![device.id, former.as_str(), now],
        )?;
    }
    transaction.execute(
        "UPDATE devices SET label_hash = ?2 WHERE id = ?1",
        params![device.id, label_hash.as_str()],
    )?;
    record_change(transaction, &device.id)
}

fn device_state(
    id: &str,
    name: Option<String>,
    public_key: Option<String>,
    revoked: bool,
    label_hash: Option<String>,
) -> Result<DeviceState> {
    Ok(match (name, public_key) {
        _ if revoked => DeviceState::Revoked,
        (Some(name), Some(public_key)) => DeviceState::Bound(Binding {
            name,
            public_key: PublicKey::parse(&public_key)
                .map_err(|_| RegistryError::Key(id.to_owned()))?,
            label_hash: parse_label_hash(id, label_hash)?,
        }),
        _ => DeviceState::Unknown,
    })
}

fn fresh_name(transaction: &Transaction<'_>) -> Result<String> {
    for _ in 0..NAME_ATTEMPTS {
        let name = random_name().map_err(|_| RegistryError::Random)?;
        let taken: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM devices WHERE name = ?1)
                 OR EXISTS (SELECT 1 FROM tombstones WHERE name = ?1)",
            [&name],
            |row| row.get(0),
        )?;
        if !taken {
            return Ok(name);
        }
    }
    Err(RegistryError::Names)
}

fn retire_name(transaction: &Transaction<'_>, id: &str, now: i64) -> Result<()> {
    transaction.execute(
        "INSERT OR IGNORE INTO tombstones (name, retired) SELECT name, ?2 FROM devices WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

/// The ARI id of the device's newest issued certificate and when its renewal window starts.
fn current_certificate(
    transaction: &Transaction<'_>,
    device: &str,
) -> Result<Option<(String, i64)>> {
    Ok(transaction
        .query_row(
            "SELECT cert_id, renewal_start FROM certificates WHERE device = ?1 AND state = ?2
             ORDER BY id DESC LIMIT 1",
            params![device, STATE_ISSUED],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// The location `id` first registered in, which it stays bound to.
fn bound_location(transaction: &Transaction<'_>, id: &str) -> Result<Option<String>> {
    Ok(transaction
        .query_row(
            "SELECT location FROM device_locations WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Refuses a banned client network and a location closed to registrations, then checks the
/// quota of the client's IPv4 address or IPv6 /64 and, for IPv6, of its /48, then the
/// location's.
fn check_new_registration(
    transaction: &Transaction<'_>,
    client: &ClientKey,
    location: &str,
    limits: RegistrationLimits,
    since: i64,
    now: i64,
) -> Result<()> {
    let banned: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM banned_networks WHERE network = ?1 AND until > ?2)",
        params![client.site(), now],
        |row| row.get(0),
    )?;
    if banned {
        return Err(RegistryError::Banned);
    }
    let closed: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM closed_registrations WHERE location = ?1)",
        [location],
        |row| row.get(0),
    )?;
    if closed {
        return Err(RegistryError::RegistrationClosed);
    }
    for (key, limit) in client.limits(limits.per_ip) {
        if quota_used(transaction, SCOPE_REGISTRATION, key, since)? >= limit {
            return Err(RegistryError::RegistrationQuota);
        }
    }
    let budget_key = location_budget_key(location);
    if quota_used(transaction, SCOPE_REGISTRATION, &budget_key, since)? >= limits.total {
        return Err(RegistryError::RegistrationBudget);
    }
    Ok(())
}

/// The quota key of every registration in `location`, which no client address matches.
fn location_budget_key(location: &str) -> String {
    format!("{ALL_CLIENTS}{location}")
}

/// Gives the device the next change version, which the mirror of the relay of the location
/// its key is bound to asks for.
fn record_change(transaction: &Transaction<'_>, id: &str) -> Result<()> {
    transaction.execute(
        "INSERT OR REPLACE INTO device_changes (device, location)
         VALUES (?1, COALESCE((SELECT location FROM device_locations WHERE id = ?1), ''))",
        [id],
    )?;
    Ok(())
}

/// Revokes the device and retires its name, fails its pending orders, and marks its unexpired
/// certificates revoked and queues them for the CA. Returns how many it queued.
fn revoke_device(transaction: &Transaction<'_>, id: &str, now: i64) -> Result<usize> {
    transaction.execute("UPDATE devices SET revoked = 1 WHERE id = ?1", [id])?;
    retire_name(transaction, id, now)?;
    record_change(transaction, id)?;
    transaction.execute(
        "UPDATE certificates SET state = ?2, error = ?3 WHERE device = ?1 AND state = ?4",
        params![id, STATE_FAILED, REVOKED_DURING_ORDER, STATE_PENDING],
    )?;
    revoke_issued(transaction, id, false, now)
}

/// Marks the device's unexpired issued certificates revoked, all of them or only the newest,
/// and queues them for revocation with the CA. Returns how many it queued.
fn revoke_issued(
    transaction: &Transaction<'_>,
    device: &str,
    newest_only: bool,
    now: i64,
) -> Result<usize> {
    let issued: Vec<(i64, String, String, i64)> = transaction
        .prepare(
            "SELECT id, cert_id, chain, not_after FROM certificates
             WHERE device = ?1 AND state = ?2 AND not_after > ?3
             AND cert_id IS NOT NULL AND chain IS NOT NULL
             ORDER BY id DESC",
        )?
        .query_map(params![device, STATE_ISSUED, now], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .take(if newest_only { 1 } else { usize::MAX })
        .collect::<rusqlite::Result<_>>()?;
    for (row, cert_id, chain, not_after) in &issued {
        transaction.execute(
            "UPDATE certificates SET state = ?2 WHERE id = ?1",
            params![row, STATE_REVOKED],
        )?;
        queue_revocation(transaction, cert_id, device, chain, *not_after, now)?;
    }
    Ok(issued.len())
}

fn queue_revocation(
    transaction: &Transaction<'_>,
    cert_id: &str,
    device: &str,
    chain: &str,
    not_after: i64,
    now: i64,
) -> Result<()> {
    transaction.execute(
        "INSERT OR IGNORE INTO ca_revocations (cert_id, device, chain, not_after, queued)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![cert_id, device, chain, not_after, now],
    )?;
    Ok(())
}

/// Gives back the quota events a new order in `row` recorded when it began.
fn refund_order(transaction: &Transaction<'_>, row: i64) -> Result<()> {
    let (device, created, renewal): (String, i64, bool) = transaction.query_row(
        "SELECT device, created, replaces IS NOT NULL FROM certificates WHERE id = ?1",
        [row],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if renewal {
        return Ok(());
    }
    for (scope, key) in [
        (SCOPE_ORDER, device.as_str()),
        (SCOPE_ISSUANCE, ISSUANCE_KEY),
    ] {
        transaction.execute(
            "DELETE FROM quota_events WHERE rowid =
             (SELECT rowid FROM quota_events WHERE scope = ?1 AND key = ?2 AND at = ?3 LIMIT 1)",
            params![scope, key, created],
        )?;
    }
    Ok(())
}

fn quota_used(transaction: &Transaction<'_>, scope: &str, key: &str, since: i64) -> Result<u32> {
    Ok(transaction.query_row(
        "SELECT COUNT(*) FROM quota_events WHERE scope = ?1 AND key = ?2 AND at > ?3",
        params![scope, key, since],
        |row| row.get(0),
    )?)
}

fn record_quota(transaction: &Transaction<'_>, scope: &str, key: &str, now: i64) -> Result<()> {
    transaction.execute(
        "INSERT INTO quota_events (scope, key, at) VALUES (?1, ?2, ?3)",
        params![scope, key, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        path::Path,
    };

    use caudra_connect::{
        DeviceKey,
        api::{CertificateState, SuspensionReason},
        label::{Label, LabelHash},
    };
    use rusqlite::{Connection, params};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Applicant, Binding, ChallengeIntent, DAY_SECS, DeviceChange, DeviceRecord, DeviceState,
        FailedOrder, FlaggedDevice, LABEL_CHANGES_PER_DAY, MIGRATIONS, MirrorChanges,
        NetworkAdmission, OrderLimits, OrderRequest, RegistrationLimits, Registry, RegistryError,
        RenewalWindow, Result, WEEK_SECS, Work, YEAR_SECS,
        client_networks::PENDING_FLAG_LIFETIME_SECS, migrate_to, sql_int, unix_int,
    };
    use crate::{Limits, certificates::Issued, issuer::TxtRecord, throttle::ClientKey};

    const CLIENT: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
    const NETWORK: [u16; 3] = [0x2001, 0xdb8, 1];
    const RECORD_VALUE: &str = "challenge-digest";
    const FAILED: &str = "failed";
    const NOW: u64 = 1_700_000_000;
    const LIMIT: u32 = 2;
    const LIMITS: OrderLimits = OrderLimits {
        per_device: LIMIT,
        total: 2 * LIMIT,
    };
    const REGISTRATIONS: RegistrationLimits = RegistrationLimits {
        per_ip: LIMIT,
        total: 8 * LIMIT,
    };
    const KEY_HASH: &str = "key-hash";
    const CERT_ID: &str = "aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE";
    const RENEWAL_START: u64 = NOW + DAY_SECS;
    const RECORD_NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const RECORD_ID: &str = "record-id";
    const RESTARTED: &str = "restarted";
    const DB_FILE: &str = "relay.db";
    const OTHER_KEY_HASH: &str = "other-key-hash";
    const MIRRORED_NAME: &str = "quiet-otter-7f3k";
    const NO_LOCATION: &str = "";
    const EU: &str = "eu";
    const US: &str = "us";
    /// The schema version before devices had a location.
    const BEFORE_LOCATIONS: usize = 5;
    /// The schema version before suspensions, bans and client network caps.
    const BEFORE_ABUSE_CONTROLS: usize = 6;
    /// The schema version before networks were IPv6 /48s and client network flags were kept.
    const BEFORE_SLASH_48_NETWORKS: usize = 7;
    /// The schema version before devices had a label.
    const BEFORE_LABELS: usize = 8;
    const PHISHING: &str = "phishing";
    const MALWARE: &str = "malware";
    const LONG_BAN_DAYS: u64 = 7;
    /// An IPv6 /48 whose /64s were banned until the same time for different reasons.
    const TIED_SITE: u16 = 2;
    /// An IPv6 /48 banned as a whole before the migration, longer than one of its /64s.
    const BANNED_SITE: u16 = 3;
    const BAN_DAYS: u64 = 1;
    const EU_ZONE: &str = "eu.d.caudra.net";
    const US_ZONE: &str = "us.d.caudra.net";
    /// New servers one IPv4 address registers in a day by default.
    const IPV4_DAILY_SERVERS: u16 = 10;
    /// New servers one IPv6 /64 registers in a day by default, as many as an IPv4 address.
    const SLASH_64_DAILY_SERVERS: u16 = 10;
    /// New servers one IPv6 /48 registers in a day by default, four times an IPv4 address's.
    const SLASH_48_DAILY_SERVERS: u16 = 40;
    const REVIEW_AT: u32 = 1;
    const FLAGGED_DEVICE: &str = "flagged-device-id";
    const OTHER_FLAGGED_DEVICE: &str = "other-flagged-device-id";

    fn registry() -> (TempDir, Registry) {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        (directory, registry)
    }

    fn client() -> ClientKey {
        ClientKey::new(IpAddr::V4(CLIENT))
    }

    /// The `index`th /64 of one /48.
    fn subnet(index: u16) -> ClientKey {
        let [first, second, third] = NETWORK;
        ClientKey::new(IpAddr::V6(Ipv6Addr::new(
            first, second, third, index, 0, 0, 0, 1,
        )))
    }

    fn failed(reached_ca: bool) -> FailedOrder {
        FailedOrder {
            error: FAILED.into(),
            reached_ca,
        }
    }

    async fn register(registry: &Registry, now: u64) -> Result<DeviceRecord> {
        register_from(registry, client(), now).await
    }

    async fn register_from(
        registry: &Registry,
        client: ClientKey,
        now: u64,
    ) -> Result<DeviceRecord> {
        let key = DeviceKey::generate().unwrap().public_key();
        registry
            .register(
                key.into(),
                NO_LOCATION.into(),
                client,
                REGISTRATIONS,
                Work::Exempt,
                now,
            )
            .await
    }

    #[tokio::test]
    async fn reopening_keeps_devices_and_schema() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let device = register(&Registry::open(&path).unwrap(), NOW)
            .await
            .unwrap();
        let reopened = Registry::open(&path).unwrap();
        assert_eq!(
            reopened.device(device.id.clone()).await.unwrap(),
            Some(device)
        );
    }

    #[tokio::test]
    async fn registration_quota_slides_over_a_day() {
        let (_directory, registry) = registry();
        register(&registry, NOW).await.unwrap();
        register(&registry, NOW + 1).await.unwrap();
        assert!(matches!(
            register(&registry, NOW + 2).await,
            Err(RegistryError::RegistrationQuota)
        ));
        register(&registry, NOW + DAY_SECS + 1).await.unwrap();
    }

    #[test_case(|_| client(), || subnet(0), IPV4_DAILY_SERVERS ; "ipv4_address")]
    #[test_case(|_| subnet(0), || subnet(1), SLASH_64_DAILY_SERVERS ; "one_ipv6_slash_64")]
    #[test_case(subnet, client, SLASH_48_DAILY_SERVERS ; "ipv6_slash_48_across_its_slash_64s")]
    #[tokio::test]
    async fn a_network_registers_its_daily_new_servers_by_default_then_is_refused(
        from: fn(u16) -> ClientKey,
        other: fn() -> ClientKey,
        servers: u16,
    ) {
        let (_directory, registry) = registry();
        let defaults = Limits::default();
        let limits = RegistrationLimits {
            per_ip: defaults.registrations_per_ip_per_day,
            total: defaults.registrations_per_day,
        };
        let register_with = |client: ClientKey| {
            registry.register(
                DeviceKey::generate().unwrap().public_key().into(),
                NO_LOCATION.into(),
                client,
                limits,
                Work::Exempt,
                NOW,
            )
        };
        for index in 0..servers {
            register_with(from(index)).await.unwrap();
        }
        assert!(matches!(
            register_with(from(servers)).await,
            Err(RegistryError::RegistrationQuota)
        ));
        register_with(other()).await.unwrap();
    }

    #[test_case(false, true ; "before_the_ca")]
    #[test_case(true, false ; "at_the_ca")]
    #[tokio::test]
    async fn a_new_order_that_never_reached_the_ca_gives_its_quota_back(
        reached_ca: bool,
        refunded: bool,
    ) {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let limits = OrderLimits {
            per_device: 1,
            total: 1,
        };
        let row = registry
            .begin_order(order(&device, KEY_HASH, None), limits, NOW)
            .await
            .unwrap();
        registry
            .finish_order(row, Err(failed(reached_ca)), NOW)
            .await
            .unwrap();
        let again = registry
            .begin_order(order(&device, OTHER_KEY_HASH, None), limits, NOW)
            .await;
        assert_eq!(again.is_ok(), refunded);
    }

    #[tokio::test]
    async fn expired_names_are_never_reused() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let retired = registry.expire(NOW + 1, NOW + 1).await.unwrap();
        assert_eq!(retired, vec![device.name.clone()]);
        assert_eq!(registry.device(device.id.clone()).await.unwrap(), None);
        let again = registry
            .register(
                device.public_key.into(),
                NO_LOCATION.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW + 2,
            )
            .await
            .unwrap();
        assert_ne!(again.name, device.name);
    }

    #[tokio::test]
    async fn revoked_device_cannot_register_again() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        registry.revoke(device.id.clone(), NOW).await.unwrap();
        registry
            .check_registration(
                device.id.clone(),
                NO_LOCATION.into(),
                client(),
                REGISTRATIONS,
                NOW,
            )
            .await
            .unwrap();
        assert!(matches!(
            registry
                .register(
                    device.public_key.into(),
                    NO_LOCATION.into(),
                    client(),
                    REGISTRATIONS,
                    Work::Exempt,
                    NOW
                )
                .await,
            Err(RegistryError::Revoked)
        ));
    }

    #[tokio::test]
    async fn order_quota_counts_only_new_orders() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        for attempt in 0..LIMIT {
            let order = OrderRequest {
                device: device.id.clone(),
                key_hash: format!("{KEY_HASH}-{attempt}"),
                replaces: None,
            };
            let row = registry.begin_order(order, LIMITS, NOW).await.unwrap();
            registry
                .finish_order(row, Err(failed(true)), NOW)
                .await
                .unwrap();
        }
        let order = OrderRequest {
            device: device.id,
            key_hash: KEY_HASH.into(),
            replaces: None,
        };
        assert!(matches!(
            registry.begin_order(order, LIMITS, NOW).await,
            Err(RegistryError::OrderQuota)
        ));
    }

    #[tokio::test]
    async fn pending_orders_fail_after_a_restart() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let order = OrderRequest {
            device: device.id.clone(),
            key_hash: KEY_HASH.into(),
            replaces: None,
        };
        registry.begin_order(order, LIMITS, NOW).await.unwrap();
        registry.fail_pending_orders(RESTARTED).await.unwrap();
        let status = registry.certificate(device.id).await.unwrap().unwrap();
        assert_eq!(status.state, CertificateState::Failed);
        assert_eq!(status.error.as_deref(), Some(RESTARTED));
    }

    fn order(device: &DeviceRecord, key_hash: &str, replaces: Option<&str>) -> OrderRequest {
        OrderRequest {
            device: device.id.clone(),
            key_hash: key_hash.into(),
            replaces: replaces.map(str::to_owned),
        }
    }

    fn issued() -> Issued {
        Issued {
            chain_pem: "PEM".into(),
            cert_id: CERT_ID.into(),
            not_after: RENEWAL_START + DAY_SECS,
            renewal: RenewalWindow {
                start: RENEWAL_START,
                end: RENEWAL_START + 1,
            },
        }
    }

    #[test_case(RENEWAL_START - 1, true ; "before_the_window")]
    #[test_case(RENEWAL_START, false ; "inside_the_window")]
    #[tokio::test]
    async fn renewals_wait_for_the_renewal_window(now: u64, too_early: bool) {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let row = registry
            .begin_order(order(&device, KEY_HASH, None), LIMITS, NOW)
            .await
            .unwrap();
        registry.finish_order(row, Ok(issued()), NOW).await.unwrap();
        let renewal = order(&device, OTHER_KEY_HASH, Some(CERT_ID));
        let begun = registry.begin_order(renewal, LIMITS, now).await;
        assert_eq!(matches!(begun, Err(RegistryError::TooEarly)), too_early);
        assert_eq!(begun.is_ok(), !too_early);
    }

    #[tokio::test]
    async fn new_orders_share_one_weekly_budget_across_devices() {
        let (_directory, registry) = registry();
        for attempt in 0..LIMITS.total {
            let device = register(&registry, NOW + u64::from(attempt) * DAY_SECS)
                .await
                .unwrap();
            let row = registry
                .begin_order(
                    order(&device, &format!("{KEY_HASH}-{attempt}"), None),
                    LIMITS,
                    NOW,
                )
                .await
                .unwrap();
            registry
                .finish_order(row, Err(failed(true)), NOW)
                .await
                .unwrap();
        }
        let device = register(&registry, NOW + WEEK_SECS).await.unwrap();
        assert!(matches!(
            registry
                .begin_order(order(&device, KEY_HASH, None), LIMITS, NOW)
                .await,
            Err(RegistryError::IssuanceBudget)
        ));
        registry
            .begin_order(order(&device, KEY_HASH, None), LIMITS, NOW + WEEK_SECS + 1)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn checking_a_registration_follows_the_quota_without_using_it() {
        let (_directory, registry) = registry();
        let key = DeviceKey::generate().unwrap().public_key();
        let check = |id: String, location: &str| {
            registry.check_registration(id, location.into(), client(), REGISTRATIONS, NOW)
        };
        for _ in 0..LIMIT {
            check(key.device_id(), NO_LOCATION).await.unwrap();
        }
        register(&registry, NOW).await.unwrap();
        let device = register(&registry, NOW).await.unwrap();
        assert!(matches!(
            check(key.device_id(), NO_LOCATION).await,
            Err(RegistryError::RegistrationQuota)
        ));
        check(device.id.clone(), NO_LOCATION).await.unwrap();
        assert!(matches!(
            check(device.id, EU).await,
            Err(RegistryError::RegistrationQuota)
        ));
    }

    #[tokio::test]
    async fn challenge_records_are_kept_from_their_intent_until_removed() {
        let (_directory, registry) = registry();
        let intent = registry
            .add_challenge_intent(RECORD_NAME.into(), RECORD_VALUE.into(), NOW)
            .await
            .unwrap();
        assert_eq!(
            registry.challenge_intents().await.unwrap(),
            vec![ChallengeIntent {
                id: intent,
                name: RECORD_NAME.into(),
                value: RECORD_VALUE.into(),
            }]
        );
        let record = TxtRecord {
            name: RECORD_NAME.into(),
            id: RECORD_ID.into(),
        };
        registry
            .record_challenge(intent, record.clone(), NOW)
            .await
            .unwrap();
        assert!(registry.challenge_intents().await.unwrap().is_empty());
        assert_eq!(registry.challenge_records().await.unwrap(), vec![record]);
        registry
            .remove_challenge_record(RECORD_ID.into())
            .await
            .unwrap();
        assert!(registry.challenge_records().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn registrations_from_every_address_share_one_daily_budget() {
        let (_directory, registry) = registry();
        for index in 0..REGISTRATIONS.total {
            let address = Ipv4Addr::from(u32::from(CLIENT) + index);
            register_from(&registry, ClientKey::new(IpAddr::V4(address)), NOW)
                .await
                .unwrap();
        }
        assert!(matches!(
            register_from(&registry, subnet(0), NOW).await,
            Err(RegistryError::RegistrationBudget)
        ));
        register_from(&registry, subnet(0), NOW + DAY_SECS + 1)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn each_location_has_a_daily_registration_budget_of_its_own() {
        let (_directory, registry) = registry();
        let register_at = |index: u32, location: &str| {
            let address = Ipv4Addr::from(u32::from(CLIENT) + index);
            registry.register(
                DeviceKey::generate().unwrap().public_key().into(),
                location.into(),
                ClientKey::new(IpAddr::V4(address)),
                REGISTRATIONS,
                Work::Exempt,
                NOW,
            )
        };
        for index in 0..REGISTRATIONS.total {
            register_at(index, EU).await.unwrap();
        }
        assert!(matches!(
            register_at(REGISTRATIONS.total, EU).await,
            Err(RegistryError::RegistrationBudget)
        ));
        register_at(REGISTRATIONS.total, US).await.unwrap();
    }

    async fn issue_to(registry: &Registry, device: &DeviceRecord) {
        let row = registry
            .begin_order(order(device, KEY_HASH, None), LIMITS, NOW)
            .await
            .unwrap();
        registry.finish_order(row, Ok(issued()), NOW).await.unwrap();
    }

    #[tokio::test]
    async fn a_revoked_device_orders_nothing_and_an_order_it_began_is_revoked() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let row = registry
            .begin_order(order(&device, KEY_HASH, None), LIMITS, NOW)
            .await
            .unwrap();
        registry.revoke(device.id.clone(), NOW).await.unwrap();
        assert!(matches!(
            registry
                .begin_order(order(&device, OTHER_KEY_HASH, None), LIMITS, NOW)
                .await,
            Err(RegistryError::Revoked)
        ));

        assert!(registry.finish_order(row, Ok(issued()), NOW).await.unwrap());

        let status = registry
            .certificate(device.id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.state, CertificateState::Revoked);
        let queued = registry.queued_revocations(None, NOW).await.unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(
            (queued[0].cert_id.as_str(), queued[0].device.as_str()),
            (CERT_ID, device.id.as_str())
        );
    }

    #[tokio::test]
    async fn a_queued_revocation_stays_until_the_ca_confirms_or_it_expires() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        issue_to(&registry, &device).await;
        assert!(
            registry
                .revoke_certificate(device.id.clone(), NOW)
                .await
                .unwrap()
        );
        assert!(
            !registry
                .revoke_certificate(device.id.clone(), NOW)
                .await
                .unwrap()
        );
        registry
            .revocation_failed(CERT_ID.into(), FAILED.into())
            .await
            .unwrap();
        let queued = registry
            .queued_revocations(Some(device.id.clone()), NOW)
            .await
            .unwrap();
        assert_eq!(queued.len(), 1);
        let expired = registry
            .queued_revocations(None, issued().not_after)
            .await
            .unwrap();
        assert!(expired.is_empty());
    }

    #[tokio::test]
    async fn a_confirmed_revocation_leaves_the_queue() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        issue_to(&registry, &device).await;
        registry.revoke(device.id.clone(), NOW).await.unwrap();
        registry.revocation_confirmed(CERT_ID.into()).await.unwrap();
        assert!(
            registry
                .queued_revocations(None, NOW)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn changes_carry_each_device_after_the_cursor_with_a_growing_version() {
        let (_directory, registry) = registry();
        let device = register(&registry, NOW).await.unwrap();
        let first = registry.changes(0, NO_LOCATION.into()).await.unwrap();
        assert_eq!(
            first.changes,
            vec![DeviceChange {
                version: first.cursor,
                id: device.id.clone(),
                state: DeviceState::Bound(Binding {
                    name: device.name.clone(),
                    public_key: device.public_key.clone(),
                    label_hash: None,
                }),
            }]
        );
        registry.revoke(device.id.clone(), NOW).await.unwrap();
        let second = registry
            .changes(first.cursor, NO_LOCATION.into())
            .await
            .unwrap();
        assert_eq!(
            second.changes,
            vec![DeviceChange {
                version: second.cursor,
                id: device.id,
                state: DeviceState::Revoked,
            }]
        );
        assert!(second.cursor > first.cursor);
    }

    fn bound(version: u64, key: &DeviceKey) -> DeviceChange {
        DeviceChange {
            version,
            id: key.public_key().device_id(),
            state: DeviceState::Bound(Binding {
                name: MIRRORED_NAME.into(),
                public_key: key.public_key(),
                label_hash: None,
            }),
        }
    }

    fn tombstone(version: u64, key: &DeviceKey, state: DeviceState) -> DeviceChange {
        DeviceChange {
            version,
            id: key.public_key().device_id(),
            state,
        }
    }

    #[test_case(DeviceState::Revoked, true ; "revoked_newer_first")]
    #[test_case(DeviceState::Revoked, false ; "revoked_older_first")]
    #[test_case(DeviceState::Unknown, true ; "removed_newer_first")]
    #[test_case(DeviceState::Unknown, false ; "removed_older_first")]
    #[tokio::test]
    async fn an_older_change_never_undoes_a_newer_tombstone(state: DeviceState, newer_first: bool) {
        let (_directory, registry) = registry();
        let key = DeviceKey::generate().unwrap();
        let older = bound(1, &key);
        let newer = tombstone(2, &key, state.clone());
        let (first, second) = match newer_first {
            true => (newer, older),
            false => (older, newer),
        };
        registry.apply_changes(vec![first], None).await.unwrap();
        let lost = registry.apply_changes(vec![second], None).await.unwrap();

        let expected_lost = match newer_first {
            true => Vec::<String>::new(),
            false => vec![MIRRORED_NAME.to_owned()],
        };
        assert_eq!(lost.lost, expected_lost);
        assert!(lost.relabelled.is_empty());
        assert_eq!(
            registry
                .mirrored(key.public_key().device_id())
                .await
                .unwrap(),
            state
        );
    }

    #[tokio::test]
    async fn a_stale_full_list_neither_restores_nor_drops_a_newer_change() {
        let (_directory, registry) = registry();
        let revoked = DeviceKey::generate().unwrap();
        let added = DeviceKey::generate().unwrap();
        registry
            .apply_changes(vec![bound(1, &revoked)], None)
            .await
            .unwrap();
        registry
            .apply_changes(
                vec![
                    tombstone(3, &revoked, DeviceState::Revoked),
                    bound(4, &added),
                ],
                None,
            )
            .await
            .unwrap();

        registry
            .apply_changes(vec![bound(1, &revoked)], Some(2))
            .await
            .unwrap();

        assert_eq!(
            registry
                .mirrored(revoked.public_key().device_id())
                .await
                .unwrap(),
            DeviceState::Revoked
        );
        assert!(matches!(
            registry
                .mirrored(added.public_key().device_id())
                .await
                .unwrap(),
            DeviceState::Bound(_)
        ));
    }

    async fn register_in(registry: &Registry, location: &str, now: u64) -> DeviceRecord {
        let key = DeviceKey::generate().unwrap().public_key();
        registry
            .register(
                key.into(),
                location.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                now,
            )
            .await
            .unwrap()
    }

    /// Each key's bound location and the schema versions applied, as the database file holds them.
    fn bindings_and_versions(path: &Path) -> (Vec<(String, String)>, Vec<i64>) {
        let connection = Connection::open(path).unwrap();
        let bindings = connection
            .prepare("SELECT id, location FROM device_locations ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let versions = connection
            .prepare("SELECT version FROM schema_version ORDER BY version")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        (bindings, versions)
    }

    #[tokio::test]
    async fn devices_from_before_locations_stay_bound_to_no_location() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let key = DeviceKey::generate().unwrap().public_key();
        let expired = DeviceKey::generate().unwrap().public_key();
        let mut connection = Connection::open(&path).unwrap();
        migrate_to(&mut connection, BEFORE_LOCATIONS).unwrap();
        connection
            .execute(
                "INSERT INTO devices (id, name, public_key, created, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![
                    key.device_id(),
                    MIRRORED_NAME,
                    key.to_string(),
                    sql_int(NOW)
                ],
            )
            .unwrap();
        for id in [key.device_id(), expired.device_id()] {
            connection
                .execute("INSERT INTO device_changes (device) VALUES (?1)", [id])
                .unwrap();
        }
        drop(connection);

        let registry = Registry::open(&path).unwrap();

        let device = registry.device(key.device_id()).await.unwrap().unwrap();
        assert_eq!(
            (device.name.as_str(), device.location.as_str()),
            (MIRRORED_NAME, NO_LOCATION)
        );
        let listed = registry.changes(0, NO_LOCATION.into()).await.unwrap();
        assert_eq!(listed.changes.len(), 2);
        assert!(
            registry
                .changes(0, EU.into())
                .await
                .unwrap()
                .changes
                .is_empty()
        );
        let mut bound = vec![
            (key.device_id(), NO_LOCATION.to_owned()),
            (expired.device_id(), NO_LOCATION.to_owned()),
        ];
        bound.sort();
        let upgraded = bindings_and_versions(&path);
        let all_versions: Vec<i64> = (1..).take(MIGRATIONS.len()).collect();
        assert_eq!(upgraded, (bound, all_versions));
        assert!(matches!(
            registry
                .register(
                    expired.into(),
                    EU.into(),
                    client(),
                    REGISTRATIONS,
                    Work::Exempt,
                    NOW
                )
                .await,
            Err(RegistryError::OtherLocation)
        ));
        drop(registry);

        Registry::open(&path).unwrap();

        assert_eq!(bindings_and_versions(&path), upgraded);
    }

    #[tokio::test]
    async fn a_registry_from_before_abuse_controls_upgrades_with_its_devices() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let key = DeviceKey::generate().unwrap().public_key();
        let mut connection = Connection::open(&path).unwrap();
        migrate_to(&mut connection, BEFORE_ABUSE_CONTROLS).unwrap();
        connection
            .execute(
                "INSERT INTO devices (id, name, public_key, created, last_seen, location)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                params![
                    key.device_id(),
                    MIRRORED_NAME,
                    key.to_string(),
                    sql_int(NOW),
                    EU
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO device_locations (id, location) VALUES (?1, ?2)",
                params![key.device_id(), EU],
            )
            .unwrap();
        drop(connection);

        let registry = Registry::open(&path).unwrap();

        let device = registry.device(key.device_id()).await.unwrap().unwrap();
        assert_eq!(
            (
                device.name.as_str(),
                device.location.as_str(),
                device.suspended,
                device.capped_until
            ),
            (MIRRORED_NAME, EU, None, None)
        );
        assert!(matches!(
            registry
                .admit_client_network(
                    EU_ZONE.into(),
                    device.id.clone(),
                    KEY_HASH.into(),
                    1,
                    LIMIT,
                    NOW
                )
                .await
                .unwrap(),
            NetworkAdmission::Added { flagged: true }
        ));
        let suspension = registry
            .suspend(
                device,
                SuspensionReason::Phishing,
                None,
                Some(BAN_DAYS),
                NOW,
            )
            .await
            .unwrap();
        assert_eq!(
            (suspension.device.suspended, suspension.banned),
            (Some(SuspensionReason::Phishing), None)
        );
        let (_, versions) = bindings_and_versions(&path);
        assert_eq!(versions.len(), MIGRATIONS.len());
    }

    #[tokio::test]
    async fn a_registry_from_before_labels_upgrades_with_its_devices_unlabelled() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let key = DeviceKey::generate().unwrap().public_key();
        let mut connection = Connection::open(&path).unwrap();
        migrate_to(&mut connection, BEFORE_LABELS).unwrap();
        connection
            .execute(
                "INSERT INTO devices (id, name, public_key, created, last_seen, location)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                params![
                    key.device_id(),
                    MIRRORED_NAME,
                    key.to_string(),
                    sql_int(NOW),
                    NO_LOCATION
                ],
            )
            .unwrap();
        drop(connection);

        let registry = Registry::open(&path).unwrap();

        let device = registry.device(key.device_id()).await.unwrap().unwrap();
        assert_eq!(
            (device.name.as_str(), device.label_hash),
            (MIRRORED_NAME, None)
        );
        let (_, versions) = bindings_and_versions(&path);
        assert_eq!(versions.len(), MIGRATIONS.len());
        let label_hash = new_label_hash();
        assert!(
            registry
                .set_label(device.id.clone(), label_hash.clone(), NOW)
                .await
                .unwrap()
        );
        let device = registry.device(device.id).await.unwrap().unwrap();
        assert_eq!(device.label_hash, Some(label_hash));
    }

    #[tokio::test]
    async fn a_mirror_from_before_labels_takes_the_hash_of_a_binding_at_the_same_version() {
        let (_issuer_directory, issuer) = registry();
        let label_hash = new_label_hash();
        let device = issuer
            .register(
                Applicant {
                    public_key: DeviceKey::generate().unwrap().public_key(),
                    label_hash: Some(label_hash.clone()),
                },
                NO_LOCATION.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW,
            )
            .await
            .unwrap();
        let listed = issuer.changes(0, NO_LOCATION.into()).await.unwrap();
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let mut connection = Connection::open(&path).unwrap();
        migrate_to(&mut connection, BEFORE_LABELS).unwrap();
        connection
            .execute(
                "INSERT INTO mirror (id, name, public_key, revoked, version) VALUES (?1, ?2, ?3, 0, ?4)",
                params![
                    device.id,
                    device.name,
                    device.public_key.to_string(),
                    sql_int(listed.changes[0].version)
                ],
            )
            .unwrap();
        drop(connection);

        let mirror = Registry::open(&path).unwrap();
        mirror
            .apply_changes(listed.changes, Some(listed.cursor))
            .await
            .unwrap();

        assert_eq!(
            mirrored_label_hash(mirror.mirrored(device.id).await.unwrap()),
            Some(label_hash)
        );
    }

    fn new_label_hash() -> LabelHash {
        Label::generate().unwrap().hash()
    }

    fn mirrored_label_hash(state: DeviceState) -> Option<LabelHash> {
        match state {
            DeviceState::Bound(binding) => binding.label_hash,
            state => panic!("expected a bound device, got {state:?}"),
        }
    }

    #[tokio::test]
    async fn a_label_hash_is_stored_replaced_and_mirrored() {
        let (_mirror_directory, mirror) = registry();
        let (_directory, registry) = registry();
        let key = DeviceKey::generate().unwrap().public_key();
        let applicant = |label_hash: &LabelHash| Applicant {
            public_key: key.clone(),
            label_hash: Some(label_hash.clone()),
        };
        let first = new_label_hash();
        let device = registry
            .register(
                applicant(&first),
                NO_LOCATION.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW,
            )
            .await
            .unwrap();
        assert_eq!(device.label_hash, Some(first.clone()));
        let mirror_all = async || {
            let changes = registry.changes(0, NO_LOCATION.into()).await.unwrap();
            mirror.apply_changes(changes.changes, None).await.unwrap()
        };
        assert_eq!(mirror_all().await, MirrorChanges::default());
        assert_eq!(
            mirrored_label_hash(mirror.mirrored(device.id.clone()).await.unwrap()),
            Some(first)
        );

        let second = new_label_hash();
        assert!(
            registry
                .set_label(device.id.clone(), second.clone(), NOW)
                .await
                .unwrap()
        );
        assert_eq!(
            mirror_all().await,
            MirrorChanges {
                lost: Vec::new(),
                relabelled: vec![(device.name.clone(), Some(second.clone()))],
            }
        );
        assert_eq!(
            mirrored_label_hash(mirror.mirrored(device.id.clone()).await.unwrap()),
            Some(second)
        );

        let third = new_label_hash();
        let registered_again = registry
            .register(
                applicant(&third),
                NO_LOCATION.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW,
            )
            .await
            .unwrap();
        assert_eq!(registered_again.label_hash, Some(third));

        registry.revoke(device.id.clone(), NOW).await.unwrap();
        assert!(
            !registry
                .set_label(device.id, new_label_hash(), NOW)
                .await
                .unwrap()
        );
        let unknown = DeviceKey::generate().unwrap().device_id();
        assert!(
            !registry
                .set_label(unknown, new_label_hash(), NOW)
                .await
                .unwrap()
        );
    }

    async fn labelled_device(registry: &Registry, label_hash: &LabelHash) -> DeviceRecord {
        registry
            .register(
                Applicant {
                    public_key: DeviceKey::generate().unwrap().public_key(),
                    label_hash: Some(label_hash.clone()),
                },
                NO_LOCATION.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_new_label_keeps_the_former_one_and_the_same_label_changes_nothing() {
        let (_directory, registry) = registry();
        let first = new_label_hash();
        let device = labelled_device(&registry, &first).await;
        assert!(
            registry
                .set_label(device.id.clone(), first.clone(), NOW)
                .await
                .unwrap()
        );
        assert_eq!(
            registry
                .former_label_hashes(device.id.clone())
                .await
                .unwrap(),
            Vec::<LabelHash>::new()
        );

        let second = new_label_hash();
        assert!(
            registry
                .set_label(device.id.clone(), second.clone(), NOW)
                .await
                .unwrap()
        );
        assert!(
            registry
                .set_label(device.id.clone(), second.clone(), NOW)
                .await
                .unwrap()
        );

        assert_eq!(
            registry
                .former_label_hashes(device.id.clone())
                .await
                .unwrap(),
            vec![first]
        );
        assert_eq!(
            registry
                .device(device.id)
                .await
                .unwrap()
                .unwrap()
                .label_hash,
            Some(second)
        );
    }

    /// How a device replaces its label: the label route, or registering its key again.
    #[derive(Debug)]
    enum LabelChange {
        Put,
        Register,
    }

    impl LabelChange {
        async fn send(&self, registry: &Registry, device: &DeviceRecord, now: u64) -> Result<()> {
            let label_hash = new_label_hash();
            match self {
                Self::Put => {
                    assert!(
                        registry
                            .set_label(device.id.clone(), label_hash, now)
                            .await?
                    );
                }
                Self::Register => {
                    let applicant = Applicant {
                        public_key: device.public_key.clone(),
                        label_hash: Some(label_hash),
                    };
                    registry
                        .register(
                            applicant,
                            NO_LOCATION.into(),
                            client(),
                            REGISTRATIONS,
                            Work::Missing,
                            now,
                        )
                        .await?;
                }
            }
            Ok(())
        }
    }

    #[test_case(LabelChange::Put ; "put")]
    #[test_case(LabelChange::Register ; "register")]
    #[tokio::test]
    async fn a_device_changes_its_label_at_most_the_daily_limit(change: LabelChange) {
        let (_directory, registry) = registry();
        let device = labelled_device(&registry, &new_label_hash()).await;
        for _ in 0..LABEL_CHANGES_PER_DAY {
            change.send(&registry, &device, NOW).await.unwrap();
        }
        let current = registry
            .device(device.id.clone())
            .await
            .unwrap()
            .unwrap()
            .label_hash
            .unwrap();

        assert!(matches!(
            change.send(&registry, &device, NOW + DAY_SECS - 1).await,
            Err(RegistryError::LabelChangeLimit)
        ));
        assert!(
            registry
                .set_label(device.id.clone(), current.clone(), NOW + DAY_SECS - 1)
                .await
                .unwrap()
        );
        assert_eq!(
            registry
                .device(device.id.clone())
                .await
                .unwrap()
                .unwrap()
                .label_hash,
            Some(current)
        );
        let former = registry
            .former_label_hashes(device.id.clone())
            .await
            .unwrap();
        assert_eq!(
            former.len(),
            usize::try_from(LABEL_CHANGES_PER_DAY).unwrap()
        );
        change
            .send(&registry, &device, NOW + DAY_SECS)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn former_labels_are_forgotten_a_year_after_they_were_replaced() {
        let (_directory, registry) = registry();
        let device = labelled_device(&registry, &new_label_hash()).await;
        let kept = new_label_hash();
        registry
            .set_label(device.id.clone(), kept.clone(), NOW)
            .await
            .unwrap();
        registry
            .set_label(device.id.clone(), new_label_hash(), NOW + DAY_SECS)
            .await
            .unwrap();

        registry.expire(NOW, NOW + YEAR_SECS + 1).await.unwrap();

        assert_eq!(
            registry.former_label_hashes(device.id).await.unwrap(),
            vec![kept]
        );
    }

    #[test_case(false ; "longest_ban_first")]
    #[test_case(true ; "longest_ban_last")]
    #[tokio::test]
    async fn stored_ipv6_slash_64_networks_become_their_slash_48_keeping_the_longest_ban(
        longest_last: bool,
    ) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let key = DeviceKey::generate().unwrap().public_key();
        let mut connection = Connection::open(&path).unwrap();
        migrate_to(&mut connection, BEFORE_SLASH_48_NETWORKS).unwrap();
        connection
            .execute(
                "INSERT INTO devices (id, name, public_key, created, last_seen, network)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                params![
                    key.device_id(),
                    MIRRORED_NAME,
                    key.to_string(),
                    sql_int(NOW),
                    subnet(1).address
                ],
            )
            .unwrap();
        let in_site = |site: u16, index: u16| {
            let [first, second, _] = NETWORK;
            ClientKey::new(IpAddr::V6(Ipv6Addr::new(
                first, second, site, index, 0, 0, 0, 1,
            )))
        };
        let short = NOW + DAY_SECS;
        let longest = NOW + LONG_BAN_DAYS * DAY_SECS;
        let pairs = [
            [
                (subnet(1).address, short, PHISHING),
                (subnet(2).address, longest, MALWARE),
            ],
            [
                (in_site(TIED_SITE, 1).address, short, PHISHING),
                (in_site(TIED_SITE, 2).address, short, MALWARE),
            ],
            [
                (in_site(BANNED_SITE, 1).address, short, MALWARE),
                (in_site(BANNED_SITE, 0).site().to_owned(), longest, PHISHING),
            ],
        ];
        let ipv4 = (client().address, short, PHISHING);
        let rows = pairs.into_iter().flat_map(|mut pair| {
            if !longest_last {
                pair.reverse();
            }
            pair
        });
        for (network, until, reason) in rows.chain([ipv4.clone()]) {
            connection
                .execute(
                    "INSERT INTO banned_networks (network, until, reason) VALUES (?1, ?2, ?3)",
                    params![network, sql_int(until), reason],
                )
                .unwrap();
        }
        drop(connection);

        let registry = Registry::open(&path).unwrap();
        drop(registry);

        let connection = Connection::open(&path).unwrap();
        let stored: String = connection
            .query_row(
                "SELECT network FROM devices WHERE id = ?1",
                [key.device_id()],
                |row| row.get(0),
            )
            .unwrap();
        let banned: Vec<(String, u64, String)> = connection
            .prepare("SELECT network, until, reason FROM banned_networks ORDER BY network")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, unix_int(row.get(1)?), row.get(2)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let site = subnet(1).site().to_owned();
        assert_eq!(stored, site);
        let owned = |(network, until, reason): (String, u64, &str)| (network, until, reason.into());
        let site_of = |site| in_site(site, 0).site().to_owned();
        assert_eq!(
            banned,
            vec![
                owned((site, longest, MALWARE)),
                owned((site_of(TIED_SITE), short, MALWARE)),
                owned((site_of(BANNED_SITE), longest, PHISHING)),
                owned(ipv4)
            ]
        );
    }

    #[tokio::test]
    async fn an_acknowledgement_clears_only_the_flags_it_names_in_its_zone() {
        let (_directory, registry) = registry();
        let admit = |zone: &str, device: &str, mac: &str, now| {
            registry.admit_client_network(
                zone.into(),
                device.into(),
                mac.into(),
                REVIEW_AT,
                LIMIT,
                now,
            )
        };
        let pending = |zone: &str| registry.pending_client_network_flags(zone.into());
        let flag = |id: &str, at| FlaggedDevice {
            id: id.into(),
            networks: REVIEW_AT,
            at,
        };
        admit(EU_ZONE, FLAGGED_DEVICE, KEY_HASH, NOW).await.unwrap();
        admit(US_ZONE, OTHER_FLAGGED_DEVICE, KEY_HASH, NOW)
            .await
            .unwrap();
        let mut read = pending(EU_ZONE).await.unwrap();
        assert_eq!(read, vec![flag(FLAGGED_DEVICE, NOW)]);
        read.extend(pending(US_ZONE).await.unwrap());

        let reflagged = NOW + DAY_SECS + 1;
        assert!(matches!(
            admit(EU_ZONE, FLAGGED_DEVICE, OTHER_KEY_HASH, reflagged)
                .await
                .unwrap(),
            NetworkAdmission::Added { flagged: true }
        ));
        registry
            .client_network_flags_reported(EU_ZONE.into(), read)
            .await
            .unwrap();

        assert_eq!(
            (
                pending(EU_ZONE).await.unwrap(),
                pending(US_ZONE).await.unwrap()
            ),
            (
                vec![flag(FLAGGED_DEVICE, reflagged)],
                vec![flag(OTHER_FLAGGED_DEVICE, NOW)]
            )
        );
    }

    #[tokio::test]
    async fn pending_flags_of_any_zone_are_forgotten_after_their_lifetime() {
        let (_directory, registry) = registry();
        for (zone, device) in [(EU_ZONE, FLAGGED_DEVICE), (US_ZONE, OTHER_FLAGGED_DEVICE)] {
            registry
                .admit_client_network(
                    zone.into(),
                    device.into(),
                    KEY_HASH.into(),
                    REVIEW_AT,
                    LIMIT,
                    NOW,
                )
                .await
                .unwrap();
        }
        let pending = || async {
            let mut pending = Vec::new();
            for zone in [EU_ZONE, US_ZONE] {
                pending.extend(
                    registry
                        .pending_client_network_flags(zone.into())
                        .await
                        .unwrap(),
                );
            }
            pending.len()
        };

        let pruned = registry
            .prune_client_networks(NOW + PENDING_FLAG_LIFETIME_SECS - 1)
            .await
            .unwrap();
        assert_eq!((pruned.unreported_flags, pending().await), (0, 2));
        let pruned = registry
            .prune_client_networks(NOW + PENDING_FLAG_LIFETIME_SECS)
            .await
            .unwrap();
        assert_eq!((pruned.unreported_flags, pending().await), (2, 0));
    }

    #[test_case(Some(EU_ZONE), EU_ZONE, false ; "the_same_zone")]
    #[test_case(Some(EU_ZONE), US_ZONE, true ; "another_zone")]
    #[test_case(None, EU_ZONE, true ; "an_unknown_zone")]
    #[tokio::test]
    async fn a_mirror_claimed_for_another_zone_forgets_its_devices(
        held: Option<&str>,
        claimed: &str,
        forgotten: bool,
    ) {
        let (_directory, registry) = registry();
        if let Some(held) = held {
            registry.claim_mirror(held.into()).await.unwrap();
        }
        let key = DeviceKey::generate().unwrap();
        registry
            .apply_changes(vec![bound(1, &key)], None)
            .await
            .unwrap();

        assert_eq!(
            registry.claim_mirror(claimed.into()).await.unwrap(),
            forgotten
        );

        let state = registry.mirrored(key.public_key().device_id()).await;
        assert_eq!(state.unwrap() == DeviceState::Unknown, forgotten);
        assert!(!registry.claim_mirror(claimed.into()).await.unwrap());
    }

    #[tokio::test]
    async fn a_device_registers_again_only_in_its_own_location() {
        let (_directory, registry) = registry();
        let device = register_in(&registry, EU, NOW).await;
        let again = |location: &str| {
            registry.register(
                device.public_key.clone().into(),
                location.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW,
            )
        };
        assert_eq!(again(EU).await.unwrap(), device);
        assert!(matches!(again(US).await, Err(RegistryError::OtherLocation)));
    }

    #[test_case(true ; "after_its_certificate_was_issued")]
    #[test_case(false ; "while_its_order_is_outstanding")]
    #[tokio::test]
    async fn an_expired_key_registers_again_only_in_its_own_location(completed: bool) {
        let (_directory, registry) = registry();
        let device = register_in(&registry, EU, NOW).await;
        let row = registry
            .begin_order(order(&device, KEY_HASH, None), LIMITS, NOW)
            .await
            .unwrap();
        if completed {
            registry.finish_order(row, Ok(issued()), NOW).await.unwrap();
        }
        registry.expire(NOW + 1, NOW + 1).await.unwrap();
        let again = |location: &str| {
            registry.register(
                device.public_key.clone().into(),
                location.into(),
                client(),
                REGISTRATIONS,
                Work::Exempt,
                NOW + 2,
            )
        };

        assert!(matches!(again(US).await, Err(RegistryError::OtherLocation)));
        assert_eq!(registry.device(device.id.clone()).await.unwrap(), None);
        let america = registry.changes(0, US.into()).await.unwrap();
        assert!(america.changes.is_empty());
        let renewed = again(EU).await.unwrap();
        assert_ne!(renewed.name, device.name);
    }

    #[tokio::test]
    async fn changes_carry_only_their_locations_devices_under_their_own_cursor() {
        let (_directory, registry) = registry();
        let european = register_in(&registry, EU, NOW).await;
        let american = register_in(&registry, US, NOW).await;
        registry.expire(NOW + 1, NOW + 1).await.unwrap();

        let europe = registry.changes(0, EU.into()).await.unwrap();
        let america = registry.changes(0, US.into()).await.unwrap();

        let ids = |changes: &[DeviceChange]| -> Vec<String> {
            changes.iter().map(|change| change.id.clone()).collect()
        };
        assert_eq!(ids(&europe.changes), vec![european.id]);
        assert_eq!(ids(&america.changes), vec![american.id]);
        assert!(
            europe
                .changes
                .iter()
                .all(|change| change.state == DeviceState::Unknown)
        );
        let latest = |changes: &[DeviceChange]| changes.last().map(|change| change.version);
        assert_eq!(Some(europe.cursor), latest(&europe.changes));
        assert_eq!(Some(america.cursor), latest(&america.changes));
        assert_ne!(europe.cursor, america.cursor);
        let elsewhere = registry.changes(0, NO_LOCATION.into()).await.unwrap();
        assert_eq!(elsewhere.cursor, 0);
        assert_eq!(
            (europe.location.as_str(), america.location.as_str()),
            (EU, US)
        );
    }

    #[test_case(EU, false ; "own_location")]
    #[test_case(US, true ; "another_location")]
    #[tokio::test]
    async fn only_a_devices_own_location_marks_it_seen(seen_by: &str, expired: bool) {
        let (_directory, registry) = registry();
        let device = register_in(&registry, EU, NOW).await;
        registry
            .touch(vec![device.id.clone()], seen_by.into(), NOW + 2)
            .await
            .unwrap();
        let retired = registry.expire(NOW + 1, NOW + 2).await.unwrap();
        assert_eq!(retired.contains(&device.name), expired);
    }
}
